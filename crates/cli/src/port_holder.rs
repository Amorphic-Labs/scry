//! The process that holds a TCP port, read from Linux's `/proc`, so `scry up` and `scry status` can
//! name it.

use std::fmt;
use std::fs;

/// What listens on a TCP port, as `scry up`'s error and `scry status` name it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PortHolder {
    Process {
        comm: Box<str>,
        pid: u32,
    },
    /// A holder `/proc` doesn't show: no listening socket on the port, or none scry can link to a
    /// process, as for another user's or root's.
    Unknown,
}

impl PortHolder {
    /// Whether it is a `scry` process, by its name.
    pub(crate) fn is_scry(&self) -> bool {
        matches!(self, Self::Process { comm, .. } if &**comm == "scry")
    }

    /// The process listening on `port`. Never fails: whatever `/proc` doesn't show makes it
    /// `Unknown`.
    pub(crate) fn find(port: u16) -> Self {
        // An IPv6-only listener on `::` reads like a dual-stack one, so `tcp6` counts only when
        // no IPv4 listener blocks the port.
        ["/proc/net/tcp", "/proc/net/tcp6"]
            .into_iter()
            .find_map(|table| listener_inode(&fs::read_to_string(table).ok()?, port))
            .and_then(socket_holder)
            .unwrap_or(Self::Unknown)
    }
}

impl fmt::Display for PortHolder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Process { comm, pid } => write!(f, "{comm} (pid {pid})"),
            Self::Unknown => f.write_str("another process"),
        }
    }
}

/// The local addresses whose listener blocks a bind to 127.0.0.1, as `/proc/net/tcp` and `tcp6`
/// write them: 127.0.0.1 and 0.0.0.0 in `tcp`, and the dual-stack `::` and `::ffff:127.0.0.1` in
/// `tcp6`.
const LOOPBACK_BLOCKING_ADDRESSES: [&str; 4] = [
    "0100007F",
    "00000000",
    "00000000000000000000000000000000",
    "0000000000000000FFFF00000100007F",
];

/// The inode of the socket listening on local `port` in a `/proc/net/tcp` or `tcp6` table at an
/// address that blocks a bind to 127.0.0.1.
fn listener_inode(table: &str, port: u16) -> Option<u64> {
    table.lines().skip(1).find_map(|line| {
        // `sl local_address rem_address st … inode`: the address and port in hex around the local
        // address's colon, and `0A` as the listen state.
        let fields: Vec<&str> = line.split_whitespace().collect();
        let [_, local, _, "0A", _, _, _, _, _, inode, ..] = fields.as_slice() else {
            return None;
        };
        let (address, local_port) = local.rsplit_once(':')?;
        if u16::from_str_radix(local_port, 16).ok()? != port {
            return None;
        }
        if !LOOPBACK_BLOCKING_ADDRESSES.contains(&address) {
            return None;
        }
        inode.parse().ok()
    })
}

/// The process with an fd linking to socket `inode`, from `/proc/<pid>/fd`; `None` when no fd
/// scry can read does.
fn socket_holder(inode: u64) -> Option<PortHolder> {
    let socket = format!("socket:[{inode}]");
    fs::read_dir("/proc").ok()?.flatten().find_map(|process| {
        let pid = process.file_name().to_str()?.parse().ok()?;
        let holds = fs::read_dir(process.path().join("fd"))
            .ok()?
            .flatten()
            .any(|fd| fs::read_link(fd.path()).is_ok_and(|link| link.as_os_str() == &*socket));
        if !holds {
            return None;
        }
        let comm = fs::read_to_string(process.path().join("comm")).ok()?;
        Some(PortHolder::Process {
            comm: comm.trim_end().into(),
            pid,
        })
    })
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    proptest! {
        #[test]
        fn listener_inode_never_panics(table in any::<String>(), port in any::<u16>()) {
            let _ = listener_inode(&table, port);
        }
    }

    #[test]
    fn finds_the_listening_socket_on_the_port() {
        let table = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 0100007F:10E2 0100007F:9C40 01 00000000:00000000 00:00000000 00000000  1000        0 111 1 0000000000000000 20 4 0 10 -1
   1: 00000000:10E2 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 222 1 0000000000000000 100 0 0 10 0
   2: 0100007F:10E1 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 333 1 0000000000000000 100 0 0 10 0
";
        // 0x10E2 is 4322: the established connection on it is skipped for the listener.
        assert_eq!(listener_inode(table, 4322), Some(222));
        assert_eq!(listener_inode(table, 4321), Some(333));
        assert_eq!(listener_inode(table, 4320), None);
        let tcp6 = "  sl  local_address                         remote_address                        st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 00000000000000000000000000000000:10E0 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 444 1 0000000000000000 100 0 0 10 0
";
        assert_eq!(listener_inode(tcp6, 4320), Some(444));
    }

    #[test]
    fn takes_only_a_listener_that_blocks_a_loopback_bind() {
        let header = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode";
        for (local, inode) in [
            ("0100007F:10E2", Some(555)),
            ("00000000:10E2", Some(555)),
            ("0200007F:10E2", None),
            ("0501A8C0:10E2", None),
            ("00000000000000000000000000000000:10E2", Some(555)),
            ("0000000000000000FFFF00000100007F:10E2", Some(555)),
            ("00000000000000000000000001000000:10E2", None),
            ("0000000000000000FFFF00000200007F:10E2", None),
        ] {
            let table = format!(
                "{header}\n   0: {local} 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 555 1 0000000000000000 100 0 0 10 0\n"
            );
            assert_eq!(listener_inode(&table, 4322), inode, "{local}");
        }
        // A listener on 127.0.0.2 comes first, but only the wildcard one blocks 127.0.0.1.
        let shared = format!(
            "{header}
   0: 0200007F:10E2 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 555 1 0000000000000000 100 0 0 10 0
   1: 00000000:10E2 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 666 1 0000000000000000 100 0 0 10 0
"
        );
        assert_eq!(listener_inode(&shared, 4322), Some(666));
    }

    #[test]
    fn names_a_holder_by_its_comm_and_pid() {
        let process = PortHolder::Process {
            comm: "nc".into(),
            pid: 42,
        };
        assert_eq!(process.to_string(), "nc (pid 42)");
        assert_eq!(PortHolder::Unknown.to_string(), "another process");
    }

    #[test]
    fn names_this_process_as_its_listeners_holder() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("binds a loopback port");
        let port = listener.local_addr().expect("has an address").port();
        let comm = fs::read_to_string("/proc/self/comm").expect("reads its own comm");
        assert_eq!(
            PortHolder::find(port),
            PortHolder::Process {
                comm: comm.trim_end().into(),
                pid: std::process::id(),
            }
        );
    }
}

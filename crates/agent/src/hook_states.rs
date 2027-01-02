//! Gives the hook payloads waiting in the spool to the session states, apart from the spool's
//! reader: the reader waits while the collector is down, and a session that needs its person can't.

use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use scry_pipeline::Harness;
use tokio_util::sync::CancellationToken;
use tracing::debug;

use crate::spool::{self, Spool};
use crate::{AgentError, SessionStates};

/// How often the agent looks for hooks. A waiting session shows on an open page within a second of
/// its hook, and this is the part of that second the look may take.
const LOOK_INTERVAL: Duration = Duration::from_millis(50);
/// The looks after which an unchanged folder is listed anyway, about once a second as the reader
/// does: some file systems count modification times in whole seconds.
const QUIET_LOOKS_MAX: u32 = 20;

/// The session states and which hook records they were given.
pub(crate) struct HookStates {
    harnesses: Arc<[Arc<dyn Harness>]>,
    states: Arc<SessionStates>,
    shown: Mutex<BTreeSet<OsString>>,
}

impl HookStates {
    pub(crate) fn new(harnesses: Arc<[Arc<dyn Harness>]>, states: Arc<SessionStates>) -> Self {
        Self {
            harnesses,
            states,
            shown: Mutex::default(),
        }
    }

    /// Whether the states were given the hook record `name`. The reader sends none before, since it
    /// is deleted once the collector has it.
    pub(crate) fn has_shown(&self, name: &OsStr) -> bool {
        self.shown
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(name)
    }

    /// Gives the states each new hook record in `spool` until `cancel` fires.
    pub(crate) async fn watch(
        self: Arc<Self>,
        spool: Spool,
        cancel: CancellationToken,
    ) -> Result<(), AgentError> {
        let mut modified = None;
        let mut quiet_looks = 0;
        loop {
            let dir = spool.dir().to_owned();
            let this = Arc::clone(&self);
            let looked = tokio::task::spawn_blocking(move || {
                let now = fs::metadata(&dir)?.modified()?;
                let quiet_looks = if modified == Some(now) {
                    quiet_looks + 1
                } else {
                    0
                };
                // Listed twice after a change, since the clock moves in steps of milliseconds and a
                // file that came after the first listing can leave the time as it was.
                let is_due = quiet_looks < 2 || quiet_looks % QUIET_LOOKS_MAX == 0;
                let is_any = is_due && this.show_new(&dir)?;
                io::Result::Ok((is_any, now, quiet_looks))
            })
            .await
            .expect("showing hooks doesn't panic");
            match looked {
                Ok((is_any, now, quiet)) => {
                    (modified, quiet_looks) = (Some(now), quiet);
                    if is_any {
                        spool.wake_reader();
                    }
                }
                Err(error) => debug!(%error, "no hooks read from the spool this time"),
            }
            tokio::select! {
                () = cancel.cancelled() => return Ok(()),
                () = tokio::time::sleep(LOOK_INTERVAL) => {}
            }
        }
    }

    /// Gives the states the hook records in `dir` they weren't given yet, in name order; whether
    /// there were any.
    pub(crate) fn show_new(&self, dir: &Path) -> io::Result<bool> {
        let mut names = BTreeSet::new();
        for entry in fs::read_dir(dir)? {
            let name = entry?.file_name();
            if spool::is_hook_record(&name) {
                names.insert(name);
            }
        }
        let mut shown = self.shown.lock().unwrap_or_else(PoisonError::into_inner);
        shown.retain(|name| names.contains(name));
        names.retain(|name| !shown.contains(name));
        drop(shown);
        let mut is_any = false;
        for name in names {
            match fs::read(dir.join(&name)) {
                Ok(record) => spool::show_hook(&record, &self.harnesses, &self.states),
                Err(error) => {
                    // Delivery could delete it before the next look.
                    debug!(%error, "a hook record not read for the session states");
                    continue;
                }
            }
            is_any = true;
            self.shown
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(name);
        }
        Ok(is_any)
    }
}

#[cfg(test)]
mod tests {
    use scry_harness_claude_code::ClaudeCode;
    use scry_schema::HarnessKind;

    use super::*;

    /// Session states without any session, and what gives them their hooks.
    fn hook_states() -> (Arc<HookStates>, Arc<SessionStates>) {
        let states = Arc::new(SessionStates::default());
        let harnesses: [Arc<dyn Harness>; 1] = [Arc::new(ClaudeCode::default())];
        let hooks = HookStates::new(Arc::new(harnesses), Arc::clone(&states));
        (Arc::new(hooks), states)
    }

    /// The file `scry hook` wrote for the hook `event` read at `second`.
    fn hook(dir: &Path, second: u64, event: &str) -> std::path::PathBuf {
        let payload = format!(
            r#"{{"session_id":"one","hook_event_name":"{event}","tool_name":"Bash","tool_input":{{}}}}"#
        );
        let id = format!("00000000-0000-4000-8000-{second:012}");
        let nanos = second * 1_000_000_000;
        spool::spool_hook(
            dir,
            HarnessKind::ClaudeCode,
            id.parse().expect("an id"),
            nanos,
            payload.as_bytes(),
        );
        let start = format!("{nanos:020}-");
        fs::read_dir(dir)
            .expect("listed")
            .map(|entry| entry.expect("an entry").path())
            .find(|path| {
                let name = path.file_name().and_then(OsStr::to_str);
                name.is_some_and(|name| name.starts_with(&start))
            })
            .expect("the hook's file")
    }

    /// A request from before the session's last prompt is over, and one after it waits, in whatever
    /// order the files come and sort.
    #[test]
    fn the_receive_times_order_the_hooks_of_a_session_whatever_their_files_names_and_arrival() {
        const HOOKS: [(u64, &str); 3] = [
            (1, "PermissionRequest"),
            (2, "UserPromptSubmit"),
            (3, "PermissionRequest"),
        ];
        let orders = [
            [0, 1, 2],
            [0, 2, 1],
            [1, 0, 2],
            [1, 2, 0],
            [2, 0, 1],
            [2, 1, 0],
        ];
        let folded = |arrival: [usize; 3], name_of: [usize; 3]| {
            let written = tempfile::tempdir().expect("tempdir");
            let spool = tempfile::tempdir().expect("tempdir");
            let files = HOOKS.map(|(second, event)| hook(written.path(), second, event));
            let (hooks, states) = hook_states();
            for index in arrival {
                let name = files[name_of[index]].file_name().expect("a name");
                fs::copy(&files[index], spool.path().join(name)).expect("arrives");
                assert!(hooks.show_new(spool.path()).expect("listed"));
            }
            assert!(!hooks.show_new(spool.path()).expect("listed"), "shown once");
            states.hooks()
        };
        let in_order = folded([0, 1, 2], [0, 1, 2]);
        assert_eq!(in_order.len(), 1);
        for arrival in orders {
            for names in orders {
                assert_eq!(folded(arrival, names), in_order, "{arrival:?} {names:?}");
            }
        }
        // The times do matter: with the prompt as the last of the three nothing waits.
        let answered = tempfile::tempdir().expect("tempdir");
        for (second, event) in [(1, HOOKS[0].1), (3, HOOKS[1].1), (2, HOOKS[2].1)] {
            hook(answered.path(), second, event);
        }
        let (hooks, states) = hook_states();
        hooks.show_new(answered.path()).expect("listed");
        assert_ne!(states.hooks(), in_order);
        let mut expected = scry_pipeline::HookFold::default();
        let at = chrono::DateTime::from_timestamp_nanos(3_000_000_000);
        expected.join(scry_pipeline::HookFact::Prompt(at));
        assert_eq!(states.hooks().values().next(), Some(&expected));
    }

    #[test]
    fn a_hook_unreadable_on_the_first_look_waits_for_the_next_one() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (hooks, states) = hook_states();
        let path = hook(dir.path(), 1, "PermissionRequest");
        let name = path.file_name().expect("a name");
        let body = fs::read(&path).expect("a record");
        fs::remove_file(&path).expect("removed");
        fs::create_dir(&path).expect("cannot read a directory as a file");
        hooks.show_new(dir.path()).expect("listed");
        assert!(!hooks.has_shown(name));

        fs::remove_dir(&path).expect("removed");
        fs::write(&path, body).expect("readable again");
        assert!(hooks.show_new(dir.path()).expect("listed"));
        assert!(hooks.has_shown(name));
        assert_eq!(states.hooks().len(), 1);
    }

    #[test]
    fn a_newer_hook_format_does_not_change_session_states() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (hooks, states) = hook_states();
        let path = hook(dir.path(), 1, "PermissionRequest");
        let record = fs::read_to_string(&path).expect("a record");
        fs::write(&path, format!(r#"{{"format":2,{}"#, &record[1..])).expect("newer record");
        hooks.show_new(dir.path()).expect("listed");
        assert!(states.hooks().is_empty());
        assert!(
            hooks.has_shown(path.file_name().expect("a name")),
            "the reader checks the format"
        );
    }

    #[tokio::test]
    async fn hooks_are_shown_while_nothing_reads_the_spool() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (hooks, states) = hook_states();
        let spool = Spool::new(dir.path().to_owned(), None, Arc::default());
        let cancel = CancellationToken::new();
        let watching = tokio::spawn(hooks.watch(spool, cancel.clone()));
        for second in 1..=2 {
            let before = states.hooks();
            hook(dir.path(), second, "PermissionRequest");
            while states.hooks() == before {
                tokio::task::yield_now().await;
            }
        }
        cancel.cancel();
        watching
            .await
            .expect("no panic")
            .expect("ends without an error");
    }
}

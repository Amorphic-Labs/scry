//! `core_host`: the name a host's agent reports for its machine.

use serde::{Deserialize, Serialize};

use super::RowHeader;
use crate::class::Column;
use crate::{HostName, SessionId};

/// A `core_host` row: a name the host in its header reported.
///
/// Its event id derives from the host, the name and the report's time, so each report stores a
/// row, the table's merges keep each name's newest, and a host's newest row by `ts` names it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostRow {
    /// The row header; `host` is the host named, `ts` the time of the report that named it and
    /// `stream` the agent's (`scry.agent`).
    #[serde(flatten)]
    pub header: RowHeader,
    /// The nullable session column core tables share
    /// ([`CoreTable::session_column`](crate::CoreTable::session_column)); scry's connector writes
    /// `None`, since a host belongs to no session.
    pub session_id: Option<SessionId>,
    /// The host's name.
    pub name: HostName,
}

pub(super) const COLUMNS: &[Column] = &[Column::meta("session_id"), Column::identity("name")];

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::CoreTable;
    use crate::entity::fixtures::{assert_round_trip, header};

    /// A host named `host-a`.
    pub(crate) fn host_row() -> HostRow {
        HostRow {
            header: header(CoreTable::Host, "h-1"),
            session_id: None,
            name: "host-a".parse().expect("a non-empty name"),
        }
    }

    #[test]
    fn host_round_trip() {
        assert_round_trip(CoreTable::Host, &host_row());
    }
}

//! The attention feature: the inbox's read of the waits open now. Its logic and SQL live here; the
//! server serves its endpoints.

mod waits;

pub use waits::{InboxSessionRow, OpenWaitRow, inbox_sessions, open_wait_links_sql, open_waits};

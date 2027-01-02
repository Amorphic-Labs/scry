//! Store calls the server needs beyond `fetch` and `execute`.
//!
//! One public module per area of the server, which uses the ClickHouse client and the Postgres pool
//! directly. Callers name its types by module path (`scry_store::server::<module>::<Type>`), so
//! adding one edits no shared re-export.

pub mod counter;
pub mod deleted;
pub mod expiry;
pub mod mcp;
pub mod monitors;
pub mod pipeline_health;
pub mod purge;
pub mod readings;
pub mod replay;
pub mod secrets;

//! The MCP server at `/mcp`: tools for agents over the reads the API's routes make, in the few
//! words an agent needs. Outside the OpenAPI document.

mod answer;
mod get_costs;
mod get_status;
mod list_failures;
mod list_sessions;
mod read_session;
mod search_messages;
mod session_row;
#[cfg(test)]
mod stored_tests;
mod tools;

use std::sync::Arc;

use axum::Router;

use crate::App;

/// The `/mcp` routes, merged into the API's router.
pub(crate) fn routes() -> Router<Arc<App>> {
    tools::routes()
}

//! The MCP server at `/mcp`: tools for agents over the functions the API's routes call, so a tool
//! and its route answer alike. Outside the OpenAPI document.

mod answer;
mod changes;
mod error_groups;
mod metrics;
mod monitors;
mod route_hint;
mod sessions;
mod sql;
mod tools;
mod usage;

use std::sync::Arc;

use axum::Router;

use crate::App;

/// The `/mcp` routes, merged into the API's router.
pub(crate) fn routes() -> Router<Arc<App>> {
    tools::routes()
}

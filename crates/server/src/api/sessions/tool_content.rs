//! Masked content for one selected stored tool call, never a transcript scan.
use super::{ContentRevision, SecretSource, ShellStage, ToolCategory, ToolKind};
use crate::api::PathParams;
use crate::caller::Caller;
use crate::session_ref::SessionRef;
use crate::{App, Problem, ProblemKind};
use axum::{Json, extract::State};
use scry_feature_sessions::{self as sessions, ToolContentRow};
use scry_schema::{EventId, SessionId, ShellParseStatus};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use utoipa::ToSchema;

/// Exact tenant-scoped session and call identifiers from the route.
#[derive(Deserialize)]
pub(crate) struct ToolContentPath {
    session_id: SessionRef,
    call_id: EventId,
}

/// The complete identity of the row whose masked content is displayed.
#[derive(Clone, Debug, Serialize, ToSchema)]
pub(crate) struct ContentSource {
    session_id: String,
    source: SecretSource,
    id: String,
    revision: ContentRevision,
}

/// Stored content or its explicit absence or size limit.
#[derive(Clone, Debug, Serialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum ContentState {
    Stored { text: String, source: ContentSource },
    Unavailable,
    TooLarge { bytes: u64 },
}

/// Parsed shell stages; these do not reconstruct an unavailable original command.
#[derive(Clone, Debug, Serialize, ToSchema)]
pub(crate) struct ShellContext {
    #[schema(schema_with = shell_parse_status_schema)]
    parse_status: ShellParseStatus,
    /// Each recorded stage in order; null for one whose program parsing couldn't identify.
    stages: Vec<Option<ShellStage>>,
}

fn shell_parse_status_schema() -> utoipa::openapi::schema::Object {
    utoipa::openapi::schema::ObjectBuilder::new()
        .schema_type(utoipa::openapi::schema::Type::String)
        .enum_values(Some(
            [
                ShellParseStatus::Clean,
                ShellParseStatus::Recovered,
                ShellParseStatus::Fatal,
                ShellParseStatus::Panicked,
            ]
            .map(ShellParseStatus::as_str),
        ))
        .build()
}

/// A tool call's recorded tool, from one deterministically selected tool-call row.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct ToolFacts {
    /// The tool's name.
    pub(crate) name: String,
    /// What runs the tool.
    pub(crate) tool_kind: ToolKind,
    /// The tool's category; null when it has none.
    #[schema(required = true)]
    pub(crate) category: Option<ToolCategory>,
}

/// One exact call with its independently selected arguments and result.
#[derive(Clone, Debug, Serialize, ToSchema)]
pub(crate) struct CallContent {
    call_id: String,
    tool: ToolFacts,
    #[schema(required = true)]
    shell: Option<ShellContext>,
    input: ContentState,
    result: ContentState,
}

/// The selected call and at most one exact, same-session parent context.
#[derive(Clone, Debug, Serialize, ToSchema)]
pub(crate) struct ToolContent {
    call: CallContent,
    #[schema(required = true)]
    parent_context: Option<CallContent>,
}

fn content_state(
    session: SessionId,
    call: EventId,
    source: SecretSource,
    text: Option<String>,
    bytes: Option<u64>,
    version: Option<u32>,
    hash: Option<String>,
) -> ContentState {
    match (text, bytes, version, hash) {
        (_, Some(bytes), _, _) if bytes > sessions::TOOL_CONTENT_MAX_BYTES => {
            ContentState::TooLarge { bytes }
        }
        (Some(text), Some(_), Some(normalizer_version), Some(content_hash)) => {
            ContentState::Stored {
                text,
                source: ContentSource {
                    session_id: session.to_string(),
                    source,
                    id: call.to_string(),
                    revision: ContentRevision {
                        normalizer_version,
                        content_hash,
                    },
                },
            }
        }
        _ => ContentState::Unavailable,
    }
}

fn call_content(session: SessionId, row: ToolContentRow) -> CallContent {
    CallContent {
        call_id: row.call_id.to_string(),
        tool: ToolFacts {
            name: row.name,
            tool_kind: row.tool_kind.into(),
            category: row.category.map(Into::into),
        },
        shell: row.parse_status.map(|status| ShellContext {
            parse_status: status,
            stages: row
                .stages
                .into_iter()
                // Only a known program has a subcommand, so a stage without one has nothing to show.
                .map(|stage| {
                    stage.program.map(|program| ShellStage {
                        program,
                        subcommand: stage.subcommand,
                    })
                })
                .collect(),
        }),
        input: content_state(
            session,
            row.call_id,
            SecretSource::ToolInput,
            row.input,
            row.input_bytes,
            row.input_version,
            row.input_hash,
        ),
        result: content_state(
            session,
            row.call_id,
            SecretSource::ToolResult,
            row.result,
            row.result_bytes,
            row.result_version,
            row.result_hash,
        ),
    }
}

/// Reads only this exact call and at most one unique, current, same-session parent.
#[utoipa::path(
    get, path = "/api/v0/sessions/{session_id}/tools/{call_id}/content", tag = "sessions",
    params(
        ("session_id" = String, Path, description = "The recorded session id"),
        ("call_id" = String, Path, description = "The stored tool call event id"),
    ),
    responses(
        (status = 200, description = "Masked exact tool content", body = ToolContent),
        (status = 400, description = "Invalid identifier", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "No call in this session", body = Problem, content_type = "application/problem+json"),
        (status = 500, description = "Read failed", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "Reader busy", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(crate) async fn tool_content(
    State(app): State<Arc<App>>,
    caller: Caller,
    PathParams(ToolContentPath {
        session_id,
        call_id,
    }): PathParams<ToolContentPath>,
) -> Result<Json<ToolContent>, Problem> {
    let tenant = app.content_reader_tenant(caller).await?;
    let session_id = session_id.find(&app, tenant).await?;
    let clickhouse = &app.stores.clickhouse;
    let parent = clickhouse
        .fetch(&sessions::tool_call_parent(tenant, session_id, call_id))
        .await
        .map_err(Problem::internal)?
        .into_iter()
        .find_map(|row| row.id);
    let mut rows = clickhouse
        .fetch(&sessions::tool_content(tenant, session_id, call_id, parent))
        .await
        .map_err(Problem::internal)?;
    let index = rows
        .iter()
        .position(|row| row.call_id == call_id)
        .ok_or_else(|| Problem::new(ProblemKind::NotFound))?;
    let call = call_content(session_id, rows.remove(index));
    let parent_context = rows.pop().map(|row| call_content(session_id, row));
    Ok(Json(ToolContent {
        call,
        parent_context,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_parse_status_schema_preserves_the_recorded_cases() {
        let schema = serde_json::to_value(shell_parse_status_schema()).expect("serializes");
        assert_eq!(
            schema["enum"],
            serde_json::json!(["clean", "recovered", "fatal", "panicked"])
        );
    }

    #[test]
    fn empty_content_stays_stored_and_oversize_has_no_body_or_reveal() {
        let session = "00000000000000000000000000000001"
            .parse()
            .expect("a session id");
        let call = "00000000000000000000000000000002"
            .parse()
            .expect("a call id");
        let empty = content_state(
            session,
            call,
            SecretSource::ToolInput,
            Some(String::new()),
            Some(0),
            Some(2),
            Some("9".to_owned()),
        );
        assert!(
            matches!(empty, ContentState::Stored { text, source } if text.is_empty() && source.session_id == session.to_string() && source.id == call.to_string())
        );
        let large = content_state(
            session,
            call,
            SecretSource::ToolInput,
            None,
            Some(sessions::TOOL_CONTENT_MAX_BYTES + 1),
            Some(2),
            Some("9".to_owned()),
        );
        let json = serde_json::to_value(large).expect("serializes");
        assert_eq!(json["kind"], "too_large");
        assert!(json.get("text").is_none() && json.get("source").is_none());
        assert!(matches!(
            content_state(
                session,
                call,
                SecretSource::ToolResult,
                None,
                None,
                None,
                None
            ),
            ContentState::Unavailable
        ));
    }
}

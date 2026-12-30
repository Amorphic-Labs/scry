//! agy 1.6.1 stores measurements and workspace identity outside the JSONL.
//! Project only these facts on the host: generator blobs also contain full prompts.

mod database;
mod generation;

use std::collections::BTreeMap;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use scry_pipeline::{
    Field, KindDeclaration, MapOutcome, MappedRows, NativeIds, Normalizer, RawInput, RawSignal,
    RowContext, StreamInventory,
};
use scry_schema::{
    ANTIGRAVITY_OBSERVED_NS_ATTRIBUTE, ANTIGRAVITY_TITLE_EVENT_KIND,
    ANTIGRAVITY_WORKSPACE_EVENT_KIND, AntigravityGenerationRow, CoreRow, CoreTable, EventId,
    HarnessKind, HostPath, LlmCallId, ModelId, NativeId, NormalizerId, Owner, RawTable, RecordKind,
    SessionEventRow, SessionId,
};
use serde::{Deserialize, Serialize};
use url::Url;
use uuid::Uuid;

use super::step_id;
pub(super) use database::Database;

/// Measurements from the CLI's summary and per-conversation SQLite databases.
pub(super) const STREAM: &str = "antigravity.metadata";
const OWNER: Owner<'static> = Owner::Harness(&HarnessKind::Antigravity);

#[derive(Debug, Serialize, Deserialize)]
struct Snapshot {
    conversation_id: Uuid,
    modified: DateTime<Utc>,
    observed_at: DateTime<Utc>,
    title: Option<Box<str>>,
    #[serde(default, skip_serializing_if = "Workspace::is_unreadable")]
    workspace: Workspace,
    generations: Vec<Generation>,
}

// A missing key preserves the last readable folder; an explicit null clears it.
#[derive(Debug, Default, Deserialize, Serialize, Hash)]
#[serde(untagged)]
enum Workspace {
    Local(HostPath),
    Cleared,
    #[default]
    #[serde(skip)]
    Unreadable,
}

impl Workspace {
    fn is_unreadable(&self) -> bool {
        matches!(self, Self::Unreadable)
    }
}

// Project one local path before export. Remote URIs can carry credentials.
fn workspace(uris: &[String]) -> Option<HostPath> {
    let [uri] = uris else { return None };
    let url = Url::parse(uri).ok()?;
    if url.scheme() != "file"
        || url.host().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    let path = url.to_file_path().ok()?;
    path.to_str().filter(|p| !p.contains('\0'))?.parse().ok()
}

#[derive(Debug, Serialize, Deserialize, Hash)]
struct Generation {
    step_index: u64,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
    ttft_ms: Option<u64>,
    output_reasoning: Option<u64>,
    response_model: Option<ModelId>,
}

fn native(id: Uuid) -> NativeId {
    id.to_string().parse().expect("a UUID is a valid native id")
}

/// Index even an otherwise malformed snapshot under the conversation replay will read.
pub(super) fn ids(body: &str) -> NativeIds {
    #[derive(Debug, Deserialize)]
    struct Identity {
        conversation_id: Uuid,
    }
    NativeIds {
        session: serde_json::from_str::<Identity>(body)
            .ok()
            .map(|id| native(id.conversation_id)),
        ..NativeIds::default()
    }
}

/// The sole reader and counter for the metadata stream.
pub(super) struct Measurements {
    id: NormalizerId,
    inputs: [RawInput; 1],
}

impl Default for Measurements {
    fn default() -> Self {
        fn kind() -> RecordKind {
            "conversation".parse().expect("valid kind")
        }

        let id: NormalizerId = STREAM.parse().expect("valid normalizer");
        let fields = [
            Field::column("conversation_id", "core_session_event.session_id"),
            Field::column("modified", "core_session_event.ts"),
            Field::column("observed_at", "core_session_event.attributes"),
            Field::column("title", "core_session_event.title"),
            Field::column("workspace", "core_session_event.title"),
            Field::column("generations", "core_antigravity_generation.session_id"),
            Field::column(
                "generations[].step_index",
                "core_antigravity_generation.llm_call_id",
            ),
            Field::column(
                "generations[].start",
                "core_antigravity_generation.start_time",
            ),
            Field::column("generations[].end", "core_antigravity_generation.end_time"),
            Field::column(
                "generations[].ttft_ms",
                "core_antigravity_generation.ttft_ms",
            ),
            Field::column(
                "generations[].output_reasoning",
                "core_antigravity_generation.output_reasoning",
            ),
            Field::column(
                "generations[].response_model",
                "core_antigravity_generation.response_model",
            ),
        ];
        let inventory = StreamInventory::new(
            RawTable::Logs,
            STREAM.parse().expect("valid stream"),
            |_| Some(kind()),
            id.clone(),
            [(kind(), KindDeclaration::read(id.clone(), [], fields.into()))],
        );
        Self {
            id,
            inputs: [RawInput {
                inventory: Arc::new(inventory),
            }],
        }
    }
}

impl Normalizer for Measurements {
    fn id(&self) -> &NormalizerId {
        &self.id
    }

    fn version(&self) -> u32 {
        1
    }

    fn inputs(&self) -> &[RawInput] {
        &self.inputs
    }

    fn map(&self, record: RowContext<'_>) -> MapOutcome {
        let RawSignal::Log(log) = &record.raw().signal else {
            return MapOutcome::Malformed;
        };
        let Ok(snapshot) = serde_json::from_str::<Snapshot>(&log.body) else {
            return MapOutcome::Malformed;
        };
        let session = native(snapshot.conversation_id);
        let session_id = SessionId::derive(OWNER, &[&session]);
        let Some(observed) = snapshot.observed_at.timestamp_nanos_opt() else {
            return MapOutcome::Malformed;
        };
        if snapshot.modified.timestamp_nanos_opt().is_none() {
            return MapOutcome::Malformed;
        }
        // Keep explicit clears: a later empty title or ambiguous workspace must
        // not leave the old value attached to a resumed conversation.
        let title = snapshot.title.filter(|s| !s.trim().is_empty());
        let folder = match snapshot.workspace {
            Workspace::Local(path) => {
                if !path.as_str().starts_with('/') || path.as_str().contains('\0') {
                    return MapOutcome::Malformed;
                }
                Some((ANTIGRAVITY_WORKSPACE_EVENT_KIND, Some(path.as_str().into())))
            }
            Workspace::Cleared => Some((ANTIGRAVITY_WORKSPACE_EVENT_KIND, None)),
            Workspace::Unreadable => None,
        };
        let mut rows = Vec::with_capacity(2 + snapshot.generations.len());
        for (kind, title) in std::iter::once((ANTIGRAVITY_TITLE_EVENT_KIND, title)).chain(folder) {
            // The CLI can report A → B → A at one modification time. The
            // captured observation survives chunking, redelivery and replay.
            let key = format!("{kind}:{observed}")
                .parse()
                .expect("fixed kind and decimal observation time");
            let id = EventId::derive_in(CoreTable::SessionEvent, OWNER, &[&session, &key]);
            rows.push(CoreRow::SessionEvent(Box::new(SessionEventRow {
                header: record.header(
                    id,
                    snapshot.modified,
                    BTreeMap::from([(
                        ANTIGRAVITY_OBSERVED_NS_ATTRIBUTE.into(),
                        observed.to_string(),
                    )]),
                ),
                session_id,
                turn_id: None,
                kind: kind.parse().expect("fixed event kind"),
                title,
            })));
        }
        for generation in snapshot.generations {
            let index = step_id(generation.step_index);
            let call = LlmCallId::derive(OWNER, &[&session, &index]);
            // A late generator can complete an earlier, partial measurement.
            // JSON escapes the key separator even in an upstream model name.
            let Ok(revision) = serde_json::to_string(&generation) else {
                return MapOutcome::Malformed;
            };
            let Ok(revision) = revision.parse() else {
                return MapOutcome::Malformed;
            };
            let id = EventId::derive_in(
                CoreTable::AntigravityGeneration,
                OWNER,
                &[&session, &revision],
            );
            let measurement = AntigravityGenerationRow {
                header: record.header(id, generation.start, BTreeMap::new()),
                session_id,
                llm_call_id: call,
                start_time: generation.start,
                end_time: generation.end,
                ttft_ms: generation.ttft_ms,
                output_reasoning: generation.output_reasoning,
                response_model: generation.response_model,
            };
            if !measurement.has_valid_timing() {
                return MapOutcome::Malformed;
            }
            rows.push(CoreRow::AntigravityGeneration(Box::new(measurement)));
        }
        MappedRows::new(rows).map_or(MapOutcome::Unmapped, MapOutcome::Mapped)
    }
}

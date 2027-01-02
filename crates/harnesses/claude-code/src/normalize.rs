//! Normalizers, in two modules, `conversation` and `tools`.

pub(crate) mod conversation;
pub(crate) mod inventory;
pub(crate) mod tools;

use std::collections::BTreeMap;
use std::sync::Arc;

use scry_pipeline::{RawInput, StreamInventory};
use scry_schema::{CLAUDE_CODE_WORKFLOW_RUN_ID_ATTRIBUTE, NativeId, NormalizerId};
use serde::Deserialize;

use crate::capture::lenient;

/// A normalizer's identity: its id and the streams it reads.
struct Identity {
    id: NormalizerId,
    inputs: Box<[RawInput]>,
}

impl Identity {
    /// The normalizer `id`, one of [`inventory`]'s ids, reading the streams `inventories`
    /// describe.
    fn new(id: &str, inventories: impl IntoIterator<Item = Arc<StreamInventory>>) -> Self {
        Self {
            id: inventory::id(id),
            inputs: inventories
                .into_iter()
                .map(|inventory| RawInput { inventory })
                .collect(),
        }
    }
}

/// The attributes of a row whose record names Workflow run `run_id`, by which the session facts
/// find the call that started an agent, since the call's result names the run and no agent.
fn workflow_run_attributes(run_id: Option<&NativeId>) -> BTreeMap<String, String> {
    run_id
        .map(|run_id| {
            (
                CLAUDE_CODE_WORKFLOW_RUN_ID_ATTRIBUTE.to_owned(),
                run_id.to_string(),
            )
        })
        .into_iter()
        .collect()
}

/// Where a forked session's copied line came from: the original session and line.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ForkedFrom {
    #[serde(default, deserialize_with = "lenient")]
    pub(crate) session_id: Option<NativeId>,
    #[serde(default, deserialize_with = "lenient")]
    pub(crate) message_uuid: Option<NativeId>,
}

impl ForkedFrom {
    /// Whether it names both the original session and line, which makes its line a forked
    /// session's copy: the original's own line writes its rows, with offsets in the original's
    /// file, whichever file arrives first.
    pub(crate) const fn names_the_original(&self) -> bool {
        self.session_id.is_some() && self.message_uuid.is_some()
    }
}

//! Normalizers, in two modules, `conversation` and `tools`, and the record kinds of each stream
//! they read.

pub(crate) mod conversation;
pub(crate) mod inventory;
pub(crate) mod tools;

use std::sync::Arc;

use scry_pipeline::{RawInput, RawRecord, StreamInventory};
use scry_schema::{NativeId, NormalizerId};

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
            id: inventory::normalizer_id(id),
            inputs: inventories
                .into_iter()
                .map(|inventory| RawInput { inventory })
                .collect(),
        }
    }
}

/// The name of rollout line `raw` by its place in its file, for a line that carries no id: every
/// copy of a thread's rollout holds the line there.
fn position(raw: &RawRecord) -> Option<NativeId> {
    format!("offset:{}", raw.file_offset()?).parse().ok()
}

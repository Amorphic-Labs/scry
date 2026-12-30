//! `core_content_extra_fields`: the fields of a record that no column reads.

use serde::{Deserialize, Serialize};

use crate::class::Column;
use crate::{RecordKind, RowHeader, SessionId};

/// The most bytes of a field's JSON text a row keeps.
const VALUE_BYTES_MAX: usize = 64 * 1024;

/// A `core_content_extra_fields` row: one field of a record that its kind's inventory doesn't
/// read.
///
/// The normalizer that counts the record keeps it, under an `event_id` from the record's
/// session, its content and the field's path
/// ([`EventId::for_extra_field`](crate::EventId::for_extra_field)).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContentExtraFieldRow {
    /// The row header.
    #[serde(flatten)]
    pub header: RowHeader,
    /// The session the harness's ids place the record in; `None` when the record names none.
    pub session_id: Option<SessionId>,
    /// The record's kind.
    pub record_kind: RecordKind,
    /// Where the field is, array indices collapsed, and a declared keyed object's keys, keys that
    /// aren't field names and span event names that aren't as `*`.
    pub path: Box<str>,
    /// The field's value as JSON text, cut to at most 64 KiB on a UTF-8 character boundary.
    pub value: Box<str>,
    /// The length in bytes of the field's whole JSON text.
    pub value_length: u64,
    /// The secret values masked out of the content columns, by the index their
    /// `[secret:<rule>:<index>]` placeholders name; empty when nothing was masked.
    pub secrets: Box<[Box<str>]>,
}

impl ContentExtraFieldRow {
    /// The row of the field at `path` of a `record_kind` record in `session_id`, whose value is
    /// the JSON text `value`, which it keeps up to 64 KiB.
    pub fn new(
        header: RowHeader,
        session_id: Option<SessionId>,
        record_kind: RecordKind,
        path: String,
        mut value: String,
    ) -> Self {
        let value_length = u64::try_from(value.len()).expect("a length fits in 64 bits");
        value.truncate(value.floor_char_boundary(VALUE_BYTES_MAX));
        Self {
            header,
            session_id,
            record_kind,
            path: path.into(),
            value: value.into(),
            value_length,
            secrets: Box::default(),
        }
    }
}

pub(super) const COLUMNS: &[Column] = &[
    Column::meta("session_id"),
    Column::meta("record_kind"),
    Column::meta("path"),
    // A field no column reads may hold a prompt's text.
    Column::content("value"),
    Column::meta("value_length"),
    Column::secret("secrets"),
];

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::CoreTable;
    use crate::entity::fixtures::{assert_round_trip, header, id};

    pub(crate) fn content_extra_field_row() -> ContentExtraFieldRow {
        ContentExtraFieldRow::new(
            header(CoreTable::ContentExtraFields, "x-1"),
            Some(id("s-1")),
            "assistant".parse().expect("valid kind"),
            "message.brand_new".to_owned(),
            r#""shiny""#.to_owned(),
        )
    }

    #[test]
    fn content_extra_field_round_trip() {
        assert_round_trip(CoreTable::ContentExtraFields, &content_extra_field_row());
        assert_round_trip(
            CoreTable::ContentExtraFields,
            &ContentExtraFieldRow {
                session_id: None,
                ..content_extra_field_row()
            },
        );
    }

    #[test]
    fn a_value_is_cut_at_64_kib_on_a_character_boundary_and_keeps_its_whole_length() {
        let row = |value: String| {
            ContentExtraFieldRow::new(
                header(CoreTable::ContentExtraFields, "x-1"),
                None,
                "assistant".parse().expect("valid kind"),
                "a".to_owned(),
                value,
            )
        };
        let fits = "a".repeat(VALUE_BYTES_MAX);
        assert_eq!(*row(fits.clone()).value, *fits);

        // A two-byte character straddles the limit, so the cut falls before it.
        let straddling = format!("{}é{}", "a".repeat(VALUE_BYTES_MAX - 1), "b".repeat(10));
        let cut = row(straddling);
        assert_eq!(*cut.value, *"a".repeat(VALUE_BYTES_MAX - 1));
        assert_eq!(cut.value_length, 65_547);
    }
}

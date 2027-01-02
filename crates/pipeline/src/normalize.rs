//! Normalizers turn raw records into core rows.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use scry_schema::{CoreRow, EventId, NormalizerId, RowHeader};

use crate::{RawInput, RawRecord};

/// Versioned, deterministic code that maps raw records of its inputs to core rows.
///
/// `map` sees one record and nothing else: its output depends only on that record, never on
/// the clock, randomness, the environment or what came before. Facts that need another
/// record become end facts or links.
pub trait Normalizer: Send + Sync {
    /// The normalizer's id, which with its version keys its cursor and insert tokens.
    fn id(&self) -> &NormalizerId;

    /// The version; a bump replays raw into a new table version.
    fn version(&self) -> u32;

    /// The streams it reads, per raw table.
    fn inputs(&self) -> &[RawInput];

    /// Whether this reader takes all records independently of the conversation's
    /// kind declarations. The stream's accounting reader still counts each one.
    fn reads_whole_stream(&self) -> bool {
        false
    }

    /// Maps one record: `record.raw()` is the record, and `record.header(..)` builds the
    /// columns that come from it.
    fn map(&self, record: RowContext<'_>) -> MapOutcome;
}

/// What a normalizer did with one record of a kind it reads.
///
/// The loop inserts the rows, and counts the outcome when the normalizer accounts for the
/// record's kind.
#[derive(Clone, Debug, PartialEq, Eq)]
#[must_use = "a dropped outcome loses the record's rows or its count"]
pub enum MapOutcome {
    /// The record's rows.
    Mapped(MappedRows),
    /// A named rule says the record writes nothing here (a re-appended copy, a payload that
    /// carries nothing a column holds).
    Skipped(SkipRule),
    /// The record is well-formed, but no rule covers it; it stays in raw, counted.
    Unmapped,
    /// The record breaks its harness's schema: a field the harness always writes is missing or
    /// has the wrong type. It stays in raw, counted apart from unmapped records.
    Malformed,
}

/// A rule under which a record writes nothing, and where the harness says why.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SkipRule {
    /// The rule's stable name, which `core_pipeline_range` counts under.
    pub name: RuleName,
    /// The harness source or docs that show the record carries nothing to keep, with its pinned
    /// version (`codex-rs/protocol/src/protocol.rs:1469 @ rust-v0.165.0`).
    pub source: &'static str,
    /// What a record the rule skips is, which decides whether it keeps its extra fields.
    pub record: SkippedRecord,
}

/// What a record skipped under a rule is, which decides whether it keeps its extra fields.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SkippedRecord {
    /// A copy of a record or fact stored elsewhere, whose original keeps the fields: it keeps no
    /// extra fields, nor does the copy that first writes a row under the rule
    /// ([`MappedRows::copy_of`]).
    Copy,
    /// A record of a read kind that has nothing to write and copies no other record: it keeps its
    /// undeclared and gap fields, as a mapped record does, since nothing else holds them.
    NothingToWrite,
    /// A record of a kind its inventory skips whole ([`crate::KindDeclaration::Skip`]), which
    /// declares no fields to tell extra ones from: it keeps no extra fields. A kind skipped whole
    /// keeps none whatever its rule says.
    SkippedKind,
}

/// A skip rule's stable name (`bookkeeping`), a key of `core_pipeline_range`'s skipped counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RuleName(&'static str);

impl RuleName {
    /// The rule name `name`; a harness declares each as a constant.
    ///
    /// # Panics
    ///
    /// When `name` is empty, which fails to compile in a constant.
    pub const fn new(name: &'static str) -> Self {
        assert!(!name.is_empty(), "a rule name is never empty");
        Self(name)
    }

    /// The name's text.
    pub const fn as_str(self) -> &'static str {
        self.0
    }
}

/// The rows one record maps to: never empty, so a mapped record always writes a row.
#[derive(Clone, Debug, PartialEq, Eq)]
#[must_use = "mapped rows write nothing until the loop inserts them"]
pub struct MappedRows {
    rows: Box<[CoreRow]>,
    /// The rule the record is a known copy under ([`Self::copy_of`]); `None` for a record under
    /// no rule.
    pub(crate) copy_rule: Option<SkipRule>,
}

impl MappedRows {
    /// The rows, or `None` when there are none; a record that writes nothing is
    /// [`MapOutcome::Skipped`] by a rule.
    pub fn new(rows: Vec<CoreRow>) -> Option<Self> {
        (!rows.is_empty()).then(|| Self {
            rows: rows.into_boxed_slice(),
            copy_rule: None,
        })
    }

    /// The rows of a record that is a known copy under `rule`: the record that first writes one
    /// of them counts as mapped, and every other as skipped under `rule`, never as a duplicate.
    pub fn copy_of(self, rule: SkipRule) -> Self {
        Self {
            copy_rule: Some(rule),
            ..self
        }
    }

    /// The rows, in the order the normalizer made them.
    pub fn as_slice(&self) -> &[CoreRow] {
        &self.rows
    }

    /// Takes the rows out.
    pub fn into_rows(self) -> Box<[CoreRow]> {
        self.rows
    }
}

impl From<CoreRow> for MappedRows {
    fn from(row: CoreRow) -> Self {
        Self {
            rows: Box::new([row]),
            copy_rule: None,
        }
    }
}

/// One record as a normalizer reads it: the raw record, and the columns of a row that come
/// from it.
#[derive(Clone, Copy, Debug)]
pub struct RowContext<'r> {
    record: &'r RawRecord,
    normalizer_version: u32,
}

impl<'r> RowContext<'r> {
    /// The context of `record` for a normalizer at `normalizer_version`.
    pub const fn new(record: &'r RawRecord, normalizer_version: u32) -> Self {
        Self {
            record,
            normalizer_version,
        }
    }

    /// The record.
    pub const fn raw(&self) -> &'r RawRecord {
        self.record
    }

    /// The header of a row from this record: the normalizer supplies the id, the
    /// time and the unmapped attributes; tenant, host, stream, harness version, normalizer
    /// version and raw position come from the record.
    pub fn header(
        &self,
        event_id: EventId,
        ts: DateTime<Utc>,
        attributes: BTreeMap<String, String>,
    ) -> RowHeader {
        RowHeader {
            tenant_id: self.record.tenant_id,
            event_id,
            ts,
            host: self.record.host,
            stream: self.record.stream.clone(),
            harness_version: self.record.harness_version.clone(),
            normalizer_version: self.normalizer_version,
            raw_ref: self.record.raw_ref(),
            attributes,
        }
    }
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;
    use scry_schema::{
        HarnessKind, HostId, Owner, RawRef, RawTable, SessionEndRow, SessionId, StepStatus,
        TenantId,
    };
    use uuid::Uuid;

    use super::*;
    use crate::{RawLog, RawSignal};

    #[test]
    #[should_panic(expected = "a rule name is never empty")]
    fn an_empty_rule_name_is_refused() {
        let _ = RuleName::new("");
    }

    #[test]
    fn a_rule_name_reads_back_as_written() {
        assert_eq!(RuleName::new("bookkeeping").as_str(), "bookkeeping");
    }

    fn record(host: Option<HostId>, harness_version: Option<&str>) -> RawRecord {
        let at = Utc
            .with_ymd_and_hms(2026, 1, 2, 3, 4, 5)
            .single()
            .expect("a valid time");
        RawRecord {
            block: 7,
            offset: 2,
            tenant_id: TenantId::from_uuid(Uuid::from_u128(1)),
            stream: "synthetic.transcript".parse().expect("valid stream"),
            resource: BTreeMap::new(),
            host,
            harness_version: harness_version.map(|v| v.parse().expect("valid version")),
            signal: RawSignal::Log(RawLog {
                timestamp: at,
                event_name: String::new(),
                body: "{}".to_owned(),
                attributes: BTreeMap::new(),
                trace_id: None,
                span_id: None,
            }),
        }
    }

    #[test]
    fn row_header_takes_provenance_from_the_record() {
        let host = HostId::from_uuid(Uuid::from_u128(9));
        let raw = record(Some(host), Some("1.0.0"));
        let kind: HarnessKind = "synthetic".parse().expect("valid kind");
        let session = "s-1".parse().expect("valid native id");
        let id = SessionId::derive(Owner::Harness(&kind), &[&session]).into();
        let at = Utc
            .with_ymd_and_hms(2026, 1, 1, 0, 0, 0)
            .single()
            .expect("a valid time");

        let header = RowContext::new(&raw, 3).header(id, at, BTreeMap::new());
        assert_eq!(header.host, Some(host));
        assert_eq!(
            header
                .harness_version
                .as_ref()
                .map(scry_schema::HarnessVersion::as_str),
            Some("1.0.0")
        );
        assert_eq!(header.normalizer_version, 3);
        assert_eq!(
            header.raw_ref,
            RawRef {
                table: RawTable::Logs,
                block: 7,
                offset: 2,
            }
        );
        assert_eq!(header.tenant_id, raw.tenant_id);
    }

    #[test]
    fn mapped_rows_are_never_empty() {
        assert_eq!(MappedRows::new(Vec::new()), None);

        let raw = record(None, None);
        let context = RowContext::new(&raw, 1);
        let at = Utc
            .with_ymd_and_hms(2026, 1, 2, 3, 4, 5)
            .single()
            .expect("a valid time");
        let end = |native: u128| {
            CoreRow::SessionEnd(Box::new(SessionEndRow {
                header: context.header(
                    EventId::from_bytes(native.to_be_bytes()),
                    at,
                    BTreeMap::new(),
                ),
                session_id: SessionId::from_bytes(native.to_be_bytes()),
                end_time: at,
                status: StepStatus::Ok,
                reason: None,
            }))
        };
        let rows = vec![end(2), end(1)];
        assert_eq!(
            MappedRows::new(rows.clone())
                .as_ref()
                .map(MappedRows::as_slice),
            Some(&rows[..])
        );
    }
}

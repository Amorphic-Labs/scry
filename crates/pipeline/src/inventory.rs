//! What each stream's records can be, as its harness declares them, how one record is routed
//! to the normalizers that read its kind and counted once, and which of its fields are extra.

use std::collections::BTreeMap;

use scry_schema::{CoreRow, NormalizerId, RawTable, RecordKind, StreamName};

use crate::envelope::OVERSIZED;
use crate::fields::extra_fields;
use crate::{
    ExtraField, Field, MapOutcome, MappedRows, Normalizer, REPLACED_RULE, RawRecord, RawSignal,
    RowContext, SkipRule, SkippedRecord,
};

/// Declares the record kinds a normalizer reads from `Variant => "name"` pairs.
///
/// It writes the enum, `ALL` in declaration order, `as_str`, the kind's name as its stream's
/// inventory routes it, and `parse`, its inverse. Each name is written once, so no kind lacks
/// its name or its place in `ALL`.
#[macro_export]
macro_rules! read_kinds {
    (
        $(#[$meta:meta])*
        $vis:vis enum $kind:ident {
            $($variant:ident => $name:literal,)+
        }
    ) => {
        $(#[$meta])*
        #[derive(Clone, Copy)]
        $vis enum $kind {
            $($variant,)+
        }

        impl $kind {
            /// Every kind, in declaration order.
            $vis const ALL: [Self; [$($name),+].len()] = [$(Self::$variant),+];

            /// The kind's name.
            $vis const fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $name,)+
                }
            }

            /// The kind `name` names; `None` for a kind this normalizer doesn't read.
            $vis fn parse(name: &str) -> ::std::option::Option<Self> {
                match name {
                    $($name => ::std::option::Option::Some(Self::$variant),)+
                    _ => ::std::option::Option::None,
                }
            }
        }
    };
}

/// One stream's closed inventory of record kinds: the raw table and stream it describes, how a
/// record's kind is read, and for each kind the normalizers that read it or the rule that skips
/// it.
///
/// The stream's owner counts the records nobody reads: kinds skipped by a rule, kinds declared
/// unmapped and kinds the inventory doesn't declare (both as unmapped), records whose kind
/// can't be read (as malformed) and oversized placeholders. Every other record is counted by its kind's accounting normalizer.
/// Whoever counts a record also counts its kind's setup flag when the record shows it.
#[derive(Debug)]
pub struct StreamInventory {
    table: RawTable,
    stream: StreamName,
    kind_of: fn(&RawRecord) -> Option<RecordKind>,
    owner: NormalizerId,
    kinds: BTreeMap<RecordKind, KindDeclaration>,
    flags: BTreeMap<RecordKind, FlagCheck>,
}

/// A harness setting a record shows by how it was written, such as one that redacts it: counted
/// beside the record's outcome, whatever that is, and never changing it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SetupFlag {
    /// The harness left a tool's details out of its telemetry.
    RedactedToolDetails,
    /// The harness redacted a prompt's text in its telemetry.
    RedactedPrompts,
}

impl SetupFlag {
    /// The flag's stable name, a key of `core_pipeline_range`'s flagged counts.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::RedactedToolDetails => "redacted_tool_details",
            Self::RedactedPrompts => "redacted_prompts",
        }
    }
}

/// How the records of one kind show a setup flag.
#[derive(Clone, Copy, Debug)]
pub struct FlagCheck {
    /// The setup flag a record of the kind shows when `is_flagged` holds.
    pub flag: SetupFlag,
    /// Whether a record shows it.
    pub is_flagged: fn(&RawRecord) -> bool,
}

/// What a declared kind's records go to: the normalizers that read them, the rule that skips
/// them, or the gap that leaves them unmapped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KindDeclaration {
    /// Normalizers that map the kind's records; one of them counts each record.
    Read {
        /// The normalizer whose outcome counts each record.
        accounted_by: NormalizerId,
        /// Other normalizers that map the records too, whose outcomes aren't counted.
        also_read_by: Box<[NormalizerId]>,
        /// Every field the kind's records can carry, and what becomes of each.
        fields: Box<[Field]>,
    },
    /// A rule under which every record of the kind writes nothing, so no normalizer reads it.
    Skip(SkipRule),
    /// A kind that carries data a column could hold, but no normalizer maps yet: its records
    /// count as unmapped, so the gap shows in the miss rate until a normalizer reads it.
    Unmapped {
        /// The harness source or docs that show what the kind carries, with its pinned version.
        source: &'static str,
    },
}

impl KindDeclaration {
    /// Read by `accounted_by`, which counts each record, and by `also_read_by`, of records that
    /// carry `fields`.
    pub fn read(
        accounted_by: NormalizerId,
        also_read_by: impl IntoIterator<Item = NormalizerId>,
        fields: Box<[Field]>,
    ) -> Self {
        Self::Read {
            accounted_by,
            also_read_by: also_read_by.into_iter().collect(),
            fields,
        }
    }

    /// Whether `normalizer` maps the kind's records.
    pub(crate) fn is_read_by(&self, normalizer: &NormalizerId) -> bool {
        match self {
            Self::Read {
                accounted_by,
                also_read_by,
                ..
            } => accounted_by == normalizer || also_read_by.contains(normalizer),
            Self::Skip(_) | Self::Unmapped { .. } => false,
        }
    }
}

/// A metric point's kind: its metric's name; `None` for a record that is no metric point, or
/// whose name can't be a kind.
pub fn metric_kind(record: &RawRecord) -> Option<RecordKind> {
    match &record.signal {
        RawSignal::Metric(metric) => metric.name.parse().ok(),
        RawSignal::Log(_) | RawSignal::Span(_) => None,
    }
}

impl StreamInventory {
    /// The inventory of `stream` in `table`, whose records' kinds `kind_of` reads (`None` when
    /// a record's kind can't be read), owned by `owner`, declaring `kinds`.
    ///
    /// # Panics
    ///
    /// When a kind is declared twice: the inventory is the harness module's own table, so that
    /// is a bug in it.
    pub fn new(
        table: RawTable,
        stream: StreamName,
        kind_of: fn(&RawRecord) -> Option<RecordKind>,
        owner: NormalizerId,
        kinds: impl IntoIterator<Item = (RecordKind, KindDeclaration)>,
    ) -> Self {
        let mut declared = BTreeMap::new();
        for (kind, declaration) in kinds {
            let previous = declared.insert(kind, declaration);
            assert!(previous.is_none(), "a kind is declared once");
        }
        Self {
            table,
            stream,
            kind_of,
            owner,
            kinds: declared,
            flags: BTreeMap::new(),
        }
    }

    /// The inventory with `flags`, each counted on the records of its declared kind.
    ///
    /// # Panics
    ///
    /// When a flagged kind isn't declared, or a kind gets two flags: a bug in the harness
    /// module's own table.
    #[must_use]
    pub fn with_flags(mut self, flags: impl IntoIterator<Item = (RecordKind, FlagCheck)>) -> Self {
        for (kind, check) in flags {
            assert!(self.kinds.contains_key(&kind), "a flagged kind is declared");
            let previous = self.flags.insert(kind, check);
            assert!(previous.is_none(), "a kind has one flag");
        }
        self
    }

    /// The raw table whose records the inventory describes.
    pub const fn table(&self) -> RawTable {
        self.table
    }

    /// The stream, within the table, whose records the inventory describes.
    pub const fn stream(&self) -> &StreamName {
        &self.stream
    }

    /// The kind of `record`; `None` when it can't be read.
    pub fn kind_of(&self, record: &RawRecord) -> Option<RecordKind> {
        (self.kind_of)(record)
    }

    /// The normalizer that counts the records nobody reads.
    pub const fn owner(&self) -> &NormalizerId {
        &self.owner
    }

    /// The declared kinds, in kind order.
    pub fn kinds(&self) -> impl Iterator<Item = (&RecordKind, &KindDeclaration)> {
        self.kinds.iter()
    }

    /// The flagged kinds and how each shows its flag, in kind order.
    pub fn flags(&self) -> impl Iterator<Item = (&RecordKind, &FlagCheck)> {
        self.flags.iter()
    }

    /// How `kind` is declared; `None` when it isn't.
    pub fn declaration(&self, kind: &RecordKind) -> Option<&KindDeclaration> {
        self.kinds.get(kind)
    }

    /// The setup flag `record`, of `kind`, shows; `None` when its kind has none or it doesn't.
    fn flagged_by(&self, kind: &RecordKind, record: &RawRecord) -> Option<SetupFlag> {
        let check = self.flags.get(kind)?;
        (check.is_flagged)(record).then_some(check.flag)
    }
}

/// One record as one normalizer takes it: the rows it maps the record to, and how the record
/// was counted, with its extra fields, when this normalizer counts it.
#[derive(Debug, Default, PartialEq, Eq)]
#[must_use = "a dropped result loses the record's rows and its count"]
pub struct Normalized {
    /// The rows; `None` when the normalizer doesn't read the record's kind or wrote nothing.
    pub rows: Option<MappedRows>,
    /// How the record was counted; `None` when another normalizer counts it.
    pub counted: Option<Counted>,
}

/// How one record was counted, and the fields of it no column reads, which the normalizer that
/// counts it keeps.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Counted {
    /// The record's kind; `None` when it couldn't be read.
    pub kind: Option<RecordKind>,
    /// What became of the record.
    pub outcome: RecordOutcome,
    /// The setup flag of its kind the record shows; `None` when it shows none.
    pub flagged_by: Option<SetupFlag>,
    /// The record's extra fields, kept only when it is mapped, unmapped or skipped with nothing to
    /// write: a read kind's undeclared and gap fields, and every field of a kind declared unmapped
    /// or not declared. A mapped record's are written even when its pass counts it as a duplicate,
    /// as a record that repeats a stored fact can carry new fields.
    pub extra_fields: Vec<ExtraField>,
}

/// What became of one record, counted once across the normalizers that read it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordOutcome {
    /// Its accounting normalizer wrote rows for it.
    Mapped,
    /// Its accounting normalizer wrote rows for it as a known copy under a rule
    /// ([`MappedRows::copy_of`]): the record that first writes one of the rows counts as mapped,
    /// and every other as skipped under the rule ([`WriterOutcome`]).
    KnownCopy(SkipRule),
    /// A named rule says it writes nothing.
    Skipped(SkipRule),
    /// Well-formed, but no rule covers it, or its kind isn't declared.
    Unmapped,
    /// It breaks its harness's schema, its kind can't be read, or a row it maps holds a time a
    /// core row can't store ([`CoreRow::has_storable_times`]).
    Malformed,
    /// The agent sent an empty placeholder in its place, because it was too large.
    Oversized,
}

/// What a record that wrote rows ([`RecordOutcome::Mapped`] or [`RecordOutcome::KnownCopy`])
/// counts as, once its pass knows whether it first wrote one of them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriterOutcome {
    /// It first wrote one of its rows.
    Mapped,
    /// Its rows were all written before and it is no known copy: an agent's re-send, or a
    /// harness record that repeats a stored fact, as a resumed session's start does.
    Duplicate,
    /// Its rows were all written before and it is a known copy under the rule.
    Skipped(SkipRule),
}

impl RecordOutcome {
    /// Whether a record with this outcome may keep its extra fields: one that is mapped or
    /// unmapped, or one skipped under a rule as a record with nothing to write. A copy has its
    /// original's fields, which that record keeps, and a malformed or oversized record has none to
    /// trust.
    pub(crate) const fn has_extra_fields(self) -> bool {
        match self {
            Self::Mapped | Self::Unmapped => true,
            Self::Skipped(rule) => matches!(rule.record, SkippedRecord::NothingToWrite),
            Self::KnownCopy(_) | Self::Malformed | Self::Oversized => false,
        }
    }
}

impl WriterOutcome {
    /// The outcome of a record that wrote rows, a known copy under `copy_rule` when it has one,
    /// that first wrote one of them when `is_first_writer`.
    pub const fn new(copy_rule: Option<SkipRule>, is_first_writer: bool) -> Self {
        match (is_first_writer, copy_rule) {
            (true, _) => Self::Mapped,
            (false, Some(rule)) => Self::Skipped(rule),
            (false, None) => Self::Duplicate,
        }
    }
}

impl Normalized {
    /// Routes `record` by its stream's inventory: `normalizer` maps it when it reads the
    /// record's kind, and counts it and finds its extra fields when it accounts for that kind,
    /// or owns the stream and nobody reads the record. A record of a stream `normalizer` doesn't
    /// read writes and counts nothing. A mapped record with a row that holds a time a core row
    /// can't store counts as malformed and writes no rows. A record that a later reading of its file
    /// replaced ([`RawRecord::is_replaced`]) writes no rows either, and counts as skipped.
    pub fn new(normalizer: &dyn Normalizer, record: &RawRecord) -> Self {
        let table = record.signal.table();
        let Some(inventory) = normalizer
            .inputs()
            .iter()
            .map(|input| &*input.inventory)
            .find(|inventory| inventory.table == table && inventory.stream == record.stream)
        else {
            return Self::default();
        };
        let id = normalizer.id();

        // Records nobody reads are the owner's to count, and an unmapped one's fields its to keep.
        // A kind skipped whole keeps none, whatever its rule says: it declares no fields.
        let unread = |kind: Option<RecordKind>, outcome: RecordOutcome| {
            if inventory.owner != *id {
                return Self::default();
            }
            Self {
                rows: None,
                counted: Some(Counted {
                    flagged_by: kind
                        .as_ref()
                        .and_then(|kind| inventory.flagged_by(kind, record)),
                    kind,
                    outcome,
                    extra_fields: if outcome == RecordOutcome::Unmapped {
                        extra_fields(record, &[])
                    } else {
                        Vec::new()
                    },
                }),
            }
        };
        if record.is_replaced() {
            return unread(
                inventory.kind_of(record),
                RecordOutcome::Skipped(REPLACED_RULE),
            );
        }
        if matches!(&record.signal, RawSignal::Log(log) if log.attributes.contains_key(OVERSIZED)) {
            return unread(None, RecordOutcome::Oversized);
        }
        if normalizer.reads_whole_stream() {
            let rows = match map_storable(normalizer, record) {
                MapOutcome::Mapped(rows) => Some(rows),
                _ => None,
            };
            return Self {
                rows,
                counted: None,
            };
        }
        let Some(kind) = inventory.kind_of(record) else {
            return unread(None, RecordOutcome::Malformed);
        };
        let (accounted_by, fields) = match inventory.declaration(&kind) {
            None | Some(KindDeclaration::Unmapped { .. }) => {
                return unread(Some(kind), RecordOutcome::Unmapped);
            }
            Some(KindDeclaration::Skip(rule)) => {
                return unread(Some(kind), RecordOutcome::Skipped(*rule));
            }
            Some(declaration) if !declaration.is_read_by(id) => return Self::default(),
            Some(KindDeclaration::Read {
                accounted_by,
                fields,
                ..
            }) => (accounted_by, fields),
        };

        // A reader maps the record; only the accounting normalizer's outcome counts.
        let (rows, outcome) = match map_storable(normalizer, record) {
            MapOutcome::Mapped(rows) => {
                let outcome = rows
                    .copy_rule
                    .map_or(RecordOutcome::Mapped, RecordOutcome::KnownCopy);
                (Some(rows), outcome)
            }
            MapOutcome::Skipped(rule) => (None, RecordOutcome::Skipped(rule)),
            MapOutcome::Unmapped => (None, RecordOutcome::Unmapped),
            MapOutcome::Malformed => (None, RecordOutcome::Malformed),
        };
        if accounted_by != id {
            return Self {
                rows,
                ..Self::default()
            };
        }
        Self {
            rows,
            counted: Some(Counted {
                flagged_by: inventory.flagged_by(&kind, record),
                kind: Some(kind),
                outcome,
                extra_fields: if outcome.has_extra_fields() {
                    extra_fields(record, fields)
                } else {
                    Vec::new()
                },
            }),
        }
    }
}

/// What `normalizer` makes of `record`. A time no core row can store comes from bad input, and its
/// insert would fail every retry of the range, so a record that gives one is malformed.
fn map_storable(normalizer: &dyn Normalizer, record: &RawRecord) -> MapOutcome {
    match normalizer.map(RowContext::new(record, normalizer.version())) {
        MapOutcome::Mapped(rows) if !rows.as_slice().iter().all(CoreRow::has_storable_times) => {
            MapOutcome::Malformed
        }
        outcome => outcome,
    }
}

/// The rows `normalizers` map `record` to, each those of the streams it reads. For a caller that
/// asks what a record is about; a scan also counts it.
pub fn record_rows<'n>(
    normalizers: impl IntoIterator<Item = &'n dyn Normalizer>,
    record: &RawRecord,
) -> Vec<CoreRow> {
    normalizers
        .into_iter()
        .filter_map(|normalizer| Normalized::new(normalizer, record).rows)
        .flat_map(MappedRows::into_rows)
        .collect()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::Arc;

    use chrono::{DateTime, TimeZone, Utc};
    use scry_schema::{
        EventId, MetricPoint, PointValue, SessionEndRow, SessionId, StepStatus, TenantId,
    };
    use uuid::Uuid;

    use super::*;
    use crate::{RawInput, RawLog, RawMetric, RuleName};

    read_kinds! {
        /// The kinds of a test stream.
        enum TestKind {
            Line => "line",
            Notice => "system/notice",
        }
    }

    #[test]
    fn read_kinds_lists_each_kind_once_and_parses_only_its_names() {
        let names = TestKind::ALL.map(TestKind::as_str);
        assert_eq!(names, ["line", "system/notice"]);
        for name in names {
            assert_eq!(TestKind::parse(name).map(TestKind::as_str), Some(name));
        }
        assert!(TestKind::parse("system").is_none());
    }

    const BOOKKEEPING: SkipRule = SkipRule {
        name: RuleName::new("bookkeeping"),
        source: "the test's harness",
        record: SkippedRecord::SkippedKind,
    };
    const EMPTY: SkipRule = SkipRule {
        name: RuleName::new("empty"),
        source: "the test's harness",
        record: SkippedRecord::Copy,
    };
    const COPY: SkipRule = SkipRule {
        name: RuleName::new("copy"),
        source: "the test's harness",
        record: SkippedRecord::Copy,
    };
    const NOTHING: SkipRule = SkipRule {
        name: RuleName::new("nothing"),
        source: "the test's harness",
        record: SkippedRecord::NothingToWrite,
    };

    /// A normalizer of one stream whose records' kind is their body up to a `:`. It maps a
    /// body ending in `:row`, one ending in `:far` to a row that ends later than ClickHouse
    /// can store and one ending in `:copy` as a known copy, skips `:empty` by a copy rule and
    /// `:nothing` by a rule of a record with nothing to write, finds `:broken` malformed and
    /// leaves the rest unmapped.
    struct Lines {
        id: NormalizerId,
        inputs: [RawInput; 1],
    }

    fn id(name: &str) -> NormalizerId {
        name.parse().expect("a valid id")
    }

    fn kind(name: &str) -> RecordKind {
        name.parse().expect("a valid kind")
    }

    /// A flag every record with a `redacted` attribute shows.
    const REDACTED: FlagCheck = FlagCheck {
        flag: SetupFlag::RedactedPrompts,
        is_flagged: |record| matches!(&record.signal, RawSignal::Log(log) if log.attributes.contains_key("redacted")),
    };

    /// The stream's inventory: `call` read by `test.calls` and `test.tools`, the first
    /// counting, with the fields `model`, a column, and `effort`, a gap; `title` read by
    /// `test.tools`; `state` skipped, and `idle` skipped under a rule of a record with nothing to
    /// write; `gap` declared unmapped. The owner is `test.calls`.
    /// `call`, `state` and `gap` carry the `redacted` flag.
    fn inventory() -> Arc<StreamInventory> {
        Arc::new(
            StreamInventory::new(
                RawTable::Logs,
                "test.lines".parse().expect("a valid stream"),
                |record| {
                    let RawSignal::Log(log) = &record.signal else {
                        return None;
                    };
                    log.body.split_once(':')?.0.parse().ok()
                },
                id("test.calls"),
                [
                    (
                        kind("call"),
                        KindDeclaration::read(
                            id("test.calls"),
                            [id("test.tools")],
                            Box::new([
                                Field::column("model", "core_llm_call.model"),
                                Field::gap("effort", "core_llm_call.reasoning_effort"),
                            ]),
                        ),
                    ),
                    (
                        kind("title"),
                        KindDeclaration::read(id("test.tools"), [], Box::new([])),
                    ),
                    (kind("state"), KindDeclaration::Skip(BOOKKEEPING)),
                    (kind("idle"), KindDeclaration::Skip(NOTHING)),
                    (
                        kind("gap"),
                        KindDeclaration::Unmapped {
                            source: "the test's harness",
                        },
                    ),
                ],
            )
            .with_flags(["call", "state", "gap"].map(|name| (kind(name), REDACTED))),
        )
    }

    fn lines(name: &str, inventory: &Arc<StreamInventory>) -> Lines {
        Lines {
            id: id(name),
            inputs: [RawInput {
                inventory: Arc::clone(inventory),
            }],
        }
    }

    impl Normalizer for Lines {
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
            match log.body.rsplit_once(':').map(|(_, outcome)| outcome) {
                Some(outcome @ ("row" | "far" | "copy")) => {
                    let at = log.timestamp;
                    let header = record.header(EventId::from_bytes([1; 16]), at, BTreeMap::new());
                    let row = CoreRow::SessionEnd(Box::new(SessionEndRow {
                        header,
                        session_id: SessionId::from_bytes([1; 16]),
                        end_time: if outcome == "far" {
                            DateTime::<Utc>::MAX_UTC
                        } else {
                            at
                        },
                        status: StepStatus::Ok,
                        reason: None,
                    }));
                    let rows = MappedRows::from(row);
                    MapOutcome::Mapped(if outcome == "copy" {
                        rows.copy_of(COPY)
                    } else {
                        rows
                    })
                }
                Some("empty") => MapOutcome::Skipped(EMPTY),
                Some("nothing") => MapOutcome::Skipped(NOTHING),
                Some("broken") => MapOutcome::Malformed,
                _ => MapOutcome::Unmapped,
            }
        }
    }

    fn record(body: &str, attributes: &[(&str, &str)]) -> RawRecord {
        RawRecord {
            block: 1,
            offset: 0,
            tenant_id: TenantId::from_uuid(Uuid::from_u128(1)),
            stream: "test.lines".parse().expect("a valid stream"),
            resource: BTreeMap::new(),
            host: None,
            harness_version: None,
            signal: RawSignal::Log(RawLog {
                timestamp: Utc
                    .with_ymd_and_hms(2026, 1, 1, 0, 0, 0)
                    .single()
                    .expect("a valid time"),
                event_name: String::new(),
                body: body.to_owned(),
                attributes: attributes
                    .iter()
                    .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
                    .collect(),
                trace_id: None,
                span_id: None,
            }),
        }
    }

    #[test]
    fn only_a_metric_point_with_a_valid_name_has_a_metric_kind() {
        let point = |name: &str| RawRecord {
            signal: RawSignal::Metric(RawMetric {
                name: name.to_owned(),
                unit: String::new(),
                time: DateTime::UNIX_EPOCH,
                point: MetricPoint::Gauge,
                value: PointValue(1.0),
                attributes: BTreeMap::new(),
            }),
            ..record("", &[])
        };
        assert_eq!(metric_kind(&point("tokens")), Some(kind("tokens")));
        assert_eq!(metric_kind(&point("")), None);
        assert_eq!(metric_kind(&record("tokens", &[])), None);
    }

    /// What each of `test.calls` and `test.tools` makes of `record`: whether it mapped rows, and
    /// its count, without the extra fields, which their own test checks.
    fn taken(record: &RawRecord) -> [(bool, Option<Counted>); 2] {
        let inventory = inventory();
        ["test.calls", "test.tools"].map(|name| {
            let Normalized { rows, counted } = Normalized::new(&lines(name, &inventory), record);
            let counted = counted.map(|counted| Counted {
                extra_fields: Vec::new(),
                ..counted
            });
            (rows.is_some(), counted)
        })
    }

    fn counted(kind_name: Option<&str>, outcome: RecordOutcome) -> Counted {
        Counted {
            kind: kind_name.map(kind),
            outcome,
            flagged_by: None,
            extra_fields: Vec::new(),
        }
    }

    #[test]
    fn a_flagged_record_keeps_its_outcome_and_its_counter_counts_the_flag() {
        let flagged = |kind_name, outcome| Counted {
            flagged_by: Some(REDACTED.flag),
            ..counted(Some(kind_name), outcome)
        };
        let redacted = [("redacted", "")];
        let cases = [
            (
                "call:row",
                (true, Some(flagged("call", RecordOutcome::Mapped))),
            ),
            (
                "call:empty",
                (false, Some(flagged("call", RecordOutcome::Skipped(EMPTY)))),
            ),
            (
                "call:other",
                (false, Some(flagged("call", RecordOutcome::Unmapped))),
            ),
            (
                "state:row",
                (
                    false,
                    Some(flagged("state", RecordOutcome::Skipped(BOOKKEEPING))),
                ),
            ),
            (
                "gap:row",
                (false, Some(flagged("gap", RecordOutcome::Unmapped))),
            ),
        ];
        for (body, calls) in cases {
            let [counts, other] = taken(&record(body, &redacted));
            assert_eq!(counts, calls, "{body}");
            assert!(other.1.is_none(), "{body}: one count");
        }
        // A kind without a flag, and a record that doesn't show it, count none.
        assert_eq!(
            taken(&record("title:row", &redacted))[1],
            (true, Some(counted(Some("title"), RecordOutcome::Mapped)))
        );
        assert_eq!(
            taken(&record("call:row", &[]))[0],
            (true, Some(counted(Some("call"), RecordOutcome::Mapped)))
        );
    }

    #[test]
    fn each_setup_flag_counts_under_the_name_its_metric_reads() {
        assert_eq!(
            [SetupFlag::RedactedToolDetails, SetupFlag::RedactedPrompts].map(SetupFlag::as_str),
            ["redacted_tool_details", "redacted_prompts"]
        );
    }

    #[test]
    fn a_kind_two_normalizers_read_is_mapped_by_both_and_counted_by_one() {
        assert_eq!(
            taken(&record("call:row", &[])),
            [
                (true, Some(counted(Some("call"), RecordOutcome::Mapped))),
                (true, None)
            ]
        );
        assert_eq!(
            taken(&record("call:empty", &[])),
            [
                (
                    false,
                    Some(counted(Some("call"), RecordOutcome::Skipped(EMPTY)))
                ),
                (false, None)
            ]
        );
        assert_eq!(
            taken(&record("call:broken", &[])),
            [
                (false, Some(counted(Some("call"), RecordOutcome::Malformed))),
                (false, None)
            ]
        );
        assert_eq!(
            taken(&record("call:other", &[])),
            [
                (false, Some(counted(Some("call"), RecordOutcome::Unmapped))),
                (false, None)
            ]
        );
    }

    #[test]
    fn a_record_whose_rows_hold_a_time_clickhouse_cant_store_is_malformed() {
        assert_eq!(
            taken(&record("call:far", &[])),
            [
                (false, Some(counted(Some("call"), RecordOutcome::Malformed))),
                (false, None)
            ]
        );
    }

    #[test]
    fn a_kind_only_one_normalizer_reads_never_reaches_the_other() {
        assert_eq!(
            taken(&record("title:row", &[])),
            [
                (false, None),
                (true, Some(counted(Some("title"), RecordOutcome::Mapped)))
            ]
        );
    }

    #[test]
    fn records_nobody_reads_are_the_owners_to_count() {
        let owners = |body: &str, attributes: &[(&str, &str)]| {
            let [calls, tools] = taken(&record(body, attributes));
            assert_eq!(tools, (false, None), "{body}");
            calls
        };
        assert_eq!(
            owners("state:row", &[]),
            (
                false,
                Some(counted(Some("state"), RecordOutcome::Skipped(BOOKKEEPING)))
            )
        );
        assert_eq!(
            owners("gap:row", &[]),
            (false, Some(counted(Some("gap"), RecordOutcome::Unmapped)))
        );
        assert_eq!(
            owners("brand-new:row", &[]),
            (
                false,
                Some(counted(Some("brand-new"), RecordOutcome::Unmapped))
            )
        );
        assert_eq!(
            owners("no kind", &[]),
            (false, Some(counted(None, RecordOutcome::Malformed)))
        );
        assert_eq!(
            owners("", &[(OVERSIZED, "9000000")]),
            (false, Some(counted(None, RecordOutcome::Oversized)))
        );
    }

    #[test]
    fn the_accounting_normalizer_keeps_the_fields_no_column_reads() {
        let inventory = inventory();
        let attributes = [("model", "m"), ("effort", "high"), ("brand_new", "1")];
        let extra_fields = |name: &str, body: &str, attributes: &[(&str, &str)]| {
            Normalized::new(&lines(name, &inventory), &record(body, attributes))
                .counted
                .map_or_default(|counted| counted.extra_fields)
        };
        let extra_paths = |body: &str, attributes: &[(&str, &str)]| {
            ["test.calls", "test.tools"].map(|name| {
                extra_fields(name, body, attributes)
                    .into_iter()
                    .map(|field| field.path)
                    .collect::<Vec<String>>()
            })
        };
        let none = Vec::<String>::new();
        let read = vec!["brand_new".to_owned(), "effort".to_owned()];
        let every = vec![
            "brand_new".to_owned(),
            "effort".to_owned(),
            "model".to_owned(),
        ];
        // Only the accounting normalizer keeps them, and not of a copy or a malformed record.
        for body in ["call:row", "call:other"] {
            assert_eq!(
                extra_paths(body, &attributes),
                [read.clone(), none.clone()],
                "{body}"
            );
        }
        for body in ["call:copy", "call:empty", "call:broken"] {
            assert_eq!(
                extra_paths(body, &attributes),
                [none.clone(), none.clone()],
                "{body}"
            );
        }
        assert_eq!(
            extra_paths("title:row", &attributes),
            [none.clone(), every.clone()],
            "`title` declares no fields"
        );
        // The owner keeps an unmapped or undeclared kind's every field, and none of the rest.
        assert_eq!(
            extra_paths("gap:row", &attributes),
            [every.clone(), none.clone()]
        );
        assert_eq!(
            extra_paths("brand-new:row", &attributes),
            [every, none.clone()]
        );
        // A kind skipped whole keeps none, whatever its rule says.
        for body in ["state:row", "idle:row"] {
            assert_eq!(
                extra_paths(body, &attributes),
                [none.clone(), none.clone()],
                "{body}"
            );
        }
        assert_eq!(
            extra_paths("no kind", &attributes),
            [none.clone(), none.clone()]
        );
        assert_eq!(
            extra_paths("", &[(OVERSIZED, "9000000"), ("brand_new", "1")]),
            [none.clone(), none]
        );
        assert_eq!(
            extra_fields("test.calls", "call:row", &attributes)[1],
            ExtraField {
                path: "effort".to_owned(),
                value: r#""high""#.to_owned(),
            }
        );
    }

    #[test]
    fn a_record_skipped_with_nothing_to_write_keeps_its_extra_fields_and_a_copy_keeps_none() {
        let inventory = inventory();
        let attributes = [("model", "m"), ("effort", "high"), ("brand_new", "1")];
        let extra_paths = |body: &str| {
            Normalized::new(&lines("test.calls", &inventory), &record(body, &attributes))
                .counted
                .map(|counted| {
                    assert!(
                        matches!(counted.outcome, RecordOutcome::Skipped(_)),
                        "{body}"
                    );
                    counted.extra_fields.into_iter().map(|field| field.path)
                })
                .expect("test.calls counts `call`")
                .collect::<Vec<String>>()
        };
        assert_eq!(extra_paths("call:nothing"), ["brand_new", "effort"]);
        assert_eq!(extra_paths("call:empty"), Vec::<String>::new());
    }

    #[test]
    fn readers_of_one_stream_share_one_inventory_naming_them() {
        let shared = inventory();
        let readers = |inventories: [&Arc<StreamInventory>; 2]| -> Vec<Box<dyn Normalizer>> {
            vec![
                Box::new(lines("test.calls", inventories[0])),
                Box::new(lines("test.tools", inventories[1])),
            ]
        };
        crate::test_util::check_inventories(&readers([&shared, &shared]));
        assert_eq!(
            crate::test_util::outcome(&readers([&shared, &shared]), &record("call:row", &[])),
            RecordOutcome::Mapped
        );

        // A second copy of the stream's inventory could count a record twice.
        let copy = inventory();
        let diverged = std::panic::catch_unwind(|| {
            crate::test_util::check_inventories(&readers([&shared, &copy]));
        });
        assert!(diverged.is_err(), "two inventories of one stream");
        let unnamed = std::panic::catch_unwind(|| {
            crate::test_util::check_inventories(&[
                Box::new(lines("test.other", &shared)) as Box<dyn Normalizer>
            ]);
        });
        assert!(unnamed.is_err(), "a reader the inventory doesn't name");
    }

    #[test]
    fn a_normalizer_maps_only_and_every_kind_routed_to_it() {
        let check = |body: &'static str| {
            std::panic::catch_unwind(|| {
                let calls = [Box::new(lines("test.calls", &inventory())) as Box<dyn Normalizer>];
                crate::test_util::check_read_kinds(&calls, &[record(body, &[])]);
            })
        };
        assert!(check("call:row").is_ok());
        assert!(check("call:empty").is_ok());
        assert!(check("title:row").is_err(), "maps a kind it doesn't read");
        assert!(check("call:other").is_err(), "no case for a kind it reads");
    }

    #[test]
    fn a_record_of_another_stream_is_neither_mapped_nor_counted() {
        let other = RawRecord {
            stream: "test.other".parse().expect("a valid stream"),
            ..record("call:row", &[])
        };
        assert_eq!(taken(&other), [(false, None), (false, None)]);
    }

    #[test]
    fn a_writer_counts_as_mapped_only_when_it_first_wrote_one_of_its_rows() {
        for (copy_rule, is_first_writer, outcome) in [
            (None, true, WriterOutcome::Mapped),
            (Some(EMPTY), true, WriterOutcome::Mapped),
            (None, false, WriterOutcome::Duplicate),
            (Some(EMPTY), false, WriterOutcome::Skipped(EMPTY)),
        ] {
            assert_eq!(
                WriterOutcome::new(copy_rule, is_first_writer),
                outcome,
                "{copy_rule:?}, {is_first_writer}"
            );
        }
    }
}

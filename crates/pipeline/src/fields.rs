//! The fields a kind's inventory declares ([`Field`]), and a record's fields as its harness
//! wrote them, walked to those paths: what the fixture tests check each record against, and what
//! the normalize loop keeps of the fields no column reads.

use std::collections::BTreeMap;

use scry_schema::{ContentExtraFieldRow, CoreRow, EventId, RecordDigest, RecordKind, SessionId};
use serde_json::Value;

use crate::{RawRecord, RawSignal, RowContext, envelope, is_tracing_default_name};

/// One field a read kind's records can carry, and what becomes of it.
///
/// A JSON body's field is its dotted path from the body's root, an array's object elements
/// adding `[]` (`message.usage.iterations[].model`) and a declared keyed object's entries `.*`
/// (`utilization.*.resets_at`); a record's attribute is its key as sent (`skill.name`), a
/// resource attribute's takes the prefix `resource.`, and a span event's attribute the prefix
/// `events[<event name>].`. A path covers every field under it, so `message.content` covers each
/// of its blocks, but an array whose kind declares its elements' fields
/// (`message.usage.iterations[].model`) covers only itself, and a keyed object only itself. A
/// field's declaration is the deepest that covers it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Field {
    /// Where the field is.
    pub path: &'static str,
    /// What becomes of it.
    pub fate: FieldFate,
}

/// What becomes of a field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldFate {
    /// A core column holds it, named `table.column`.
    Column(&'static str),
    /// Nothing keeps it, for the reason given: it is meaningless (a random id with no join, UI
    /// state, ciphertext), or another column already holds its value.
    Dropped(&'static str),
    /// A column should hold it but none does yet: a known miss, with the column proposed.
    Gap(&'static str),
    /// A keyed object: one whose keys are values, such as names a server adds. Its entries'
    /// fields are declared under `<path>.*`, except an entry declared by its own name.
    Keyed,
}

impl Field {
    /// The field at `path`, which the core column `target` (`table.column`) holds.
    pub const fn column(path: &'static str, target: &'static str) -> Self {
        Self {
            path,
            fate: FieldFate::Column(target),
        }
    }

    /// The field at `path`, which nothing keeps, for `reason`.
    pub const fn dropped(path: &'static str, reason: &'static str) -> Self {
        Self {
            path,
            fate: FieldFate::Dropped(reason),
        }
    }

    /// The field at `path`, which the column `proposed` should hold once built.
    pub const fn gap(path: &'static str, proposed: &'static str) -> Self {
        Self {
            path,
            fate: FieldFate::Gap(proposed),
        }
    }

    /// The keyed object at `path`, whose keys are values: its entries' fields are declared
    /// under `<path>.*`.
    pub const fn keyed(path: &'static str) -> Self {
        Self {
            path,
            fate: FieldFate::Keyed,
        }
    }
}

/// The name every span event `tracing` named by its source line is walked under: that name
/// changes with every release that moves the line.
const TRACING_DEFAULT_NAME: &str = "event <file>:<line>";

/// What a walk of a record's fields ([`record_fields`]) is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Walk {
    /// The declaration check: every field, under the keys the record holds it by, except a
    /// declared keyed object's.
    #[cfg(any(test, feature = "test-util"))]
    Declaration,
    /// The extra fields, whose path is a meta column: a key or span event name that isn't a
    /// plain field name ([`is_field_name`]) walks as `*`, since it can be content, such as a
    /// question a person answered, and an empty array or object, which holds no data, is no
    /// field.
    Extra,
}

impl Walk {
    /// `key`, whose path is found `occurrence` times in the record, as this walk writes it into
    /// the path: as it is, or as `*`, which stands for every key it replaced and so is repeated.
    fn key(self, key: String, occurrence: Occurrence) -> PathKey {
        if self == Self::Extra && !is_field_name(&key) {
            return PathKey {
                key: "*".to_owned(),
                occurrence: Occurrence::Repeated,
            };
        }
        PathKey { key, occurrence }
    }
}

/// How often a record can hold a path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Occurrence {
    /// Once: the path holds its value.
    Once,
    /// More than once, under an array's elements, a keyed object's entries, a span's events or
    /// a key written as `*`: the path holds a JSON array of its values, in record order.
    Repeated,
}

/// A key as a walk writes it into a path ([`Walk::key`]), and how often the record can hold
/// that path.
struct PathKey {
    key: String,
    occurrence: Occurrence,
}

/// Whether `key` is a plain field name, `[A-Za-z0-9_.:-]{1,64}`, as harnesses and OTel name
/// their fields, rather than text such as an email address.
fn is_field_name(key: &str) -> bool {
    (1..=64).contains(&key.len())
        && key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_.:-".contains(&byte))
}

/// A field of a counted record that no column reads: its kind declares none that covers it,
/// declares it a [`FieldFate::Gap`], or isn't read by any normalizer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtraField {
    /// Where the field is ([`Field`]), array indices collapsed, and a declared keyed object's
    /// keys, keys that aren't field names and span event names that aren't as `*`.
    pub path: String,
    /// Its value as JSON text: a JSON array of every value found at the path when the path is
    /// under an array's elements, a declared keyed object's entries or a span's events, or is a
    /// key written as `*`.
    pub value: String,
}

impl ExtraField {
    /// The `core_content_extra_fields` rows of `fields`, the extra fields of `record`, a
    /// `record_kind` record in `session_id` (`None` when it names none). Each row's `event_id`
    /// comes from the record's session, its content and the field's path, so a re-sent record
    /// writes nothing new.
    pub fn rows(
        fields: Vec<Self>,
        record: RowContext<'_>,
        record_kind: &RecordKind,
        session_id: Option<SessionId>,
    ) -> impl Iterator<Item = CoreRow> {
        // The content is digested once for every field of the record.
        let raw = record.raw();
        let (ts, digest) = (raw.time(), content_digest(raw));
        fields.into_iter().map(move |field| {
            let event_id = EventId::for_extra_field(&raw.stream, session_id, &field.path, &digest);
            let header = record.header(event_id, ts, BTreeMap::new());
            CoreRow::ContentExtraFields(Box::new(ContentExtraFieldRow::new(
                header,
                session_id,
                record_kind.clone(),
                field.path,
                field.value,
            )))
        })
    }
}

/// The digest of what `record` holds, which a re-sent record gives again.
pub(crate) fn content_digest(record: &RawRecord) -> RecordDigest {
    match &record.signal {
        RawSignal::Log(log) => {
            // An OTel event's body is only its name, so its attributes tell two apart.
            let content = std::iter::once(log.body.as_str())
                .chain(harness_attributes(&log.attributes).flat_map(pair));
            RecordDigest::new(content)
        }
        RawSignal::Span(span) => RecordDigest::new([span.trace_id.as_str(), span.span_id.as_str()]),
        RawSignal::Metric(metric) => {
            // A point has no body: its metric, time and attributes tell it apart.
            let time = metric.time.to_rfc3339();
            let content = [metric.name.as_str(), time.as_str()]
                .into_iter()
                .chain(harness_attributes(&metric.attributes).flat_map(pair));
            RecordDigest::new(content)
        }
    }
}

/// The entries of `attributes` the harness sent, without the agent's own keys
/// ([`envelope::is_agent_key`]).
fn harness_attributes(
    attributes: &BTreeMap<String, String>,
) -> impl Iterator<Item = (&String, &String)> {
    attributes
        .iter()
        .filter(|(key, _)| !envelope::is_agent_key(key))
}

/// An attribute's key and value, as two parts of a digest.
fn pair<'a>((key, value): (&'a String, &'a String)) -> [&'a str; 2] {
    [key.as_str(), value.as_str()]
}

/// The fields of `record` that `declared`, its kind's fields, don't read: those none of them
/// covers, and those declared a [`FieldFate::Gap`], in path order. Every field is extra when
/// `declared` is empty, as for a kind no normalizer reads.
pub(crate) fn extra_fields(record: &RawRecord, declared: &[Field]) -> Vec<ExtraField> {
    record_fields(record, declared, Walk::Extra)
        .into_iter()
        .filter(|(path, _)| {
            declaration(declared, path).is_none_or(|field| matches!(field.fate, FieldFate::Gap(_)))
        })
        .map(|(path, value)| ExtraField {
            path,
            value: value.to_string(),
        })
        .collect()
}

/// The fields of `record` that none of `declared`, its kind's fields, covers, each as the path of
/// the highest field that has no declared field in it.
pub(crate) fn highest_undeclared_fields(
    record: &RawRecord,
    declared: &[Field],
) -> impl Iterator<Item = String> {
    record_fields(record, declared, Walk::Extra)
        .into_keys()
        .filter(|path| declaration(declared, path).is_none())
        .map(|path| {
            let holds_declared = |end: &usize| {
                declared
                    .iter()
                    .any(|field| covers(&path[..*end], field.path))
            };
            let end = path
                .match_indices('.')
                .map(|(end, _)| end)
                .find(|end| !holds_declared(end))
                .unwrap_or(path.len());
            path[..end].trim_end_matches("[]").to_owned()
        })
}

/// The fields of one record, by path, each with its value: a JSON object body's leaves, which
/// the harness wrote, a span's events' attributes under `events[<event name>].`, its attributes
/// and its resource's, without the agent's own keys ([`envelope::is_agent_key`]). The entries of
/// an object `declared` names a keyed object are walked under `<path>.*`, and keys and span event
/// names as `purpose` writes them.
///
/// An event without attributes is the field `events[<event name>]`, holding a null for each
/// such event, which records how often it happened, and every event `tracing` named by its
/// source line is one event named `event <file>:<line>`. A path that can be found more than
/// once, under an array's elements, a keyed object's entries or a span's events, holds a JSON
/// array of its values in record order.
pub(crate) fn record_fields(
    record: &RawRecord,
    declared: &[Field],
    purpose: Walk,
) -> BTreeMap<String, Value> {
    let text = |value: &String| Value::String(value.clone());
    let mut fields = BTreeMap::new();
    let attributes = match &record.signal {
        RawSignal::Log(log) => {
            if let Ok(body @ Value::Object(_)) = serde_json::from_str::<Value>(&log.body) {
                walk(&mut fields, declared, purpose, body, "", Occurrence::Once);
            }
            &log.attributes
        }
        RawSignal::Span(span) => {
            for event in &span.events {
                // `tracing` names an event by its message, which can hold content.
                let name = if is_tracing_default_name(&event.name) {
                    TRACING_DEFAULT_NAME.to_owned()
                } else {
                    purpose.key(event.name.clone(), Occurrence::Repeated).key
                };
                let event_path = format!("events[{name}]");
                let mut attributes = harness_attributes(&event.attributes).peekable();
                if attributes.peek().is_none() {
                    add(&mut fields, event_path, Value::Null, Occurrence::Repeated);
                    continue;
                }
                for (key, value) in attributes {
                    let PathKey { key, occurrence } =
                        purpose.key(key.clone(), Occurrence::Repeated);
                    add(
                        &mut fields,
                        format!("{event_path}.{key}"),
                        text(value),
                        occurrence,
                    );
                }
            }
            &span.attributes
        }
        RawSignal::Metric(metric) => &metric.attributes,
    };
    for (key, value) in harness_attributes(attributes) {
        let PathKey { key, occurrence } = purpose.key(key.clone(), Occurrence::Once);
        add(&mut fields, key, text(value), occurrence);
    }
    for (key, value) in harness_attributes(&record.resource) {
        let PathKey { key, occurrence } = purpose.key(key.clone(), Occurrence::Once);
        add(
            &mut fields,
            format!("resource.{key}"),
            text(value),
            occurrence,
        );
    }
    fields
}

/// Adds the leaves of `value`, the field at `path`, to `fields`: an object's fields one level
/// down, under their keys as `purpose` writes them, a keyed object's (by `declared`) under
/// `path.*`, or under its own name when `declared` has it, and an array's object elements under
/// `path[]`. A null carries no value, so it is no field, and nor is an empty array or object when
/// `purpose` is [`Walk::Extra`]. The record holds `path` `occurrence` times.
fn walk(
    fields: &mut BTreeMap<String, Value>,
    declared: &[Field],
    purpose: Walk,
    value: Value,
    path: &str,
    occurrence: Occurrence,
) {
    // Nothing under a field a column reads or a reason drops is extra, so the walk skips it.
    if purpose == Walk::Extra && !path.is_empty() && is_read_or_dropped(declared, path) {
        return;
    }
    match value {
        Value::Object(entries) if !entries.is_empty() => {
            let is_keyed = declared
                .iter()
                .any(|field| field.fate == FieldFate::Keyed && field.path == path);
            if is_keyed {
                let entry_path = format!("{path}.*");
                for (key, entry) in entries {
                    let own_path = format!("{path}.{key}");
                    let is_named = declared.iter().any(|field| field.path == own_path);
                    let (below, occurrence) = if is_named {
                        (&own_path, occurrence)
                    } else {
                        (&entry_path, Occurrence::Repeated)
                    };
                    walk(fields, declared, purpose, entry, below, occurrence);
                }
                return;
            }
            for (key, entry) in entries {
                let PathKey { key, occurrence } = purpose.key(key, occurrence);
                let below = if path.is_empty() {
                    key
                } else {
                    format!("{path}.{key}")
                };
                walk(fields, declared, purpose, entry, &below, occurrence);
            }
        }
        Value::Array(items) if items.iter().any(Value::is_object) => {
            let below = format!("{path}[]");
            for item in items {
                walk(
                    fields,
                    declared,
                    purpose,
                    item,
                    &below,
                    Occurrence::Repeated,
                );
            }
        }
        Value::Null => {}
        _ if path.is_empty() => {}
        Value::Array(items) if items.is_empty() && purpose == Walk::Extra => {}
        // Only an empty object is left: the first arm takes every other.
        Value::Object(_) if purpose == Walk::Extra => {}
        leaf => add(fields, path.to_owned(), leaf, occurrence),
    }
}

/// Adds `value` at `path`, which the record holds `occurrence` times, to `fields`: as the path's
/// value, or to the array of the values found there.
fn add(fields: &mut BTreeMap<String, Value>, path: String, value: Value, occurrence: Occurrence) {
    match occurrence {
        Occurrence::Once => {
            fields.insert(path, value);
        }
        Occurrence::Repeated => {
            if let Value::Array(values) = fields
                .entry(path)
                .or_insert_with(|| Value::Array(Vec::new()))
            {
                values.push(value);
            }
        }
    }
}

/// The declaration among `fields` of the field at `path`: the deepest that is that field or one
/// above it; `None` when none is. An array whose elements' fields `fields` declare (`<array>[]…`)
/// covers only itself, so each of its elements' fields needs its own declaration, and a keyed
/// object covers only itself, its entries' fields being declared under `<object>.*`.
pub(crate) fn declaration<'f>(fields: &'f [Field], path: &str) -> Option<&'f Field> {
    fields
        .iter()
        .filter(|field| {
            if field.fate == FieldFate::Keyed {
                return field.path == path;
            }
            let is_element = |path: &str| {
                path.strip_prefix(field.path)
                    .is_some_and(|rest| rest.starts_with("[]"))
            };
            covers(field.path, path)
                && !(is_element(path) && fields.iter().any(|other| is_element(other.path)))
        })
        .max_by_key(|field| field.path.len())
}

/// Whether a column reads or a reason drops, by `declared`, the field at `path` and every field
/// under it: its declaration is a [`FieldFate::Column`] or [`FieldFate::Dropped`], and no field
/// under it is declared.
fn is_read_or_dropped(declared: &[Field], path: &str) -> bool {
    declaration(declared, path)
        .is_some_and(|field| matches!(field.fate, FieldFate::Column(_) | FieldFate::Dropped(_)))
        && !declared
            .iter()
            .any(|field| field.path != path && covers(path, field.path))
}

/// Whether the field at `declared` covers the one at `path`: it is that field, or one above it.
fn covers(declared: &str, path: &str) -> bool {
    path.strip_prefix(declared)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(['.', '[']))
}

#[cfg(test)]
pub(crate) mod tests {
    use chrono::DateTime;
    use scry_schema::{MetricPoint, PointValue, TenantId};
    use serde_json::json;
    use uuid::Uuid;

    use super::*;
    use crate::{RawLog, RawMetric, RawSpan, RawSpanEvent};

    /// A record of stream `test.lines` with `body`, log `attributes` and `resource`.
    pub(crate) fn record(
        body: &str,
        attributes: &[(&str, &str)],
        resource: &[(&str, &str)],
    ) -> RawRecord {
        let pairs = |pairs: &[(&str, &str)]| -> BTreeMap<String, String> {
            pairs
                .iter()
                .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
                .collect()
        };
        RawRecord {
            block: 1,
            offset: 0,
            tenant_id: TenantId::from_uuid(Uuid::from_u128(1)),
            stream: "test.lines".parse().expect("a valid stream"),
            resource: pairs(resource),
            host: None,
            harness_version: None,
            signal: RawSignal::Log(RawLog {
                timestamp: DateTime::UNIX_EPOCH,
                event_name: String::new(),
                body: body.to_owned(),
                attributes: pairs(attributes),
                trace_id: None,
                span_id: None,
            }),
        }
    }

    /// The extra field at `path` holding the JSON text `value`.
    fn extra(path: &str, value: &str) -> ExtraField {
        ExtraField {
            path: path.to_owned(),
            value: value.to_owned(),
        }
    }

    fn paths(record: &RawRecord) -> Vec<String> {
        record_fields(record, &[], Walk::Declaration)
            .into_keys()
            .collect()
    }

    #[test]
    fn a_bodys_fields_are_its_leaves_with_array_objects_under_brackets_and_no_nulls() {
        let body = r#"{"a":{"b":1,"c":[{"d":true},{"e":null}],"f":[1,2],"g":{},"h":[],"i":null}}"#;
        assert_eq!(
            paths(&record(body, &[("scry.offset", "0")], &[])),
            ["a.b", "a.c[].d", "a.f", "a.g", "a.h"]
        );
    }

    #[test]
    fn a_field_under_an_array_holds_every_value_found_there_and_another_its_own() {
        let body = r#"{"a":{"b":1,"c":[{"d":true},{"d":false},{"e":2}],"f":[1,2]}}"#;
        assert_eq!(
            record_fields(&record(body, &[], &[]), &[], Walk::Declaration),
            BTreeMap::from([
                ("a.b".to_owned(), json!(1)),
                ("a.c[].d".to_owned(), json!([true, false])),
                ("a.c[].e".to_owned(), json!([2])),
                ("a.f".to_owned(), json!([1, 2])),
            ])
        );
    }

    #[test]
    fn an_empty_body_object_has_no_fields() {
        assert_eq!(paths(&record("{}", &[], &[])), Vec::<String>::new());
    }

    #[test]
    fn an_events_fields_are_its_keys_and_its_resources_without_the_agents() {
        let event = record(
            "claude_code.api_request",
            &[("skill.name", "review"), ("scry.offset", "0")],
            &[("service.name", "claude-code"), ("scry.tenant_id", "t")],
        );
        assert_eq!(
            record_fields(&event, &[], Walk::Declaration),
            BTreeMap::from([
                ("resource.service.name".to_owned(), json!("claude-code")),
                ("skill.name".to_owned(), json!("review")),
            ])
        );
    }

    /// A span carrying `events`, with the attribute `own`.
    pub(crate) fn span(events: Box<[RawSpanEvent]>) -> RawRecord {
        RawRecord {
            signal: RawSignal::Span(Box::new(RawSpan {
                start: DateTime::UNIX_EPOCH,
                duration_ns: 1,
                trace_id: "0af7651916cd43dd8448eb211c80319c"
                    .parse()
                    .expect("a valid trace id"),
                span_id: "b7ad6b7169203331".parse().expect("a valid span id"),
                parent_span_id: None,
                name: "test.span".to_owned(),
                status_code: "Ok".to_owned(),
                attributes: BTreeMap::from([("own".to_owned(), "1".to_owned())]),
                events,
            })),
            ..record("", &[], &[])
        }
    }

    /// An event named `name` with `attributes`, each valued `1`.
    pub(crate) fn span_event(name: &str, attributes: &[&str]) -> RawSpanEvent {
        RawSpanEvent {
            timestamp: DateTime::UNIX_EPOCH,
            name: name.to_owned(),
            attributes: attributes
                .iter()
                .map(|key| ((*key).to_owned(), "1".to_owned()))
                .collect(),
        }
    }

    #[test]
    fn a_spans_events_hold_the_values_of_every_event_of_their_name() {
        let span = span(Box::new([
            span_event("test.dispatched", &["cell.id"]),
            span_event("test.dispatched", &["cell.id"]),
            span_event("test.bare", &[]),
        ]));
        assert_eq!(
            record_fields(&span, &[], Walk::Declaration),
            BTreeMap::from([
                ("events[test.bare]".to_owned(), json!([null])),
                (
                    "events[test.dispatched].cell.id".to_owned(),
                    json!(["1", "1"])
                ),
                ("own".to_owned(), json!("1")),
            ])
        );
    }

    #[test]
    fn a_field_is_declared_by_the_deepest_field_that_covers_it() {
        let fields = [
            Field::gap("a", "test"),
            Field::dropped("a.b", "test"),
            Field::dropped("a.c", "test"),
            Field::dropped("a.c[].d", "test"),
        ];
        let declared = |path| declaration(&fields, path).map(|field| field.path);
        assert_eq!(declared("a.b.c"), Some("a.b"));
        assert_eq!(declared("a.bc"), Some("a"));
        assert_eq!(declared("a.c[].d"), Some("a.c[].d"));
        // `a.c` declares its elements' fields, so `a` covers its other ones.
        assert_eq!(declared("a.c[].e"), Some("a"));
        assert_eq!(declared("b"), None);
    }

    #[test]
    fn a_keyed_objects_keys_walk_as_a_star_holding_the_values_of_every_entry() {
        let body = r#"{"u":{"five_hour":{"used":1,"resets":"a"},"week":{"used":2}},"v":{"k":1}}"#;
        assert_eq!(
            record_fields(
                &record(body, &[], &[]),
                &[Field::keyed("u")],
                Walk::Declaration
            ),
            BTreeMap::from([
                ("u.*.resets".to_owned(), json!(["a"])),
                ("u.*.used".to_owned(), json!([1, 2])),
                ("v.k".to_owned(), json!(1)),
            ])
        );
    }

    #[test]
    fn a_keyed_objects_entry_declared_by_its_own_name_is_told_apart_from_the_others() {
        let line = record(r#"{"u":{"flag":false,"new_flag":true}}"#, &[], &[]);
        let declared = [Field::keyed("u"), Field::dropped("u.flag", "test")];
        assert_eq!(extra_fields(&line, &declared), [extra("u.*", "[true]")]);
    }

    #[test]
    fn a_keyed_object_covers_only_itself_so_its_entries_fields_need_their_own_declarations() {
        let fields = [
            Field::keyed("u"),
            Field::column("u.*.used", "core_quota_sample.used_basis_points"),
            Field::gap("u.*.limits", "test"),
        ];
        let declared = |path| declaration(&fields, path).map(|field| field.path);
        assert_eq!(declared("u"), Some("u"));
        assert_eq!(declared("u.*.used"), Some("u.*.used"));
        assert_eq!(declared("u.*.limits[].kind"), Some("u.*.limits"));
        assert_eq!(declared("u.*.brand_new"), None);
    }

    #[test]
    fn a_kinds_extra_fields_are_its_undeclared_and_gap_fields_as_json_text() {
        let line = record(r#"{"a":1,"b":"x","c":[{"d":true}],"e":2}"#, &[], &[]);
        let declared = [
            Field::column("a", "core_session.cwd"),
            Field::gap("b", "test"),
            Field::dropped("e", "test"),
        ];
        assert_eq!(
            extra_fields(&line, &declared),
            [extra("b", r#""x""#), extra("c[].d", "[true]")]
        );
        assert_eq!(
            extra_fields(&line, &[]),
            [
                extra("a", "1"),
                extra("b", r#""x""#),
                extra("c[].d", "[true]"),
                extra("e", "2"),
            ]
        );
    }

    #[test]
    fn an_empty_array_or_object_is_no_extra_field_though_the_declaration_check_reads_it() {
        let line = record(
            r#"{"a":[],"b":{},"c":[{"d":[]},{"d":[1]}],"e":1}"#,
            &[],
            &[],
        );
        assert_eq!(
            extra_fields(&line, &[]),
            [extra("c[].d", "[[1]]"), extra("e", "1")]
        );
        assert_eq!(paths(&line), ["a", "b", "c[].d", "e"]);
    }

    #[test]
    fn an_extra_fields_key_that_is_no_field_name_walks_as_a_star_and_a_dotted_one_as_written() {
        let long = "k".repeat(65);
        let body = format!(
            r#"{{"answers":{{"Which colour?":"blue","{long}":"yes"}},"$id":1,"reviewers":{{"alice@example.com":"approved"}}}}"#
        );
        let line = record(&body, &[("gen_ai.request.model", "m")], &[]);
        assert_eq!(
            extra_fields(&line, &[]),
            [
                extra("*", "[1]"),
                extra("answers.*", r#"["blue","yes"]"#),
                extra("gen_ai.request.model", r#""m""#),
                extra("reviewers.*", r#"["approved"]"#),
            ]
        );
        // The declaration check reads the keys as the record holds them.
        assert_eq!(
            paths(&line),
            [
                "$id".to_owned(),
                "answers.Which colour?".to_owned(),
                format!("answers.{long}"),
                "gen_ai.request.model".to_owned(),
                "reviewers.alice@example.com".to_owned(),
            ]
        );
    }

    // `tracing` names an event by its message, which can quote a path or an error.
    #[test]
    fn a_span_events_name_that_is_no_field_name_walks_as_a_star() {
        let message = "retry after timeout reading /work/a.rs";
        let span = span(Box::new([
            span_event(message, &["attempt"]),
            span_event("waiting for alice@example.com", &[]),
            span_event("event src/a.rs:12", &[]),
        ]));
        assert_eq!(
            extra_fields(&span, &[]),
            [
                extra("events[*]", "[null]"),
                extra("events[*].attempt", r#"["1"]"#),
                extra("events[event <file>:<line>]", "[null]"),
                extra("own", r#""1""#),
            ]
        );
        assert!(
            paths(&span).contains(&format!("events[{message}].attempt")),
            "the declaration check reads the name as sent"
        );
    }

    // Only `message.id` lies outside what a column reads and a reason drops.
    #[test]
    fn the_extra_walk_skips_a_field_a_column_reads_or_a_reason_drops_and_everything_under_it() {
        let line = record(
            r#"{"message":{"content":[{"text":"x"}],"id":"m","model":"o","usage":{"in":1,"cached":2}}}"#,
            &[],
            &[],
        );
        let declared = [
            Field::dropped("message.content", "test"),
            Field::column("message.model", "core_llm_call.model"),
            Field::column("message.usage", "core_llm_call.usage"),
            Field::gap("message.usage.cached", "test"),
        ];
        let walked: Vec<String> = record_fields(&line, &declared, Walk::Extra)
            .into_keys()
            .collect();
        assert_eq!(walked, ["message.id", "message.usage.cached"]);
        assert_eq!(
            extra_fields(&line, &declared),
            [
                extra("message.id", r#""m""#),
                extra("message.usage.cached", "2")
            ]
        );
    }

    /// The id of the row of `record`'s field `a`, in session `session_id`.
    fn row_id(record: &RawRecord, session_id: Option<SessionId>) -> EventId {
        let field = ExtraField {
            path: "a".to_owned(),
            value: "1".to_owned(),
        };
        let kind = "line".parse().expect("a valid kind");
        let rows: Vec<CoreRow> =
            ExtraField::rows(vec![field], RowContext::new(record, 1), &kind, session_id).collect();
        let [row] = <[CoreRow; 1]>::try_from(rows).expect("one row");
        row.header().event_id
    }

    #[test]
    fn a_re_sent_record_keys_its_extra_fields_as_the_first_did_and_another_record_apart() {
        let line = record(r#"{"a":1}"#, &[("scry.offset", "0")], &[]);
        let re_sent = RawRecord {
            block: 9,
            offset: 4,
            ..record(r#"{"a":1}"#, &[("scry.offset", "0")], &[])
        };
        assert_eq!(row_id(&re_sent, None), row_id(&line, None));
        assert_ne!(
            row_id(&record(r#"{"a":2}"#, &[], &[]), None),
            row_id(&line, None)
        );

        // One line in two sessions' files is two records.
        let session = |id: u128| Some(SessionId::from_bytes(id.to_be_bytes()));
        assert_eq!(row_id(&line, session(1)), row_id(&re_sent, session(1)));
        assert_ne!(row_id(&line, session(1)), row_id(&line, session(2)));
        assert_ne!(row_id(&line, session(1)), row_id(&line, None));

        // OTel events share a body, their name, and differ in their attributes.
        let event = |sequence| {
            record(
                "claude_code.api_request",
                &[("event.sequence", sequence)],
                &[],
            )
        };
        assert_eq!(row_id(&event("1"), None), row_id(&event("1"), None));
        assert_ne!(row_id(&event("1"), None), row_id(&event("2"), None));
    }

    #[test]
    fn a_spans_extra_fields_are_keyed_by_its_span_id() {
        let first = span(Box::new([]));
        let RawSignal::Span(other) = &first.signal else {
            panic!("a span");
        };
        let other = RawRecord {
            signal: RawSignal::Span(Box::new(RawSpan {
                span_id: "00f067aa0cd902b7".parse().expect("a valid span id"),
                ..(**other).clone()
            })),
            ..first.clone()
        };
        assert_eq!(row_id(&first, None), row_id(&span(Box::new([])), None));
        assert_ne!(row_id(&first, None), row_id(&other, None));
    }

    #[test]
    fn a_metric_points_extra_fields_are_keyed_by_its_metric_time_and_attributes() {
        let point = |name: &str, second: u32, attribute: &str| RawRecord {
            signal: RawSignal::Metric(RawMetric {
                name: name.to_owned(),
                unit: String::new(),
                time: DateTime::from_timestamp(i64::from(second), 0).expect("a valid time"),
                point: MetricPoint::Gauge,
                value: PointValue(1.0),
                attributes: BTreeMap::from([
                    ("model".to_owned(), attribute.to_owned()),
                    ("scry.offset".to_owned(), second.to_string()),
                ]),
            }),
            ..record("", &[], &[])
        };
        let first = row_id(&point("tokens", 1, "a"), None);
        assert_eq!(first, row_id(&point("tokens", 1, "a"), None));
        assert_ne!(first, row_id(&point("cost", 1, "a"), None));
        assert_ne!(first, row_id(&point("tokens", 2, "a"), None));
        assert_ne!(first, row_id(&point("tokens", 1, "b"), None));
    }
}

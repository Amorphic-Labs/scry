//! A test-only harness: the synthetic source the end-to-end test drives.
//!
//! It declares a transcript surface and an OTLP surface, maps both to core rows, links each
//! subagent session to its root, and generates deterministic input with known token totals
//! ([`Generated`]).
//!
//! A transcript line is a JSON object; the first line naming a `version` sets the file's
//! harness version. Lines and OTLP records carry their ids under the same names: as JSON
//! fields in a line or a log body, and as attributes on OTLP records. Each id is read on its
//! own, from the body when it names it, else from the attribute.

mod calls;
mod generate;
mod link;
mod normalize;

pub use generate::{CallEvent, Generated, TokenSeries, Transcript, logs_request, secret};

use std::path::PathBuf;
use std::sync::LazyLock;

use scry_pipeline::{
    Detection, FileContext, Harness, HarnessDef, HostContext, JsonlTail, Linker, NativeIds,
    Normalizer, OtlpSurface, RawRecord, RawSignal, RootSpec, Roots, Source, SurfaceSpec,
    TelemetryPlan, VersionRanges, async_trait,
};
use scry_schema::{HarnessVersion, NativeId, StreamName};
use serde::Deserialize;
use serde_json::{Map, Value};

/// The harness kind.
pub(crate) const KIND: &str = "synthetic";
/// The OTLP `service.name` the agent maps to the OTLP stream.
pub(crate) const SERVICE_NAME: &str = "synthetic";
/// The version every generated transcript states, the one this harness is tested on.
pub(crate) const GENERATED_VERSION: &str = "1.0.0";
/// The transcript stream.
pub(crate) const TRANSCRIPT: &str = "synthetic.transcript";
/// The OTLP stream.
const OTEL: &str = "synthetic.otel";

static DEF: LazyLock<HarnessDef> = LazyLock::new(|| {
    let stream = |name: &str| name.parse::<StreamName>().expect("a valid stream name");
    HarnessDef {
        kind: KIND.parse().expect("a valid harness kind"),
        surfaces: Box::new([
            SurfaceSpec::JsonlTail(JsonlTail {
                stream: stream(TRANSCRIPT),
                root: RootSpec {
                    env: "SCRY_SYNTHETIC_DIR".into(),
                    default: PathBuf::from(".synthetic"),
                },
                pattern: "sessions/*.jsonl".into(),
            }),
            SurfaceSpec::Otlp(OtlpSurface {
                stream: stream(OTEL),
                service_names: Box::new([SERVICE_NAME.into()]),
            }),
        ]),
        binaries: Box::new([]),
        versions: VersionRanges::single(Box::new([]))
            .tested([GENERATED_VERSION.parse().expect("a valid version")]),
    }
});

/// The synthetic harness.
#[derive(Debug, Default)]
pub struct Synthetic;

#[async_trait]
impl Harness for Synthetic {
    fn def(&self) -> &HarnessDef {
        &DEF
    }

    fn file_context(&self, _surface: &JsonlTail, line: &[u8], ctx: &mut FileContext) {
        if ctx.harness_version().is_some() {
            return;
        }
        let version = serde_json::from_slice::<Versioned>(line)
            .ok()
            .and_then(|line| line.version?.parse::<HarnessVersion>().ok());
        if let Some(version) = version {
            ctx.set_harness_version(version);
        }
    }

    fn ids(&self, raw: &RawRecord) -> NativeIds {
        let (body, attributes) = match &raw.signal {
            RawSignal::Log(log) => (
                serde_json::from_str::<Map<String, Value>>(&log.body).unwrap_or_default(),
                &log.attributes,
            ),
            RawSignal::Span(span) => (Map::new(), &span.attributes),
            RawSignal::Metric(metric) => (Map::new(), &metric.attributes),
        };
        // A missing, empty or non-string id in the body falls back to the attribute.
        let id = |key: &str| {
            body.get(key)
                .and_then(Value::as_str)
                .and_then(|id| id.parse::<NativeId>().ok())
                .or_else(|| attributes.get(key)?.parse().ok())
        };
        NativeIds {
            session: id("session_id"),
            parent_session: id("parent_session_id"),
            turn: id("turn_id"),
            message: id("message_id"),
            call: id("call_id"),
            tool_call: id("tool_call_id"),
        }
    }

    // Every synthetic surface is a declared one that the agent reads itself.
    fn sources(&self, _roots: &Roots) -> Vec<Box<dyn Source>> {
        Vec::new()
    }

    fn call_streams(&self) -> &'static [scry_pipeline::CallStream] {
        calls::STREAMS
    }

    fn normalizers(&self) -> Vec<Box<dyn Normalizer>> {
        let stream = |name: &str| name.parse::<StreamName>().expect("a valid stream name");
        let kind = &self.def().kind;
        vec![
            Box::new(normalize::TranscriptNormalizer::new(
                kind.clone(),
                stream(TRANSCRIPT),
            )),
            Box::new(normalize::OtelNormalizer::new(kind.clone(), stream(OTEL))),
        ]
    }

    fn linkers(&self) -> Vec<Box<dyn Linker>> {
        vec![Box::new(link::RootSession::new())]
    }

    // The synthetic harness has no binary or settings: it is never installed.
    async fn detect(&self, _host: &HostContext) -> Detection {
        Detection::default()
    }

    fn telemetry_plan(&self, _host: &HostContext, _detection: &Detection) -> TelemetryPlan {
        TelemetryPlan::default()
    }
}

/// The one field `file_context` reads.
#[derive(Deserialize)]
struct Versioned {
    version: Option<String>,
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use chrono::DateTime;
    use scry_pipeline::{RawLog, RawSpan};

    use super::*;

    fn transcript() -> JsonlTail {
        match &Synthetic.def().surfaces[0] {
            SurfaceSpec::JsonlTail(surface) => surface.clone(),
            SurfaceSpec::Otlp(_) | SurfaceSpec::Hook(_) => {
                panic!("the first surface is the transcript")
            }
        }
    }

    fn log(body: &str, attributes: &[(&str, &str)]) -> RawRecord {
        RawRecord {
            block: 1,
            offset: 0,
            tenant_id: "0b1d6f5e-3c2a-4f7b-9e8d-1a2b3c4d5e6f"
                .parse()
                .expect("valid"),
            stream: TRANSCRIPT.parse().expect("valid"),
            resource: BTreeMap::new(),
            host: None,
            harness_version: None,
            signal: RawSignal::Log(RawLog {
                timestamp: DateTime::UNIX_EPOCH,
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

    // A session's replay reads the records `Harness::ids` places in the session and writes only the
    // session's rows of them.
    #[test]
    fn every_row_names_the_session_its_record_names() {
        let generated = Generated::new();
        let lines = generated
            .transcripts
            .iter()
            .flat_map(|transcript| &transcript.lines)
            .map(|line| log(line, &[]));
        let calls = generated.call_events.iter().map(|event| {
            let attributes: Vec<(&str, &str)> = event
                .attributes
                .iter()
                .map(|(key, value)| (*key, value.as_str()))
                .collect();
            let mut record = log(&event.body, &attributes);
            record.stream = OTEL.parse().expect("valid");
            if let RawSignal::Log(log) = &mut record.signal {
                normalize::CALL_EVENT.clone_into(&mut log.event_name);
            }
            record
        });
        let records: Vec<_> = lines.chain(calls).collect();
        scry_pipeline::test_util::assert_one_session_and_row_per_key(&Synthetic, &records);
        let checked =
            scry_pipeline::test_util::assert_rows_name_their_records_session(&Synthetic, records);
        assert!(checked > 50, "the corpus maps to rows ({checked})");
    }

    #[test]
    fn the_first_version_in_a_file_sets_its_context() {
        let mut ctx = FileContext::default();
        Synthetic.file_context(&transcript(), b"not json", &mut ctx);
        assert_eq!(ctx.harness_version(), None);
        Synthetic.file_context(&transcript(), br#"{"version":"1.2.0"}"#, &mut ctx);
        Synthetic.file_context(&transcript(), br#"{"version":"9.9.9"}"#, &mut ctx);
        assert_eq!(
            ctx.harness_version().map(HarnessVersion::as_str),
            Some("1.2.0")
        );
    }

    #[test]
    fn ids_come_from_the_body_or_the_attributes() {
        let line = log(
            r#"{"session_id":"s-1","parent_session_id":"s-0","turn_id":"t-1","call_id":"","x":1}"#,
            &[],
        );
        let ids = Synthetic.ids(&line);
        let id = |s: &str| Some(s.parse::<NativeId>().expect("valid"));
        assert_eq!(ids.session, id("s-1"));
        assert_eq!(ids.parent_session, id("s-0"));
        assert_eq!(ids.turn, id("t-1"));
        assert_eq!(ids.call, None);
        let event = log(
            "plain text",
            &[("session_id", "s-2"), ("tool_call_id", "tc-1")],
        );
        let ids = Synthetic.ids(&event);
        assert_eq!(ids.session, id("s-2"));
        assert_eq!(ids.tool_call, id("tc-1"));
        assert_eq!(ids.turn, None);
    }

    #[test]
    fn each_id_comes_from_the_body_else_its_attribute() {
        let id = |s: &str| Some(s.parse::<NativeId>().expect("valid"));
        let attributes = [
            ("session_id", "s-a"),
            ("turn_id", "t-a"),
            ("call_id", "c-a"),
        ];
        // A JSON body without ids, one naming some, and one with a non-string id.
        let cases = [
            (r#"{"message":"hello"}"#, ["s-a", "t-a", "c-a"]),
            (
                r#"{"session_id":"s-b","turn_id":""}"#,
                ["s-b", "t-a", "c-a"],
            ),
            (
                r#"{"session_id":"s-b","turn_id":"t-b","call_id":7}"#,
                ["s-b", "t-b", "c-a"],
            ),
        ];
        for (body, [session, turn, call]) in cases {
            let ids = Synthetic.ids(&log(body, &attributes));
            assert_eq!(
                (ids.session, ids.turn, ids.call),
                (id(session), id(turn), id(call)),
                "{body}"
            );
        }
        let ids = Synthetic.ids(&log(r#"{"session_id":"s-b","call_id":7}"#, &[]));
        assert_eq!((ids.session, ids.call), (id("s-b"), None));
    }

    #[test]
    fn span_ids_come_from_its_attributes() {
        let mut raw = log("", &[]);
        raw.signal = RawSignal::Span(Box::new(RawSpan {
            start: DateTime::UNIX_EPOCH,
            duration_ns: 0,
            trace_id: "0".repeat(32).parse().expect("valid"),
            span_id: "0".repeat(16).parse().expect("valid"),
            parent_span_id: None,
            name: "call".to_owned(),
            status_code: String::new(),
            attributes: BTreeMap::from([
                ("session_id".to_owned(), "s-1".to_owned()),
                ("call_id".to_owned(), "c-1".to_owned()),
            ]),
            events: Box::new([]),
        }));
        let ids = Synthetic.ids(&raw);
        let id = |s: &str| Some(s.parse::<NativeId>().expect("valid"));
        assert_eq!(
            (ids.session, ids.call, ids.turn),
            (id("s-1"), id("c-1"), None)
        );
    }
}

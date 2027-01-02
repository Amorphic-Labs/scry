//! Capture: the harness's declaration, per-file context, native ids, the quota poll,
//! detection and the telemetry plan.

mod context;
mod ids;
mod install;
mod quota;

use std::path::PathBuf;
use std::sync::LazyLock;

use scry_pipeline::{
    HarnessDef, HookSurface, JsonlTail, OtlpSurface, RootSpec, Roots, Source, SurfaceSpec,
    VersionRanges,
};
use scry_schema::{HarnessKind, StreamName};

pub(crate) use context::{
    COMPACTION_RESPONSE_ID, COPIED_FROM, COPY_BASELINE, COPY_HAS_RECORDS, COPY_MODEL,
    COUNTED_RESPONSE, Change, EFFORT, FORK_THREAD, HAS_USAGE_RECORDS, IN_FORWARDED_REVIEW,
    INHERITED_BY, INHERITED_TOKENS, MODEL, MODEL_TURN, PRECEDING_TIME, PREVIOUS_TOTAL, Reading,
    THREAD_SERVICE_TIER, TURN_ID, UNNAMED_CALL, USAGE_RECORDS, difference, file_context,
    inconsistent_total, is_past_a_call, prefer_record, release_of, update_context,
};
pub(crate) use ids::{ItemKind, event_name, hook_ids, ids, otel_ids, thread_of};
pub(crate) use install::{HOOK_EVENTS, LOG_USER_PROMPT, detect, setting_key, telemetry_plan};

use crate::{HOOK, OTEL, ROLLOUT};

/// The newest Codex version scry was tested with.
pub(crate) const TESTED_VERSION: &str = "0.180.0";

/// The Codex binary's name on `PATH`.
const BINARY: &str = "codex";

/// The variable that names Codex's home folder, and the folder otherwise.
const HOME_ENV: &str = "CODEX_HOME";
const HOME_DEFAULT: &str = ".codex";

/// Live rollouts, one folder per day, compressed ones included: a pattern also matches a rollout
/// Codex compressed to `.jsonl.zst` once it went untouched for a week ([`JsonlTail::matches`]).
const SESSIONS_PATTERN: &str = "sessions/*/*/*/rollout-*.jsonl";
/// Archived rollouts, which Codex moves out of `sessions/` into one flat folder, compressed ones
/// included.
const ARCHIVED_PATTERN: &str = "archived_sessions/rollout-*.jsonl";

/// Every OTLP `service.name` Codex 0.172.0 exports: the TUI's and the daemon's (the library
/// default), the app-server's, `codex exec`'s, the exec server's and the code-mode host's; then
/// the names `CODEX_INTERNAL_ORIGINATOR_OVERRIDE` gives the first and `codex exec`'s
/// (`core/src/otel_init.rs:87`) in the wrappers that set it: T3 Code, whose text generation
/// runs `codex exec` (t3code `apps/server/src/provider/CodexProvider.ts:143`, `:611` at
/// `03aa57aa65`), and Codex's TypeScript SDK (`sdk/typescript/src/exec.ts:49` at
/// `rust-v0.172.0`). Any other name arrives on `otlp.unknown`.
pub(crate) const SERVICE_NAMES: [&str; 7] = [
    "codex_cli_rs",
    "codex-app-server",
    "codex_exec",
    "codex-exec-server",
    "codex-code-mode-host",
    "T3 Code",
    "codex_sdk_ts",
];

static DEF: LazyLock<HarnessDef> = LazyLock::new(|| {
    let rollout = stream(ROLLOUT);
    let otel = stream(OTEL);
    let hook = stream(HOOK);
    let root = root();
    HarnessDef {
        kind: HarnessKind::Codex,
        surfaces: Box::new([
            SurfaceSpec::JsonlTail(JsonlTail {
                stream: rollout.clone(),
                root: root.clone(),
                pattern: SESSIONS_PATTERN.into(),
            }),
            // A second surface on the same stream: a pattern matches one folder level per
            // component, and archived rollouts sit at another depth.
            SurfaceSpec::JsonlTail(JsonlTail {
                stream: rollout,
                root,
                pattern: ARCHIVED_PATTERN.into(),
            }),
            SurfaceSpec::Otlp(OtlpSurface {
                stream: otel,
                service_names: SERVICE_NAMES.map(Into::into).into(),
            }),
            SurfaceSpec::Hook(HookSurface { stream: hook }),
        ]),
        binaries: Box::new([BINARY.into()]),
        // The rollouts of the older range write their calls as `token_count`s. scry was never tested
        // with one, so its records count as untested.
        versions: VersionRanges::new(
            Box::new([]),
            vec![(
                format!("0.{USAGE_RECORDS}.0")
                    .parse()
                    .expect("a valid version"),
                Box::new([]),
            )],
        )
        .expect("one later range starts at no other's version")
        .tested([TESTED_VERSION.parse().expect("a valid version")]),
    }
});

/// Codex's home folder: `CODEX_HOME`, else `~/.codex`.
fn root() -> RootSpec {
    RootSpec {
        env: HOME_ENV.into(),
        default: PathBuf::from(HOME_DEFAULT),
    }
}

fn stream(name: &str) -> StreamName {
    name.parse().expect("a valid stream name")
}

pub(crate) fn def() -> &'static HarnessDef {
    &DEF
}

/// Codex's home folder on this site.
pub(crate) fn home(roots: &Roots) -> PathBuf {
    roots.resolve(&(&HarnessKind::Codex).into(), &root())
}

/// The quota poll when scry may check the quota, else nothing: every other Codex surface is
/// declared.
pub(crate) fn sources(roots: &Roots, can_check_quota: bool) -> Vec<Box<dyn Source>> {
    if !can_check_quota {
        return Vec::new();
    }
    vec![Box::new(quota::QuotaSource::new(
        PathBuf::from(BINARY),
        home(roots),
    ))]
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use chrono::DateTime;
    use chrono::Utc;
    use scry_pipeline::envelope::FILE;
    use scry_pipeline::{FileContext, NativeIds, RawLog, RawSignal, RawSpan};
    use serde_json::Value;

    use super::ids::tests::{id, log};
    use super::*;
    use crate::QUOTA;
    use crate::fixture::{
        Call, Fixture, HOOK_ROWS, HookRow, SPAN_ROWS, SpanRow, THREADS, TokenUsage, other_calls,
        rows,
    };
    use crate::test_rows::record;

    /// The live rollouts' surface, then the archived ones'.
    pub(super) fn rollout_surfaces() -> Vec<&'static JsonlTail> {
        def()
            .surfaces
            .iter()
            .filter_map(|surface| match surface {
                SurfaceSpec::JsonlTail(surface) => Some(surface),
                SurfaceSpec::Otlp(_) | SurfaceSpec::Hook(_) => None,
            })
            .collect()
    }

    #[test]
    fn a_rollout_moved_to_the_archive_stays_on_its_stream_and_root() {
        // The agent resumes a cursor under any surface of the harness, so a moved rollout keeps
        // its place (tests/shape.rs walks the patterns themselves).
        let [live, archived] = rollout_surfaces()[..] else {
            panic!("two rollout surfaces")
        };
        assert_eq!(
            (&live.stream, &live.root),
            (&archived.stream, &archived.root)
        );
    }

    #[test]
    fn hooks_land_on_the_codex_hook_stream() {
        // `scry hook codex` posts to `/v1/hooks/codex`, which the receiver puts on this stream.
        let hooks: Vec<&StreamName> = def()
            .surfaces
            .iter()
            .filter_map(|surface| match surface {
                SurfaceSpec::Hook(HookSurface { stream }) => Some(stream),
                SurfaceSpec::JsonlTail(_) | SurfaceSpec::Otlp(_) => None,
            })
            .collect();
        assert_eq!(hooks, [&stream(&format!("{}.hook", HarnessKind::Codex))]);
    }

    #[test]
    fn the_quota_poll_runs_only_when_scry_may_check_the_quota() {
        let roots = Roots::new(PathBuf::from("/users/someone"), |_| None, None);
        assert!(sources(&roots, false).is_empty());
        let streams: Vec<Box<[StreamName]>> = sources(&roots, true)
            .iter()
            .map(|source| source.descriptor().streams.clone())
            .collect();
        assert_eq!(streams, [Box::new([stream(QUOTA)]) as Box<[StreamName]>]);
    }

    /// The counts of a token usage object as Codex writes it.
    fn usage_of(usage: &Value) -> TokenUsage {
        let tokens = |key: &str| usage[key].as_u64().expect("a token count");
        TokenUsage {
            input: tokens("input_tokens"),
            cached_input: tokens("cached_input_tokens"),
            cache_write: tokens("cache_write_input_tokens"),
            output: tokens("output_tokens"),
            reasoning: tokens("reasoning_output_tokens"),
        }
    }

    /// The service tier the fixture gives `thread`.
    fn tier_of(thread: &str) -> Option<String> {
        THREADS
            .iter()
            .find(|known| known.id == thread)
            .and_then(|known| known.service_tier)
            .map(str::to_owned)
    }

    #[test]
    fn the_join_check_rollouts_load_through_capture_unchanged() {
        let fixture = Fixture::new(PathBuf::from("/codex-home"));
        let home = &fixture.home;
        // `file_context` reads no surface field, so either rollout surface serves; which surface
        // tails each rollout is tests/shape.rs's walk test.
        let surface = rollout_surfaces()[0];
        let mut calls = Vec::new();
        for (path, text) in &fixture.rollouts {
            let file = home.join(path).display().to_string();
            let mut ctx = FileContext::default();
            for line in text.lines() {
                file_context(surface, line.as_bytes(), &mut ctx);
                assert_eq!(
                    ctx.harness_version()
                        .map(scry_schema::HarnessVersion::as_str),
                    Some(TESTED_VERSION)
                );
                let parsed: Value = serde_json::from_str(line).expect("a JSON line");
                if parsed["type"] != "token_usage_record" {
                    continue;
                }
                let ids = ids(&log(ROLLOUT, line, &[(FILE, &file)]));
                let tier = ctx.get(&THREAD_SERVICE_TIER).map(str::to_owned);
                calls.push((ids, usage_of(&parsed["payload"]["usage"]), tier));
            }
        }

        // Every join check call, and the other rollout's compaction and the call after it.
        let other = other_calls();
        let mut expected: Vec<(NativeIds, TokenUsage, Option<String>)> = fixture
            .calls
            .iter()
            .chain(&other)
            .map(
                |Call {
                     response_id,
                     thread_id,
                     turn_id,
                     usage,
                     ..
                 }| {
                    let ids = NativeIds {
                        session: Some(thread_id.clone()),
                        turn: Some(turn_id.clone()),
                        call: Some(response_id.clone()),
                        ..NativeIds::default()
                    };
                    (ids, *usage, tier_of(thread_id.as_str()))
                },
            )
            .collect();
        let by_call = |(ids, _, _): &(NativeIds, TokenUsage, Option<String>)| ids.call.clone();
        calls.sort_by_key(by_call);
        expected.sort_by_key(by_call);
        assert_eq!(calls, expected);
    }

    #[test]
    fn the_join_check_hooks_load_through_capture_unchanged() {
        let fixture = Fixture::new(PathBuf::from("/codex-home"));
        let rows: Vec<HookRow> = rows(HOOK_ROWS);
        assert_eq!(fixture.hooks.len(), rows.len());
        for (payload, row) in fixture.hooks.iter().zip(&rows) {
            let ids = ids(&log(HOOK, payload, &[]));
            assert_eq!(
                (ids.session, ids.turn),
                (id(&row.thread_id), id(&row.turn_id))
            );
            let payload: Value = serde_json::from_str(payload).expect("JSON");
            assert_eq!(usage_of(&payload["token_usage"]), row.usage);
            assert_eq!(payload["hook_event_name"], "PostModelRequest");
        }
    }

    /// An OTLP/JSON span's or log record's attributes as the raw table holds them.
    fn raw_attributes(otlp: &Value) -> BTreeMap<String, String> {
        otlp["attributes"]
            .as_array()
            .expect("attributes")
            .iter()
            .map(|attribute| {
                let value = &attribute["value"];
                let value = value["stringValue"]
                    .as_str()
                    .or_else(|| value["intValue"].as_str())
                    .map_or_else(|| value["boolValue"].to_string(), str::to_owned);
                (attribute["key"].as_str().expect("a key").to_owned(), value)
            })
            .collect()
    }

    /// One OTLP/JSON span as the raw table holds it.
    fn raw_span(span: &Value) -> RawSpan {
        let attributes = raw_attributes(span);
        let id = |key: &str| span[key].as_str().map(str::to_owned);
        RawSpan {
            start: DateTime::UNIX_EPOCH,
            duration_ns: 1,
            trace_id: id("traceId")
                .expect("a trace id")
                .parse()
                .expect("a valid trace id"),
            span_id: id("spanId")
                .expect("a span id")
                .parse()
                .expect("a valid span id"),
            parent_span_id: id("parentSpanId").map(|id| id.parse().expect("a valid span id")),
            name: span["name"].as_str().expect("a name").to_owned(),
            status_code: String::new(),
            attributes,
            events: Box::new([]),
        }
    }

    #[test]
    fn the_join_check_spans_load_through_capture_unchanged() {
        let fixture = Fixture::new(PathBuf::from("/codex-home"));
        let mut usage = Vec::new();
        for resource in fixture.traces["resourceSpans"]
            .as_array()
            .expect("resources")
        {
            let service = resource["resource"]["attributes"][0]["value"]["stringValue"]
                .as_str()
                .expect("a service name");
            assert!(SERVICE_NAMES.contains(&service), "{service}");
            let spans: Vec<RawSpan> = resource["scopeSpans"][0]["spans"]
                .as_array()
                .expect("spans")
                .iter()
                .map(raw_span)
                .collect();
            let parent_of = |span: &RawSpan| {
                spans
                    .iter()
                    .find(|parent| Some(&parent.span_id) == span.parent_span_id.as_ref())
            };
            // A usage span's turn is on the try two steps above it.
            for span in spans
                .iter()
                .filter(|span| span.attributes.contains_key("gen_ai.usage.input_tokens"))
            {
                let try_span = parent_of(span)
                    .and_then(parent_of)
                    .expect("a try above the usage span");
                assert_eq!(try_span.name, "try_run_sampling_request");
                let turn = ids(&record(
                    OTEL,
                    1,
                    BTreeMap::new(),
                    RawSignal::Span(Box::new(try_span.clone())),
                ))
                .turn;
                let tokens = |key: &str| span.attributes[key].parse::<u64>().expect("a count");
                let span_usage = TokenUsage {
                    input: tokens("gen_ai.usage.input_tokens"),
                    cached_input: tokens("gen_ai.usage.cache_read.input_tokens"),
                    cache_write: tokens("gen_ai.usage.cache_write.input_tokens"),
                    output: tokens("gen_ai.usage.output_tokens"),
                    reasoning: tokens("codex.usage.reasoning_output_tokens"),
                };
                usage.push((turn, span_usage));
            }
        }
        // The join check's tries, then the other rollout's but its compaction, which runs
        // under no try.
        let [before, _, after] = other_calls();
        let expected: Vec<_> = rows::<SpanRow>(SPAN_ROWS)
            .into_iter()
            .chain([&before, &after].map(SpanRow::from))
            .filter(|row| !row.warmup)
            .map(|row| {
                let turn = row
                    .turn_id
                    .as_deref()
                    .expect("a call's span row names its turn");
                (id(turn), row.usage.expect("a call's span row has tokens"))
            })
            .collect();
        assert_eq!(usage, expected);
    }

    #[test]
    fn the_join_check_log_events_load_through_capture_unchanged() {
        let fixture = Fixture::new(PathBuf::from("/codex-home"));
        let mut events = Vec::new();
        for resource in fixture.logs["resourceLogs"].as_array().expect("resources") {
            let service = resource["resource"]["attributes"][0]["value"]["stringValue"]
                .as_str()
                .expect("a service name");
            assert!(SERVICE_NAMES.contains(&service), "{service}");
            for event in resource["scopeLogs"][0]["logRecords"]
                .as_array()
                .expect("log records")
            {
                let attributes = raw_attributes(event);
                // The first call's tool result is no call's `response.completed`.
                if attributes["event.name"] != "codex.sse_event" {
                    continue;
                }
                let log = RawLog {
                    timestamp: DateTime::UNIX_EPOCH,
                    event_name: "codex.sse_event".to_owned(),
                    body: String::new(),
                    attributes: attributes.clone(),
                    trace_id: None,
                    span_id: None,
                };
                let session = ids(&record(OTEL, 1, BTreeMap::new(), RawSignal::Log(log))).session;
                let count = |key: &str| attributes[key].parse::<u64>().expect("a count");
                let usage = TokenUsage {
                    input: count("input_token_count"),
                    cached_input: count("cached_token_count"),
                    cache_write: count("cache_write_token_count"),
                    output: count("output_token_count"),
                    reasoning: count("reasoning_token_count"),
                };
                let time = attributes["event.timestamp"].clone();
                events.push((
                    session,
                    time,
                    usage,
                    attributes.get("service_tier").cloned(),
                ));
            }
        }

        // Each call's `response.completed` with its thread's tier, and each warm-up's, which
        // reports 2 input tokens and never a tier.
        let time = |time: DateTime<Utc>| time.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
        let warmups = rows::<SpanRow>(SPAN_ROWS)
            .into_iter()
            .filter(|row| row.warmup)
            .map(|row| {
                let usage = TokenUsage {
                    input: 2,
                    ..TokenUsage::default()
                };
                (id(&row.thread_id), time(row.time), usage, None)
            });
        let other = other_calls();
        let mut expected: Vec<_> = fixture
            .calls
            .iter()
            .chain(&other)
            .map(|call| {
                let thread = call.thread_id.as_str();
                (
                    Some(call.thread_id.clone()),
                    time(call.time),
                    call.usage,
                    tier_of(thread),
                )
            })
            .chain(warmups)
            .collect();
        expected.sort_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)));
        assert_eq!(events, expected);
    }
}

//! Synthetic chains of Claude Code 2.1.312's retry runs: every attempt a run made, in order, each
//! with the call it belongs to, if any.
//!
//! A chain is written as tokens, one per transcript line:
//! - `u:P` a person's prompt `P`; `m:P` another `user` line of prompt `P` (a tool result, an
//!   interrupt marker or a command line); `k:P` a compaction summary of prompt `P`;
//! - `f:D>N` a failed attempt with digest `D` whose true call is `N`, or `f:D>-` for one whose
//!   request never got a call;
//! - `c:N:D` call `N`, its own attempt with digest `D` and its answer; a `*` after it says the
//!   call is a non-streaming fallback, a `!` that its `usage.iterations` is empty (a cut kept);
//! - `e` a request that failed for good (`isApiErrorMessage`); `x` a cut notice
//!   (`streamCutCause`), which cuts the call before it; `s` a `system` line.

use std::collections::{BTreeMap, BTreeSet};

use scry_pipeline::{LinkInput, Linker, RawRecord};
use scry_schema::{CoreRow, EdgeKind, EventId, Link, MarkKind, NativeId, SessionId, Unit};
use serde_json::{Value, json};

use super::{Retry, chain, links};
use crate::OTEL;
use crate::capture::fixture::log_record;
use crate::fixture::merge;
use crate::normalize::conversation::records::{native, received, rows, transcript};
use crate::normalize::conversation::{attempt_id, call_id, owner};

/// How a chain's failed attempts scored: linked as the truth says, left unlinked although they
/// have a call, or linked to another call.
#[derive(Debug, Default, PartialEq, Eq)]
struct Score {
    correct: u32,
    orphaned: u32,
    wrong: u32,
}

impl std::ops::AddAssign for Score {
    fn add_assign(&mut self, other: Self) {
        self.correct += other.correct;
        self.orphaned += other.orphaned;
        self.wrong += other.wrong;
    }
}

/// One run: its name, and its chains (a session's main file, then each subagent).
struct Run {
    name: &'static str,
    chains: &'static [&'static str],
}

/// The transcript lines of one chain, and what its tokens say each attempt and call should
/// get.
struct Built {
    lines: Vec<String>,
    truth: Vec<(NativeId, Option<u32>)>,
    fallbacks: BTreeSet<u32>,
    cuts: BTreeSet<u32>,
}

/// Writes one chain's lines: a session `s-<name>`'s, or its subagent `agent`'s.
struct Writer<'a> {
    name: &'a str,
    agent: Option<&'a str>,
    built: Built,
    last_call: Option<u32>,
}

impl Writer<'_> {
    /// Writes a line of `kind` with `fields`; its uuid.
    fn push(&mut self, kind: &str, fields: Value) -> String {
        let n = self.built.lines.len();
        let uuid = format!("{}-{n}", self.name);
        let mut line = json!({
            "type": kind, "uuid": uuid, "sessionId": format!("s-{}", self.name),
            "timestamp": format!("2026-10-29T16:00:{:02}.000Z", n % 60),
        });
        if let Some(agent) = self.agent {
            line["agentId"] = agent.into();
            // `api-request` lines carry `agentId` and no `isSidechain`.
            if kind != "api-request" {
                line["isSidechain"] = true.into();
            }
        }
        if kind == "api-request" {
            line["id"] = line["uuid"].take();
            line.as_object_mut().expect("an object").remove("uuid");
        }
        merge(&mut line, fields);
        self.built.lines.push(line.to_string());
        uuid
    }

    /// A `user` line of prompt `prompt` with `fields` and `content`.
    fn user(&mut self, prompt: &str, content: &Value, mut fields: Value) {
        fields["promptId"] = format!("{}-{prompt}", self.name).into();
        fields["message"] = json!({ "role": "user", "content": content });
        self.push("user", fields);
    }

    fn synthetic(&mut self, fields: Value) {
        let mut line = json!({ "isApiErrorMessage": true, "message": { "model": "<synthetic>", "role": "assistant", "content": [], "usage": { "input_tokens": 0 } } });
        merge(&mut line, fields);
        self.push("assistant", line);
    }

    fn attempt(&mut self, digest: &str) -> String {
        self.push(
            "api-request",
            json!({ "requestDigest": digest, "keep": 0, "tail": [] }),
        )
    }

    /// Call `number`: its own attempt with `digest` and its answer.
    fn call(&mut self, number: u32, digest: &str, has_empty_iterations: bool) {
        let attempt = self.attempt(digest);
        let iterations = if has_empty_iterations {
            json!([])
        } else {
            json!([{ "type": "message", "input_tokens": 9 }])
        };
        let name = self.name;
        self.push(
            "assistant",
            json!({
                "requestId": format!("req_{name}_{number}"), "requestRef": attempt,
                "message": { "id": format!("msg_{name}_{number}"), "model": "claude-haiku-5-5", "role": "assistant",
                    "content": [{ "type": "text", "text": "42" }], "stop_reason": "end_turn",
                    "usage": { "input_tokens": 9, "output_tokens": 3, "iterations": iterations } },
            }),
        );
        self.last_call = Some(number);
    }

    fn token(&mut self, token: &str) {
        let (kind, rest) = token.split_once(':').unwrap_or((token, ""));
        match kind {
            "u" => self.user(rest, &json!(format!("Prompt {rest}.")), json!({})),
            "m" => {
                let result =
                    json!([{ "type": "tool_result", "tool_use_id": "toolu_1", "content": "42" }]);
                self.user(rest, &result, json!({}));
            }
            "k" => self.user(
                rest,
                &json!("Summary."),
                json!({ "isCompactSummary": true }),
            ),
            "f" => {
                let (digest, call) = rest.split_once('>').expect("f:D>N");
                let id = self.attempt(digest);
                self.built.truth.push((native(&id), call.parse().ok()));
            }
            "c" => {
                let (number, digest) = rest.split_once(':').expect("c:N:D");
                let number: u32 = number.parse().expect("a call number");
                let has_empty_iterations = digest.contains('!');
                if digest.contains('*') {
                    self.built.fallbacks.insert(number);
                }
                if has_empty_iterations {
                    self.built.cuts.insert(number);
                }
                self.call(
                    number,
                    digest.trim_end_matches(['*', '!']),
                    has_empty_iterations,
                );
            }
            "e" => self.synthetic(json!({ "error": "server_error" })),
            "x" => {
                self.synthetic(json!({ "streamCutCause": "stale_connection" }));
                let call = self.last_call.expect("a cut notice follows a call");
                self.built.cuts.insert(call);
            }
            "s" => {
                self.push(
                    "system",
                    json!({ "subtype": "api_error", "level": "error" }),
                );
            }
            other => panic!("unknown token {other}"),
        }
    }
}

/// The chain `tokens` of session `s-<name>`, or of its subagent `agent`.
fn build(name: &str, agent: Option<&str>, tokens: &str) -> Built {
    let mut writer = Writer {
        name,
        agent,
        built: Built {
            lines: Vec::new(),
            truth: Vec::new(),
            fallbacks: BTreeSet::new(),
            cuts: BTreeSet::new(),
        },
        last_call: None,
    };
    for token in tokens.split_whitespace() {
        writer.token(token);
    }
    writer.built
}

/// Scores one run's chains against the truth and checks its marks.
fn score(run: &Run) -> Score {
    let mut total = Score::default();
    for (n, tokens) in run.chains.iter().enumerate() {
        // Each chain names its calls and lines apart, as the harness's own ids are unique.
        let name = format!("{}-{n}", run.name);
        let agent = (n > 0).then(|| format!("a-{name}"));
        let built = build(&name, agent.as_deref(), tokens);
        let records = transcript(&built.lines);
        let links = links(&chain(&rows(&records)));
        let call_number = |id: EventId| -> u32 {
            (1..=99)
                .find(|number| {
                    EventId::from(call_id(&native(&format!("req_{name}_{number}")))) == id
                })
                .expect("a call of the chain")
        };
        let linked: BTreeMap<EventId, u32> = links
            .iter()
            .filter_map(|link| match link {
                Link::Edge {
                    kind: EdgeKind::AttemptOf,
                    child,
                    parent,
                } => Some((*child, call_number(*parent))),
                _ => None,
            })
            .collect();
        for (attempt, truth) in &built.truth {
            match (linked.get(&attempt_id(attempt).into()), truth) {
                (got, want) if got == want.as_ref() => total.correct += 1,
                (None, Some(_)) => total.orphaned += 1,
                _ => total.wrong += 1,
            }
        }
        let marked = |mark: MarkKind| -> BTreeSet<u32> {
            links
                .iter()
                .filter_map(|link| match link {
                    Link::Mark { kind, child } if *kind == mark => Some(call_number(*child)),
                    _ => None,
                })
                .collect()
        };
        assert_eq!(
            marked(MarkKind::FallbackCall),
            built.fallbacks,
            "{} fallbacks",
            run.name
        );
        assert_eq!(marked(MarkKind::CutCall), built.cuts, "{} cuts", run.name);
    }
    total
}

fn total(runs: &[Run]) -> Score {
    let mut total = Score::default();
    for run in runs {
        total += score(run);
    }
    total
}

/// Headless retries (r01 to r07), a request that fails for good and then a new prompt (t1 TUI,
/// h1 headless with `--resume`, s1 SDK), and concurrent subagents (c2, c3).
const RETRY_REPAIR: &[Run] = &[
    // 529 then 429 on request 1, 529 on request 2.
    Run {
        name: "r01",
        chains: &["u:p f:a>1 s f:a>1 c:1:a m:p f:b>2 c:2:b"],
    },
    // A cut mid block, then its retry.
    Run {
        name: "r02",
        chains: &["u:p f:a>1 c:1:a m:p c:2:b"],
    },
    // Cuts kept as calls: after a tool_use block (a cut notice) and after text (empty iterations).
    Run {
        name: "r03",
        chains: &["u:p c:1:a x m:p c:2:b! m:p c:3:c"],
    },
    // Every streaming attempt cut; the non-streaming fallback serves the call.
    Run {
        name: "r04",
        chains: &["u:p f:a>1 s f:a>1 s f:a>1 c:1:b* m:p c:2:c"],
    },
    // Every attempt cut, the fallback too: the request never succeeds.
    Run {
        name: "r05",
        chains: &["u:p f:a>- f:a>- f:a>- f:b>- f:b>- e"],
    },
    // 529 on request 1; request 2 cut, then a real 400, then served.
    Run {
        name: "r06",
        chains: &["u:p f:a>1 c:1:a m:p f:b>2 f:b>2 c:2:b"],
    },
    Run {
        name: "r07",
        chains: &["u:p f:a>1 f:a>1 f:a>1 c:1:b* m:p c:2:c"],
    },
    Run {
        name: "t1",
        chains: &["u:a f:a>- f:a>- f:a>- f:b>- f:b>- e s u:b c:1:c"],
    },
    Run {
        name: "h1",
        chains: &["u:a f:a>- s f:a>- f:a>- f:b>- f:b>- e u:b c:1:c"],
    },
    Run {
        name: "s1",
        chains: &["u:a f:a>- s f:a>- f:a>- f:b>- e u:b c:1:c"],
    },
    // The subagent's first request falls back while the main loop runs.
    Run {
        name: "c2",
        chains: &[
            "u:p c:1:a m:p c:2:b m:p c:3:c",
            "m:p f:a>1 f:a>1 f:a>1 c:1:b*",
        ],
    },
    // The main loop's second request gets two 529s while the subagent runs.
    Run {
        name: "c3",
        chains: &[
            "u:p c:1:a m:p f:b>2 f:b>2 c:2:b m:p c:3:c",
            "m:p c:1:a m:p c:2:b",
        ],
    },
];

/// Interrupts (i1 to i5), compactions (k1 to k5) and two re-checks (x1, x2).
const REPAIR_GAPS: &[Run] = &[
    // Esc during the backoff after the third 529, then a new prompt.
    Run {
        name: "i1",
        chains: &["u:a f:a>- f:a>- f:a>- u:b c:1:b"],
    },
    // Esc during a stalled healthy stream.
    Run {
        name: "i2",
        chains: &["u:a f:a>- u:b c:1:b"],
    },
    // Esc while the non-streaming fallback waits after three cut streams.
    Run {
        name: "i3",
        chains: &["u:a f:a>- f:a>- f:a>- f:b>- u:b c:1:c"],
    },
    // An SDK interrupt during 529 retries writes an interrupt marker under the old prompt.
    Run {
        name: "i4",
        chains: &["u:a f:a>- f:a>- s f:a>- m:a u:b c:1:b"],
    },
    // Esc during 529 retries, then the same text again: the same digest under a new prompt.
    Run {
        name: "i5",
        chains: &["u:a f:a>- f:a>- f:a>- u:b f:a>1 f:a>1 f:a>1 c:1:a"],
    },
    // A request fails for good, `/compact`, a new prompt: TUI, then SDK.
    Run {
        name: "k1",
        chains: &["u:z c:1:z u:a f:a>- f:a>- f:a>- f:a>- f:b>- f:b>- e u:k s k:k m:k u:b c:2:c"],
    },
    // An interrupted request, `/compact`, a new prompt.
    Run {
        name: "k2",
        chains: &["u:z c:1:z u:a f:a>- f:a>- f:a>- u:k s k:k m:k u:b c:2:c"],
    },
    Run {
        name: "k3",
        chains: &["u:z c:1:z u:a f:a>- f:a>- s f:a>- f:a>- f:b>- f:b>- e u:k s k:k u:b c:2:c"],
    },
    // "Prompt is too long", a reactive compaction, the retry: the one orphan.
    Run {
        name: "k5",
        chains: &["u:z c:1:z u:a f:a>2 s k:a c:2:b"],
    },
    // A background subagent's request falls back.
    Run {
        name: "x1",
        chains: &["u:p c:1:a m:p c:2:b", "m:p f:a>1 f:a>1 f:a>1 c:1:b*"],
    },
    // 529 retries, a tool call, then `--resume` with a new prompt.
    Run {
        name: "x2",
        chains: &["u:a f:a>1 f:a>1 c:1:a m:a c:2:b u:b c:3:c"],
    },
];

#[test]
fn the_retry_repair_runs_link_37_of_37_attempts_with_none_wrong() {
    assert_eq!(
        total(RETRY_REPAIR),
        Score {
            correct: 37,
            orphaned: 0,
            wrong: 0
        }
    );
}

#[test]
fn the_repair_gap_runs_link_37_of_38_attempts_leaving_the_reactive_compaction_orphan() {
    assert_eq!(
        total(REPAIR_GAPS),
        Score {
            correct: 37,
            orphaned: 1,
            wrong: 0
        }
    );
    assert_eq!(
        score(&REPAIR_GAPS[8]),
        Score {
            correct: 0,
            orphaned: 1,
            wrong: 0
        },
        "k5"
    );
}

/// The rows the loop hands the linker for `session`'s unit: that session's rows of the tables
/// it reads.
fn unit_rows(records: &[RawRecord], session: SessionId) -> Vec<CoreRow> {
    let retry = Retry::new();
    rows(records)
        .into_iter()
        .filter(|row| retry.reads().contains(&row.table()) && row.session_id() == Some(session))
        .collect()
}

/// The links the linker makes, through the trait, for `session`'s unit of `rows`.
fn link_unit(session: SessionId, rows: &[CoreRow]) -> Vec<Link> {
    Retry::new().link(&LinkInput {
        unit: Unit::Session(session),
        rows,
        related: &[],
        raw: scry_pipeline::RawLines::Read(&[]),
    })
}

#[test]
fn the_linker_reads_its_tables_and_never_places_an_otel_compaction_call() {
    // r04's fallback run, then a cut kept with its notice (r03), as the loop hands it over.
    let built = build(
        "rt",
        None,
        "u:p f:a>1 s f:a>1 s f:a>1 c:1:b* m:p c:2:c x m:p c:3:d",
    );
    let mut records = transcript(&built.lines);
    let compaction = [
        ("event.name", "api_request"),
        ("session.id", "s-rt"),
        ("request_id", "req_compact"),
        ("input_tokens", "9"),
        ("query_source", "compact"),
    ];
    records.push(log_record(OTEL, "", &compaction, received()));
    let session = SessionId::derive(owner(), &[&native("s-rt")]);
    let mut unit_rows = unit_rows(&records, session);

    // OTel calls carry no offset today. Given one between call 2 and its cut notice, only its
    // stream keeps it from taking call 2's cut mark.
    let cut_call_offset = unit_rows
        .iter()
        .find_map(|row| match row {
            CoreRow::LlmCall(call) if call.request_id == native("req_rt_2") => call.source_offset,
            _ => None,
        })
        .expect("call 2's offset");
    for row in &mut unit_rows {
        if let CoreRow::LlmCall(call) = row
            && call.request_id == native("req_compact")
        {
            call.source_offset = Some(cut_call_offset + 1);
        }
    }

    let call = |number: u32| EventId::from(call_id(&native(&format!("req_rt_{number}"))));
    let attempts = built.truth.iter().map(|(attempt, truth)| Link::Edge {
        kind: EdgeKind::AttemptOf,
        child: attempt_id(attempt).into(),
        parent: call(truth.expect("each attempt has a call")),
    });
    let marks = [
        Link::Mark {
            kind: MarkKind::FallbackCall,
            child: call(1),
        },
        Link::Mark {
            kind: MarkKind::CutCall,
            child: call(2),
        },
    ];
    let expected: BTreeSet<Link> = attempts.chain(marks).collect();
    assert_eq!(expected.len(), 5, "three attempts and two marks");
    assert_eq!(
        link_unit(session, &unit_rows),
        expected.into_iter().collect::<Vec<_>>()
    );
}

#[test]
fn a_forks_copied_lines_stored_first_leave_the_originals_attempts_linked() {
    // A large request body follows each attempt, so the copied lines' offsets in the fork's
    // file fall among the original's attempts.
    let built = build("o", None, "u:1 f:d1>1 c:1:d1 u:2 f:d2>2 c:2:d2");
    let blob = json!({ "type": "api-request-blob", "body": "x".repeat(3_000) }).to_string();
    let parsed: Vec<Value> = built
        .lines
        .iter()
        .map(|line| serde_json::from_str(line).expect("JSON"))
        .collect();
    let mut original = Vec::new();
    for (line, parsed) in built.lines.iter().zip(&parsed) {
        original.push(line.clone());
        if parsed["type"] == "api-request" {
            original.push(blob.clone());
        }
    }
    let copied: Vec<String> = parsed
        .iter()
        .filter(|line| line["type"] == "user" || line["type"] == "assistant")
        .map(|line| {
            let mut copy = line.clone();
            let uuid = line["uuid"].as_str().expect("a uuid");
            copy["forkedFrom"] = json!({ "sessionId": "s-o", "messageUuid": uuid });
            copy["uuid"] = format!("c-{uuid}").into();
            copy["sessionId"] = "s-fork".into();
            copy.to_string()
        })
        .collect();

    let (original, copied) = (transcript(&original), transcript(&copied));
    let session = SessionId::derive(owner(), &[&native("s-o")]);
    let links = |records: Vec<RawRecord>| link_unit(session, &unit_rows(&records, session));
    let original_first = links(original.iter().chain(&copied).cloned().collect());
    let truth: BTreeSet<Link> = built
        .truth
        .iter()
        .map(|(attempt, call)| {
            let call = call.expect("each attempt has a call");
            Link::Edge {
                kind: EdgeKind::AttemptOf,
                child: attempt_id(attempt).into(),
                parent: call_id(&native(&format!("req_o_{call}"))).into(),
            }
        })
        .collect();
    assert_eq!(
        original_first.iter().copied().collect::<BTreeSet<_>>(),
        truth
    );
    assert_eq!(
        links(copied.iter().chain(&original).cloned().collect()),
        original_first
    );
}

// Chains outside the totals above, for the fallback repair's stops.

#[test]
fn a_fallback_repair_stops_at_a_user_line() {
    // An Esc-abandoned request resubmitted (i5), whose retries end in a fallback (r04).
    let run = Run {
        name: "h1",
        chains: &["u:a f:a>- u:b f:a>1 f:a>1 c:1:b*"],
    };
    assert_eq!(
        score(&run),
        Score {
            correct: 3,
            orphaned: 0,
            wrong: 0
        }
    );
}

#[test]
fn a_fallback_repair_skips_a_digest_a_call_of_the_prompt_carries() {
    let run = Run {
        name: "h2",
        chains: &["u:p c:1:a f:a>- c:2:b*"],
    };
    assert_eq!(
        score(&run),
        Score {
            correct: 1,
            orphaned: 0,
            wrong: 0
        }
    );
}

#[test]
fn a_resubmitted_texts_call_takes_only_the_attempts_of_its_own_prompt() {
    // i5: the abandoned attempts share the call's digest, and only their prompt keeps them out.
    let built = build("i5", None, REPAIR_GAPS[4].chains[0]);
    let records = transcript(&built.lines);
    let links = links(&chain(&rows(&records)));
    let linked: BTreeSet<EventId> = links
        .iter()
        .filter_map(|link| match link {
            Link::Edge {
                kind: EdgeKind::AttemptOf,
                child,
                ..
            } => Some(*child),
            _ => None,
        })
        .collect();
    let second_prompts = ["i5-5", "i5-6", "i5-7"].map(|id| attempt_id(&native(id)).into());
    assert_eq!(linked, BTreeSet::from(second_prompts));
}

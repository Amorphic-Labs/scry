use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use scry_schema::{EventId, LlmCallId, SessionId, UsageSource};

use super::*;

mod order;
mod readings;

fn session(n: u32) -> SessionId {
    SessionId::from_bytes(u128::from(n).to_be_bytes())
}

fn time(seconds: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(1_800_000_000 + seconds, 0).expect("a time")
}

fn line(holder: u32, seconds: i64, holds: Held) -> CallLine {
    CallLine {
        session: session(holder),
        at: time(seconds),
        holds,
    }
}

fn call(n: u32) -> ModelCallLine {
    // Distribute invented ids across the whole space like the hashes in files.
    let id = u128::from(n).wrapping_mul(0x9e37_79b9_7f4a_7c15_bf58_476d_1ce4_e5b9);
    ModelCallLine {
        position: None,
        id: CallKey::Request {
            call: LlmCallId::from_bytes(id.to_be_bytes()),
            message: 1,
        },
        model: Some("claude-haiku-5-5".parse().expect("model")),
        tokens: Some(Tokens::from([10, n % 140_000, 200, 40, 100, 0])),
        reasoning: n % 101,
        parts: Box::default(),
        is_finished: true,
        origin: LineOrigin::Own,
        source: UsageSource::Recorded,
        speed: None,
        service_tier: None,
        region: None,
    }
}

fn copy(from: u32) -> LineOrigin {
    LineOrigin::Copied {
        from: Some(session(from)),
        has_new_time: false,
    }
}

fn lists_bytes(lists: &[Arc<CallList>]) -> usize {
    let mut bytes = size_of_val(lists);
    for list in lists {
        bytes += size_of::<CallList>() + 2 * size_of::<usize>();
        bytes += size_of_val(&*list.calls)
            + size_of_val(&*list.covered)
            + size_of_val(&*list.totals)
            + list
                .totals
                .iter()
                .map(|r| r.model.as_str().len())
                .sum::<usize>()
            + size_of_val(&*list.own_times)
            + size_of_val(&*list.details)
            + size_of_val(&*list.tools)
            + size_of_val(&*list.copied_tools);
        for (detail, _) in &list.details {
            bytes += detail.model.as_ref().map_or(0, |m| m.as_str().len());
            bytes += detail.service_tier.as_ref().map_or(0, |t| t.as_str().len());
            bytes += detail.region.as_ref().map_or(0, |r| r.as_str().len());
            bytes += size_of_val(&*detail.parts);
            bytes += detail
                .parts
                .iter()
                .filter_map(|(m, _)| m.as_ref())
                .map(|m| m.as_str().len())
                .sum::<usize>();
        }
    }
    bytes
}

fn history(holder: u32) -> Arc<CallList> {
    let mut list = CallList::new(session(holder));
    let copies = if holder % 2 == 1 { 60 } else { 0 };
    let lines = (0..1000 + copies).flat_map(|slot| {
        let copied = slot >= 1000;
        let n = if copied {
            (holder - 1) * 1000 + slot - 1000
        } else {
            holder * 1000 + slot
        };
        let mut reply = call(n);
        if copied {
            reply.origin = copy(holder - 1);
        }
        let id = reply.id.event();
        let at = i64::from(n) * 5;
        [
            line(holder, at, Held::Model(reply)),
            line(
                holder,
                at,
                Held::Tool {
                    id,
                    is_copied: copied,
                },
            ),
        ]
    });
    list.join(lines).expect("one session");
    Arc::new(list)
}

#[test]
fn seven_hundred_thousand_calls_fit_the_budget() {
    let mut lists: Vec<_> = (0..700).map(history).collect();
    check_budget(&mut lists, &CallFacts::default());
    let facts = (0..700_000)
        .map(|n| (call(n).id.event(), ClassId(n % 4 + 1)))
        .collect();
    check_budget(&mut lists, &facts);
}

#[expect(
    clippy::disallowed_methods,
    reason = "measure a full recount with a monotonic clock"
)]
#[expect(
    clippy::print_stdout,
    reason = "report the measured list size and median recount time"
)]
fn check_budget(lists: &mut [Arc<CallList>], facts: &CallFacts) {
    let start = Instant::now();
    for list in &mut *lists {
        list.set_facts(facts).expect("classes fit");
    }
    let join = start.elapsed();
    let bytes = lists_bytes(lists);
    let strict = std::env::var_os("SCRY_COUNT_STRICT").is_some();
    let prices = PriceBook::built_in();
    let mut times = Vec::new();
    for _ in 0..if strict { 21 } else { 1 } {
        let start = Instant::now();
        let table = count(lists, prices);
        times.push(start.elapsed());
        assert_eq!(
            table.sessions().map(|s| table.tools(s)).sum::<u64>(),
            700_000
        );
        let totals = table.sum_by(time(-1000)..time(4_000_000), |_| Some(()));
        assert_eq!(totals[&()].calls, 700_000);
        assert_eq!(totals[&()].unpriced, 0);
        assert!(totals[&()].cost > Cost(0));
        if !facts.is_empty() {
            let classes = table.sum_by(time(-1000)..time(4_000_000), |c| Some(c.class));
            for class in 1..=4 {
                assert_eq!(classes[&ClassId(class)].calls, 175_000);
            }
        }
    }
    times.sort_unstable();
    // A shared runner can deschedule the test. Gate its fastest full recount
    // and report the median too, so sustained slowdowns remain visible.
    let elapsed = times[0];
    let median = times[times.len() / 2];
    println!(
        "700,000 requests and tools plus 3% copies, {} facts: join {join:?}, best {elapsed:?}, median {median:?}, {bytes} list bytes",
        facts.len()
    );
    assert!(bytes < 50_000_000);
    let limit = if strict {
        Duration::from_millis(100)
    } else {
        Duration::from_secs(30)
    };
    assert!(elapsed <= limit, "{elapsed:?}");
}

fn held(holder: u32, n: u32) -> CallLine {
    line(holder, 0, Held::Model(call(n)))
}

fn inherited(holder: u32, from: u32, n: u32) -> CallLine {
    line(
        holder,
        0,
        Held::Model(ModelCallLine {
            origin: copy(from),
            ..call(n)
        }),
    )
}

fn message(holder: u32, original: u32, origin: LineOrigin) -> CallLine {
    let id = CallKey::Message {
        message: call(1).id.event(),
        line: original,
    };
    line(
        holder,
        0,
        Held::Model(ModelCallLine {
            id,
            origin,
            ..call(1)
        }),
    )
}

fn parent(holder: u32, from: u32) -> CallLine {
    line(holder, 0, Held::Parent(session(from)))
}

fn tool(holder: u32, is_copied: bool) -> CallLine {
    line(
        holder,
        0,
        Held::Tool {
            id: call(1).id.event(),
            is_copied,
        },
    )
}

fn table(lines: &[CallLine]) -> CallTable {
    let mut lists = std::collections::BTreeMap::new();
    for l in lines {
        let list = lists
            .entry(l.session)
            .or_insert_with(|| CallList::new(l.session));
        list.join([l.clone()]).expect("one session");
    }
    let lists: Vec<_> = lists.into_values().map(Arc::new).collect();
    count(&lists, PriceBook::built_in())
}

struct Case {
    name: &'static str,
    lines: Vec<CallLine>,
    owners: Vec<u32>,
}

fn case(name: &'static str, lines: Vec<CallLine>, owners: &[u32]) -> Case {
    Case {
        name,
        lines,
        owners: owners.to_vec(),
    }
}

fn identity_cases() -> Vec<Case> {
    let request = |holder, message| {
        line(
            holder,
            0,
            Held::Model(ModelCallLine {
                id: CallKey::Request {
                    call: LlmCallId::from_bytes(*call(1).id.event().as_bytes()),
                    message,
                },
                ..call(1)
            }),
        )
    };
    let unmarked = |holder, id| message(holder, id, LineOrigin::Own);
    vec![
        case("different requests", vec![held(1, 1), held(2, 2)], &[1, 2]),
        case(
            "unrelated messages",
            vec![unmarked(1, 1), unmarked(2, 2)],
            &[1, 2],
        ),
        case(
            "different messages",
            vec![request(1, 1), request(2, 2)],
            &[1, 2],
        ),
        case("unrelated tools", vec![tool(1, false), tool(2, false)], &[]),
        case("old resume", vec![held(2, 1), held(1, 1)], &[1]),
        case("old lines", vec![unmarked(2, 1), unmarked(1, 1)], &[1]),
        case(
            "headless",
            vec![unmarked(1, 1), message(2, 2, copy(1))],
            &[1],
        ),
        case(
            "gateway siblings",
            vec![parent(2, 1), parent(3, 1), unmarked(2, 2), unmarked(3, 3)],
            &[2, 3],
        ),
        case(
            "seed matches any message",
            vec![request(1, 0), request(2, 3)],
            &[1],
        ),
        case(
            "gateway reuse",
            vec![unmarked(1, 1), unmarked(1, 2)],
            &[1, 1],
        ),
        case(
            "same request different model",
            vec![
                held(1, 1),
                line(
                    2,
                    0,
                    Held::Model(ModelCallLine {
                        model: None,
                        ..call(1)
                    }),
                ),
            ],
            &[1, 2],
        ),
    ]
}

fn ownership() -> Vec<Case> {
    let own = |holder, seconds| line(holder, seconds, Held::Own);
    vec![
        case("original", vec![held(1, 1), inherited(2, 1, 1)], &[1]),
        case("missing", vec![inherited(2, 1, 1)], &[2]),
        case(
            "deleted and kept",
            vec![held(1, 1), inherited(2, 1, 1)],
            &[1],
        ),
        case("deleted and purged", vec![inherited(2, 1, 1)], &[2]),
        case(
            "two forks",
            vec![inherited(2, 1, 1), inherited(3, 1, 1), own(3, 2), own(2, 5)],
            &[3],
        ),
        case(
            "fork of a fork",
            vec![
                held(1, 1),
                inherited(2, 1, 1),
                held(2, 2),
                inherited(3, 2, 2),
                inherited(3, 2, 1),
            ],
            &[1, 2],
        ),
        case(
            "nearer parent",
            vec![
                inherited(2, 1, 1),
                inherited(3, 1, 1),
                parent(3, 2),
                own(3, 1),
                own(2, 2),
            ],
            &[2],
        ),
        case(
            "named holder",
            vec![inherited(2, 3, 1), inherited(3, 1, 1), own(2, 1), own(3, 2)],
            &[3],
        ),
        case(
            "two headless",
            vec![
                message(2, 2, copy(1)),
                message(3, 3, copy(1)),
                own(3, 1),
                own(2, 2),
            ],
            &[3],
        ),
        case(
            "directive",
            vec![held(2, 1), held(1, 1), line(1, 1, Held::CopiesEnd)],
            &[2],
        ),
        case(
            "cycle",
            vec![
                held(1, 1),
                held(2, 1),
                parent(1, 2),
                parent(2, 1),
                own(1, 2),
                own(2, 1),
            ],
            &[2],
        ),
    ]
}

fn usage() -> Vec<Case> {
    let version = |holder, at, input, output, is_finished| {
        line(
            holder,
            at,
            Held::Model(ModelCallLine {
                tokens: Some(Tokens::from([input, 0, 0, 0, output, 0])),
                is_finished,
                origin: if holder == 1 {
                    LineOrigin::Own
                } else {
                    copy(1)
                },
                ..call(1)
            }),
        )
    };
    let retimed = || {
        line(
            2,
            86_400,
            Held::Model(ModelCallLine {
                origin: LineOrigin::Copied {
                    from: Some(session(1)),
                    has_new_time: true,
                },
                ..call(1)
            }),
        )
    };
    let without_counts = || line(2, 0, Held::CopiedWithoutCounts);
    let reading = |at, offset, model| {
        line(
            1,
            at,
            Held::Model(ModelCallLine {
                id: CallKey::RunningTotal {
                    call: LlmCallId::from_bytes(*call(1).id.event().as_bytes()),
                    offset,
                },
                model,
                ..call(1)
            }),
        )
    };
    vec![
        case(
            "total repeated on another model after a clock step",
            vec![reading(0, 1 << 32, None), reading(1, 7, call(1).model)],
            &[1],
        ),
        case(
            "four versions",
            vec![
                version(1, 1, 5, 1, false),
                version(1, 2, 5, 3, false),
                version(1, 3, 5, 4, false),
                version(1, 4, 5, 8, true),
            ],
            &[1],
        ),
        case(
            "cut",
            vec![version(1, 1, 10, 1, false), version(2, 5, 10, 9, true)],
            &[1],
        ),
        case(
            "disagree",
            vec![version(1, 1, 10, 2, true), version(2, 4, 1, 6, true)],
            &[1],
        ),
        case("original time", vec![held(1, 1), retimed()], &[1]),
        case("new time", vec![retimed()], &[2]),
        case(
            "copied tool",
            vec![
                tool(1, false),
                tool(2, true),
                parent(2, 1),
                without_counts(),
            ],
            &[],
        ),
        case(
            "orphan tool",
            vec![tool(2, true), parent(2, 1), without_counts()],
            &[],
        ),
    ]
}

fn cases() -> impl Iterator<Item = Case> {
    identity_cases()
        .into_iter()
        .chain(ownership())
        .chain(usage())
}

#[test]
fn ownership_cases() {
    for Case {
        name,
        lines,
        owners,
    } in cases()
    {
        let result = table(&lines);
        let calls: Vec<_> = result.sessions().flat_map(|id| result.calls(id)).collect();
        assert_eq!(
            calls.iter().map(|c| c.cell.session).collect::<Vec<_>>(),
            owners.into_iter().map(session).collect::<Vec<_>>(),
            "{name}"
        );
        let marks = |n| result.marks(session(n)).expect("a holder");
        let tools = |n| result.tools(session(n));
        match name {
            "total repeated on another model after a clock step" => {
                assert_eq!(calls[0].at, time(1));
                assert_eq!(calls[0].cell.model, call(1).model);
            }
            "unrelated tools" => assert_eq!((tools(1), tools(2)), (1, 1)),
            "four versions" => assert_eq!((calls[0].at, calls[0].sum.tokens[4]), (time(1), 8)),
            "old resume" | "old lines" => assert_eq!(marks(1).owner_uncertain, 1),
            "cut" => assert_eq!((calls[0].at, calls[0].sum.tokens[4]), (time(1), 9)),
            "disagree" => assert_eq!((marks(1).disagree, calls[0].sum.tokens[4]), (1, 6)),
            "original time" => assert_eq!((calls[0].at, marks(1).day_uncertain), (time(0), 0)),
            "new time" => assert_eq!((calls[0].at, marks(2).day_uncertain), (time(86_400), 1)),
            "copied tool" => assert_eq!(
                (tools(1), tools(2), marks(2).copied_without_counts),
                (1, 0, false)
            ),
            "orphan tool" => assert_eq!((tools(2), marks(2).copied_without_counts), (1, true)),
            _ => {}
        }
    }
}

fn joined(lines: &[CallLine]) -> CallList {
    let mut list = CallList::new(session(1));
    list.join(lines.iter().cloned()).expect("one session");
    list
}

proptest::proptest! {
    #[test]
    fn joining_is_commutative_associative_and_idempotent(
        batches in proptest::collection::vec((0_u32..10, -5_i64..5, 0_u32..9, 0_usize..3), 0..64)
    ) {
        let mut parts = [Vec::new(), Vec::new(), Vec::new()];
        for (id, at, kind, batch) in batches {
            let holds = match kind {
                0 => Held::Own,
                1 => Held::CopiesEnd,
                2 => Held::Parent(session(id)),
                3 | 4 => Held::Tool { id: call(id).id.event(), is_copied: kind == 4 },
                _ => Held::Model(ModelCallLine { is_finished: kind == 5,
                    origin: if kind == 6 { copy(2) } else { LineOrigin::Own },
                    tokens: Some(Tokens::from([id,kind,0,0,kind,id])), ..call(id) }),
            };
            parts[batch].push(line(1, at, holds));
        }
        let [a,b,c] = parts.each_ref().map(|p| joined(p));
        let merge = |mut left: CallList, right| {
            left.merge(right).expect("same session");
            left
        };
        assert_eq!(merge(a.clone(), a.clone()), a);
        assert_eq!(merge(a.clone(), b.clone()), merge(b.clone(), a.clone()));
        let all = merge(merge(a.clone(), b.clone()), c.clone());
        assert_eq!(all, merge(a, merge(b, c)));
        assert_eq!(all, joined(&parts.concat()));
    }
}

fn bytes(table: &CallTable) -> Vec<u8> {
    let sessions: Vec<_> = table
        .sessions()
        .map(|id| {
            (
                id,
                table.parent(id),
                table.marks(id),
                table.tools(id),
                table.calls(id),
            )
        })
        .collect();
    let totals = table.sum_by(time(-900)..time(90_000), |view| Some(view.session));
    serde_json::to_vec(&(sessions, totals)).expect("serializes")
}

// Give each case its own sessions and ids so every decision is visible in one table.
fn distinct(mut line: CallLine, case: u8) -> CallLine {
    let prefix = |mut bytes: [u8; 16]| {
        bytes[0] ^= case;
        bytes
    };
    let holder = |id: SessionId| SessionId::from_bytes(prefix(*id.as_bytes()));
    let event = |id: EventId| EventId::from_bytes(prefix(*id.as_bytes()));
    line.session = holder(line.session);
    match &mut line.holds {
        Held::Model(reply) => {
            if let LineOrigin::Copied { from, .. } = &mut reply.origin {
                *from = from.map(holder);
            }
            match &mut reply.id {
                CallKey::Request { call, .. } | CallKey::RunningTotal { call, .. } => {
                    *call = LlmCallId::from_bytes(prefix(*call.as_bytes()));
                }
                CallKey::Message { message, .. } => *message = event(*message),
            }
        }
        Held::CoveredTotal(id) => *id = LlmCallId::from_bytes(prefix(*id.as_bytes())),
        Held::Parent(id) => *id = holder(*id),
        Held::Tool { id, .. } | Held::LaunchedBy(id) => *id = event(*id),
        Held::Own | Held::CopiesEnd | Held::CopiedWithoutCounts => {}
    }
    line
}

#[test]
fn a_thousand_random_orders_give_the_same_bytes() {
    use proptest::prelude::RngExt as _;
    use proptest::test_runner::{RngAlgorithm, TestRng};
    let mut rng = TestRng::deterministic_rng(RngAlgorithm::ChaCha);
    let mut lines: Vec<_> = (1_u8..)
        .zip(cases())
        .flat_map(|(i, case)| case.lines.into_iter().map(move |line| distinct(line, i)))
        .collect();
    let expected = table(&lines);
    let serialized = bytes(&expected);
    for _ in 0..1000 {
        for i in 1..lines.len() {
            lines.swap(i, rng.random_range(0..=i));
        }
        let mut lists = Vec::new();
        for l in &lines {
            let mut list = CallList::new(l.session);
            list.join([l.clone()]).expect("same session");
            let list = Arc::new(list);
            if rng.random_range(0..10) == 0 {
                lists.push(Arc::clone(&list));
            }
            lists.push(list);
        }
        let actual = count(&lists, PriceBook::built_in());
        assert_eq!(actual, expected);
        assert_eq!(bytes(&actual), serialized);
    }
}

#[test]
fn facts_iterations_remainders_and_partial_quarters_add_up() {
    let mut list = CallList::new(session(1));
    let calls = [
        (0, call(1)),
        (
            1,
            ModelCallLine {
                tokens: None,
                ..call(2)
            },
        ),
        (
            900,
            ModelCallLine {
                parts: vec![
                    (None, Tokens::from([1, 0, 0, 0, 0, 0])),
                    (
                        Some("claude-opus-5-5".parse().expect("model")),
                        Tokens::from([1, 0, 0, 0, 0, 0]),
                    ),
                ]
                .into(),
                reasoning: 1,
                ..call(3)
            },
        ),
        (
            1800,
            ModelCallLine {
                tokens: Some(Tokens::from([100_001, 0, 0, 0, 0, 0])),
                source: UsageSource::Unlisted,
                ..call(4)
            },
        ),
        (
            1801,
            ModelCallLine {
                model: None,
                source: UsageSource::Unexplained,
                ..call(5)
            },
        ),
        (
            1802,
            ModelCallLine {
                source: UsageSource::WorkedOut,
                ..call(6)
            },
        ),
    ];
    list.join(
        calls
            .into_iter()
            .map(|(at, model)| line(1, at, Held::Model(model))),
    )
    .expect("one holder");
    let facts = CallFacts::from([(call(3).id.event(), ClassId(70_000))]);
    let mut list = Arc::new(list);
    list.set_facts(&facts).expect("classes fit");
    let table = count(&[list], PriceBook::built_in());
    let range = time(1)..time(1802);
    let by_class = table.sum_by(range.clone(), |cell| Some(cell.class));
    let iterations = by_class[&ClassId(70_000)];
    assert_eq!(iterations.calls, 1);
    assert_eq!(iterations.reasoning, 1);
    assert_eq!(iterations.tokens, [2, 0, 0, 0, 0, 0]);
    assert_eq!(iterations.cost.nano_usd(), 4100);
    let rest = by_class[&ClassId(0)];
    assert_eq!((rest.calls, rest.unpriced), (1, 2));
    assert_eq!(rest.cost.nano_usd(), 10_000_100);
    assert_eq!(table.calls_in(range).count(), 5);
    assert_eq!(
        table.sum_by(time(1802)..time(1803), |_| Some(()))[&()].calls,
        1
    );
    assert!(table.sum_by(time(2)..time(500), |_| Some(())).is_empty());
}

#[test]
fn telemetry_falls_back_by_request_by_session_or_by_model() {
    let facet = |id, origin| line(2, 1, Held::Model(ModelCallLine { origin, ..call(id) }));
    let counted = table(&[
        held(1, 1),
        facet(1, LineOrigin::Telemetry),
        facet(2, LineOrigin::SessionTelemetry),
        facet(3, LineOrigin::ModelTelemetry),
        held(2, 4),
        facet(5, LineOrigin::Telemetry),
        line(
            2,
            2,
            Held::Model(ModelCallLine {
                model: None,
                origin: LineOrigin::ModelTelemetry,
                ..call(6)
            }),
        ),
    ]);
    assert_eq!(
        counted
            .calls(session(2))
            .iter()
            .map(|line| line.id)
            .collect::<Vec<_>>(),
        [call(4).id, call(5).id, call(6).id]
    );
}

#[test]
fn a_missing_subagent_parent_falls_back_to_the_launching_tool() {
    let launch = line(3, 1, Held::LaunchedBy(call(1).id.event()));
    let mut lines = vec![tool(1, false), parent(3, 2), launch, held(3, 2)];
    assert_eq!(table(&lines).parent(session(3)), Some(session(1)));
    lines.push(held(2, 1));
    assert_eq!(table(&lines).parent(session(3)), Some(session(2)));
}

#[test]
fn a_wide_reading_is_lossless_even_when_unpriced() {
    let tokens = Tokens::from([70_000, u32::MAX, 90_000, 0, 123_456, 42]);
    let reply = ModelCallLine {
        tokens: Some(tokens),
        reasoning: 99_999,
        ..call(1)
    };
    let result = table(&[line(1, 0, Held::Model(reply))]);
    let usage = result.calls(session(1))[0].sum;
    assert_eq!(usage.tokens, tokens.0.map(u64::from));
    assert_eq!(usage.reasoning, 99_999);
    assert_eq!(usage.unpriced, 1);
    assert_eq!(usage.cost, Cost(0));
}

fn version(holder: u32, at: i64, edit: impl FnOnce(&mut ModelCallLine)) -> CallLine {
    let mut reply = call(1);
    edit(&mut reply);
    line(holder, at, Held::Model(reply))
}

fn classified(record: CallLine, class: u32) -> Arc<CallList> {
    let mut list = CallList::new(record.session);
    list.join([record]).expect("one session");
    let id = list.calls[0].event;
    let mut list = Arc::new(list);
    list.set_facts(&CallFacts::from([(id, ClassId(class))]))
        .expect("one class");
    list
}

#[test]
fn linked_telemetry_supplies_the_model_and_speed_without_rewriting_the_transcript() {
    let lists = [classified(held(1, 1), 2)];
    let book = PriceBook::built_in();
    let before = count(&lists, book);
    let linked = LinkedModel {
        model: Some("claude-opus-5-5".parse().expect("a model")),
        speed: Some(scry_schema::Speed::Fast),
        service_tier: Some("priority".parse().expect("a service tier")),
    };
    let mut after = count_with_links(&lists, book, &[(ClassId(2), linked)].into());
    after.reuse(&before);
    let calls = after.calls(session(1));
    assert_eq!(
        calls[0].cell.model.as_ref().expect("model").as_str(),
        "claude-opus-5-5"
    );
    assert_eq!(calls[0].call_model, calls[0].cell.model.as_ref());
    assert_ne!(calls[0].cell.model, before.calls(session(1))[0].cell.model);
    assert_eq!(calls[0].cell.speed, Some(scry_schema::Speed::Fast));
    assert_eq!(
        calls[0].cell.service_tier.as_ref().expect("tier").as_str(),
        "priority"
    );
    assert_eq!(before.calls(session(1))[0].cell.speed, None);
    assert_eq!(calls[0].sum.tokens, before.calls(session(1))[0].sum.tokens);
}

#[test]
fn a_refresh_replaces_only_changed_lists_and_reuses_other_sessions() {
    let mut lists = [classified(held(1, 1), 8), classified(held(2, 2), 6)];
    let book = PriceBook::built_in();
    let original = lists.clone();
    let before = count(&lists, book);
    let facts = CallFacts::from([
        (call(1).id.event(), ClassId(3)),
        (call(2).id.event(), ClassId(6)),
    ]);
    for list in &mut lists {
        list.set_facts(&facts).expect("classes fit");
    }
    assert!(!Arc::ptr_eq(&original[0], &lists[0]));
    assert!(Arc::ptr_eq(&original[1], &lists[1]));
    let mut after = count(&lists, book);
    after.reuse(&before);
    assert_eq!(before.calls(session(1))[0].cell.class, ClassId(8));
    assert_eq!(after.calls(session(1))[0].cell.class, ClassId(3));
    assert!(std::ptr::eq(
        before.calls(session(2))[0].cell,
        after.calls(session(2))[0].cell,
    ));
    lists[0].set_facts(&CallFacts::new()).expect("withdrawal");
    assert_eq!(
        count(&lists, book).calls(session(1))[0].cell.class,
        ClassId(0)
    );
}

#[test]
fn the_owner_and_the_fullest_reply_can_each_supply_the_class() {
    for (owner, fork, expected, disagree) in
        [(5, 0, 5, 0), (0, 6, 6, 0), (9, 6, 9, 1), (6, 6, 6, 0)]
    {
        let partial = version(1, 0, |r| r.is_finished = false);
        let full = version(2, 1, |r| {
            r.origin = copy(1);
            r.tokens = Some(Tokens::from([100, 0, 0, 0, 0, 0]));
        });
        let lists = [classified(full, fork), classified(partial, owner)];
        let table = count(&lists, PriceBook::built_in());
        let calls = table.calls(session(1));
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].cell.class, ClassId(expected));
        assert_eq!(calls[0].sum.tokens[0], 100);
        assert_eq!(table.marks(session(1)).expect("owner").disagree, disagree);
        assert_eq!(table.calls(session(2)), []);
    }
}

proptest::proptest! {
    #[test]
    fn class_joins_are_order_independent(classes in proptest::array::uniform3(0u32..5)) {
        let [a,b,c] = classes.map(|id| classified(held(1, 1), id));
        let merge = |mut left: Arc<CallList>, right: &Arc<CallList>| {
            Arc::make_mut(&mut left).merge((**right).clone()).expect("same session");
            left
        };
        let mut merged = merge(merge(Arc::clone(&a), &b), &c);
        assert_eq!(merged, merge(c, &merge(b, &a)));
        assert_eq!(merged, merge(Arc::clone(&merged), &merged));
        Arc::make_mut(&mut merged).join([held(1, 1)]).expect("late reread");
        assert_eq!(merged.calls.len(), 1);
        let best = classes.into_iter().max().expect("three observations");
        let conflict = classes.iter().any(|&n| n != 0 && n != best);
        let single = count(std::slice::from_ref(&merged), PriceBook::built_in());
        assert_eq!(single.calls(session(1))[0].cell.class, ClassId(best));
        assert_eq!(single.marks(session(1)).expect("holder").disagree, u64::from(conflict));
        let late = version(1, 1, |r| r.tokens = Some(Tokens::from([100, 1, 200, 40, 100, 0])));
        let reread = Arc::new(joined(&[late, held(1, 2)]));
        let counted = count(&[merged, reread], PriceBook::built_in());
        let calls = counted.calls(session(1));
        assert_eq!(calls.len(), 2);
        let reply = calls.iter().find(|c| c.id == call(1).id).expect("classified");
        assert_eq!(reply.cell.class, ClassId(best));
        assert_eq!(reply.sum.tokens[0], 100);
        assert_eq!(calls.iter().find(|c| c.id == call(2).id).expect("new").cell.class, ClassId(0));
        assert_eq!(counted.marks(session(1)).expect("owner").disagree, u64::from(conflict));
    }
}

#[test]
fn separate_messages_with_the_same_request_keep_their_classes() {
    let other = version(1, 10, |r| {
        r.id = CallKey::Request {
            call: LlmCallId::from_bytes(*r.id.event().as_bytes()),
            message: 2,
        };
    });
    let lists = [classified(held(1, 1), 5), classified(other, 9)];
    let table = count(&lists, PriceBook::built_in());
    let calls = table.calls(session(1));
    assert_eq!(
        calls.iter().map(|c| c.cell.class).collect::<Vec<_>>(),
        [ClassId(5), ClassId(9)]
    );
    assert_eq!(table.marks(session(1)).expect("holder").disagree, 0);
}

#[test]
fn a_repeated_total_keeps_billing_from_a_later_reading() {
    let reading = |holder, offset| {
        version(holder, 0, |r| {
            r.id = CallKey::RunningTotal {
                call: LlmCallId::from_bytes(*r.id.event().as_bytes()),
                offset,
            };
        })
    };
    let lists = [classified(reading(1, 10), 0), classified(reading(2, 20), 7)];
    let result = count(&lists, PriceBook::built_in());
    assert_eq!(result.calls(session(1))[0].cell.class, ClassId(7));
    assert_eq!(result.calls(session(2)), []);
}

#[test]
fn a_request_facet_can_supply_the_class_without_supplying_usage() {
    let facet = version(2, 0, |r| {
        r.origin = LineOrigin::Telemetry;
        r.tokens = None;
    });
    let other = version(3, 0, |r| {
        r.model = Some("claude-opus-5-5".parse().expect("model"));
    });
    let lists = [
        classified(held(1, 1), 0),
        classified(facet, 4),
        classified(other, 0),
    ];
    let result = count(&lists, PriceBook::built_in());
    assert_eq!(result.calls(session(1))[0].cell.class, ClassId(4));
    assert_eq!(result.calls(session(1))[0].sum.tokens[0], 10);
    assert_eq!(result.calls(session(2)), []);
    assert_eq!(result.calls(session(3))[0].cell.class, ClassId(0));
}

#[test]
fn a_seeded_request_prefers_a_copy_that_names_it_over_an_unrelated_message() {
    let request = |message| CallKey::Request {
        call: LlmCallId::from_bytes(*call(1).id.event().as_bytes()),
        message,
    };
    let seeded = version(1, 0, |r| r.id = request(0));
    let fork = version(2, 0, |r| {
        r.id = request(9);
        r.origin = copy(1);
    });
    let counted = table(&[seeded, fork, held(3, 1)]);
    assert_eq!(counted.calls(session(3)).len(), 1);
    assert_eq!(counted.calls(session(2)), []);
}

#[test]
fn the_original_line_beats_a_guess_from_the_parent() {
    // Two gateway calls have the same message id. The copy kept the second line id.
    let result = table(&[
        message(1, 10, LineOrigin::Own),
        message(2, 20, LineOrigin::Own),
        message(3, 20, copy(1)),
        parent(3, 1),
        tool(2, false),
        tool(3, true),
    ]);
    assert_eq!(result.tools(session(3)), 0);
}

#[test]
fn an_ambiguous_launch_id_does_not_attach_an_orphan_to_a_stranger() {
    let result = table(&[
        tool(1, false),
        tool(2, false),
        parent(3, 4),
        line(3, 0, Held::LaunchedBy(call(1).id.event())),
    ]);
    assert_eq!(result.parent(session(3)), None);
}

#[test]
fn tied_final_versions_keep_the_full_reasoning_count() {
    let result = table(&[
        version(1, 0, |r| r.reasoning = 45),
        version(2, 0, |r| r.reasoning = 10),
    ]);
    assert_eq!(result.calls(session(1))[0].sum.reasoning, 45);
}

#[test]
fn a_repeated_total_does_not_swallow_an_unrelated_request() {
    let reading = version(1, 1, |r| {
        r.id = CallKey::RunningTotal {
            call: LlmCallId::from_bytes(*r.id.event().as_bytes()),
            offset: 42,
        }
    });
    let counted = table(&[reading, held(2, 1)]);
    assert_eq!(counted.calls(session(2)).len(), 1);
}

#[test]
fn forks_agree_on_both_original_lines_after_deletion() {
    let result = table(&[
        message(2, 1, copy(1)),
        message(2, 2, copy(1)),
        message(3, 1, copy(1)),
        message(3, 2, copy(1)),
        line(3, 0, Held::Own),
        line(2, 1, Held::Own),
    ]);
    assert_eq!(result.calls(session(3)).len(), 2);
    assert_eq!(result.calls(session(2)), []);
}

#[test]
fn two_distinct_lines_in_one_fork_survive_deletion() {
    let result = table(&[message(2, 1, copy(1)), message(2, 2, copy(1))]);
    assert_eq!(result.calls(session(2)).len(), 2);
}

#[test]
fn a_retimed_tool_only_needs_its_latest_own_time() {
    let mut lines = vec![tool(1, false), tool(1, true), line(1, 1, Held::CopiesEnd)];
    for copied in [false, true] {
        lines.push(CallLine {
            at: time(2),
            ..tool(1, copied)
        });
    }
    let list = joined(&lines);
    assert_eq!(list.tools.len(), 1);
    assert_eq!(list.copied_tools.len(), 0);
    lines.extend([tool(2, false), parent(1, 2)]);
    assert_eq!(table(&lines).tools(session(1)), 1);
}

#[test]
fn compare_iteration_counts_even_when_top_level_usage_is_missing() {
    let iterations = |holder, at, input| {
        version(holder, at, |r| {
            r.parts = vec![
                (None, Tokens::from([input, 0, 0, 0, 0, 0])),
                (None, Tokens::default()),
            ]
            .into();
            r.tokens = None;
        })
    };
    let result = table(&[iterations(1, 0, 100), iterations(2, 1, 20)]);
    assert_eq!(result.calls(session(1))[0].sum.tokens[0], 100);
}

#[test]
fn conflicting_speeds_flag_a_price_disagreement() {
    let fast = version(2, 1, |r| {
        r.speed = Some(scry_schema::Speed::Fast);
        r.origin = copy(1);
    });
    assert_eq!(
        table(&[held(1, 1), fast])
            .marks(session(1))
            .expect("holder")
            .disagree,
        1
    );
}

#[test]
fn a_late_directive_excludes_inherited_prompts_from_the_forks_age() {
    let mut lines = vec![
        held(1, 1),
        held(2, 1),
        line(1, 1, Held::Own),
        line(1, 5, Held::Own),
        line(2, 4, Held::Own),
        line(2, 2, Held::CopiesEnd),
        line(1, 2, Held::CopiesEnd),
    ];
    let result = table(&lines);
    assert_eq!(result.calls(session(2)).len(), 1);
    lines.reverse();
    assert_eq!(result, table(&lines));
}

#[test]
fn a_missing_middle_fork_and_a_late_parent_preserve_each_origin() {
    let mut history = vec![
        inherited(3, 2, 1),
        inherited(3, 2, 2),
        parent(3, 2),
        held(1, 1),
        line(3, 2, Held::Own),
        line(4, 2, Held::Own),
        inherited(4, 2, 2),
        parent(4, 2),
    ];
    let missing = table(&history);
    assert_eq!(missing.calls(session(1)).len(), 1);
    assert_eq!(missing.marks(session(3)).expect("fork").owner_uncertain, 1);
    history.extend([inherited(2, 1, 1), held(2, 2), parent(2, 1)]);
    let complete = table(&history);
    assert_eq!(complete.calls(session(2)).len(), 1);
    assert_eq!(complete.calls(session(3)), []);
    assert_eq!(complete.calls(session(4)), []);
}

#[test]
fn a_message_with_no_request_cannot_suppress_a_request_facet() {
    let result = table(&[
        message(1, 1, LineOrigin::Own),
        version(2, 1, |r| r.origin = LineOrigin::Telemetry),
    ]);
    assert_eq!(result.calls(session(2)).len(), 1);
}

proptest::proptest! {
    #[test]
    fn splitting_versions_at_any_record_preserves_the_count(
        records in proptest::collection::vec((0u8..12, 0u32..4, proptest::num::u32::ANY, 0usize..5), 0..50)
    ) {
        let mut batches: [Vec<_>; 5] = std::array::from_fn(|_| Vec::new());
        let mut all = Vec::new();
        for (kind, id, n, batch) in records {
            let mut reply = call(id);
            reply.reasoning = n;
            reply.tokens = Some(Tokens::from([0,n,0,0,n,0]));
            reply.is_finished = n % 3 == 0;
            reply.origin = match kind {
                2 => copy(5),
                3 => LineOrigin::Telemetry,
                _ => LineOrigin::Own,
            };
            let holds = match kind {
                4 => Held::LaunchedBy(reply.id.event()),
                5 => Held::CopiedWithoutCounts,
                6 => Held::CopiesEnd,
                7 => Held::Parent(session(id)),
                8 => Held::Tool { id: reply.id.event(), is_copied: n % 2 == 0 },
                9 => Held::Own,
                _ => Held::Model(reply),
            };
            let record = line(1,i64::from(n),holds);
            batches[batch].push(record.clone());
            all.push(record);
        }
        let mut lists = batches.map(|batch| Arc::new(joined(&batch))).to_vec();
        lists.reverse();
        lists.extend_from_within(..);
        let book = PriceBook::built_in();
        let expected = count(&[Arc::new(joined(&all))],book);
        assert_eq!(count(&lists,book), expected);
        let mut merged = CallList::new(session(1));
        for part in lists {
            merged.merge((*part).clone()).expect("same holder");
        }
        assert_eq!(merged, joined(&all));
    }
}

#[test]
fn local_hours_days_models_projects_and_sessions_keep_exact_money() {
    fn check(sums: impl Iterator<Item = Sum>, expected: Sum) {
        let mut total = Sum::default();
        for sum in sums {
            total.cost += sum.cost;
            total.calls += sum.calls;
        }
        assert_eq!((total.calls, total.cost), (expected.calls, expected.cost));
    }
    let midnight = "2026-11-01T00:00:00Z"
        .parse::<DateTime<Utc>>()
        .expect("UTC");
    let override_price = PriceEntry {
        model: "claude-haiku-5-5".into(),
        kind: PriceKind::Change,
        row: PriceRow::Rate(CatalogPrice {
            effective_from: midnight.date_naive(),
            nano_usd_per_mtok: 1,
            bucket: TokenBucket::InputUncached,
            speed: PriceSpeed::Standard,
            region: "".into(),
            service_tier: "".into(),
            prompt_tier: PromptTier::Base,
        }),
    };
    let book = PriceBook::built_in().with([override_price]);
    let mut facts = CallFacts::new();
    let mut lists = Vec::new();
    for n in 0..300 {
        let mut reply = call(n);
        reply.tokens = Some(Tokens::from([1, 0, 0, 0, 0, 0]));
        reply.reasoning = 0;
        if n % 3 == 2 {
            reply.model = Some("claude-opus-5-5".parse().expect("model"));
        }
        facts.insert(reply.id.event(), ClassId(n % 5));
        let mut list = CallList::new(session(n % 7));
        list.join([CallLine {
            session: session(n % 7),
            at: midnight + chrono::TimeDelta::minutes(i64::from(n) * 5 - 5),
            holds: Held::Model(reply),
        }])
        .expect("holder");
        lists.push(Arc::new(list));
    }
    for list in &mut lists {
        list.set_facts(&facts).expect("classes fit");
    }
    let table = count(&lists, &book);
    let range =
        midnight - chrono::TimeDelta::minutes(6)..midnight + chrono::TimeDelta::minutes(1491);
    let whole = table.sum_by(range.clone(), |_| Some(()))[&()];
    assert_eq!(whole.cost, Cost(100_000_000 + 199 + 100 * 4_000_000_000));

    let project = |c: &CellView| Some(c.session.as_bytes()[15] % 3);
    check(table.sum_by(range.clone(), project).into_values(), whole);
    check(
        table
            .sum_by(range.clone(), |c| Some(c.session))
            .into_values(),
        whole,
    );
    check(
        table
            .sum_by(range.clone(), |c| c.model.clone())
            .into_values(),
        whole,
    );
    check(
        table.sum_by(range.clone(), |c| Some(c.class)).into_values(),
        whole,
    );
    // At 06:00 UTC New York repeats 01:00. Keep both hours even if their labels agree.
    let transition = midnight.timestamp() / 900 + 24;
    for offset in -48..=56 {
        for width in [4, 96] {
            let local = |q: i64| (q + offset - i64::from(q >= transition) * 4).div_euclid(width);
            let mut expected = std::collections::BTreeMap::<_, Cost>::new();
            for line in table.calls_in(range.clone()) {
                *expected
                    .entry(local(line.at.timestamp() / 900))
                    .or_default() += line.sum.cost;
            }
            let groups = table.sum_by(range.clone(), |c| Some(local(c.quarter)));
            assert_eq!(
                groups
                    .iter()
                    .map(|(&k, s)| (k, s.cost))
                    .collect::<std::collections::BTreeMap<_, _>>(),
                expected
            );
            check(groups.into_values(), whole);
        }
    }
}

#[test]
fn inherited_totals_count_only_while_their_response_is_missing() {
    let call = LlmCallId::from_bytes(*call(1).id.event().as_bytes());
    let copied = version(2, 2, |r| {
        r.id = CallKey::RunningTotal { call, offset: 1 };
        r.origin = copy(1);
    });
    let own = version(1, 1, |r| {
        r.id = CallKey::RunningTotal {
            call,
            offset: 1 << 32,
        }
    });
    assert_eq!(
        table(&[own.clone(), copied.clone()]).calls(session(1))[0].at,
        time(1)
    );
    let covered = line(1, 1, Held::CoveredTotal(call));
    let complete = table(&[covered.clone(), held(1, 2), own]);
    assert_eq!(complete.calls(session(1)).len(), 1);
    let result = table(&[covered, held(1, 2), copied.clone()]);
    assert_eq!(result.calls(session(2)), []);
    assert_eq!(table(&[copied]).calls(session(2)).len(), 1);
}

#[test]
fn after_deletion_a_shorter_copied_file_cannot_claim_an_older_forks_total() {
    let inherited = |holder, offset| {
        version(holder, 0, |r| {
            r.origin = copy(1);
            r.id = CallKey::RunningTotal {
                call: LlmCallId::from_bytes(*r.id.event().as_bytes()),
                offset,
            };
        })
    };
    let result = table(&[
        inherited(2, 80),
        inherited(3, 40),
        line(2, 1, Held::Own),
        line(3, 2, Held::Own),
    ]);
    assert_eq!(result.calls(session(2)).len(), 1);
    assert_eq!(result.calls(session(3)), []);
}

#[test]
fn a_fork_can_be_the_only_holder_of_a_response_another_fork_copied_as_a_total() {
    let total = LlmCallId::from_bytes(*call(2).id.event().as_bytes());
    let response = version(2, 2, |r| r.origin = copy(1));
    let inherited = version(3, 3, |r| {
        r.origin = copy(1);
        r.id = CallKey::RunningTotal {
            call: total,
            offset: 42,
        };
    });
    let result = table(&[response, line(2, 2, Held::CoveredTotal(total)), inherited]);
    assert_eq!(result.calls(session(2)).len(), 1);
    assert_eq!(result.calls(session(3)), []);
}

#[test]
fn unrelated_responses_without_message_ids_keep_their_models() {
    let response = |holder, origin, model: &str| {
        version(holder, 1, |r| {
            r.id = CallKey::Request {
                call: LlmCallId::from_bytes(*r.id.event().as_bytes()),
                message: 0,
            };
            r.origin = origin;
            r.model = Some(model.parse().expect("a model"));
        })
    };
    let own = response(1, LineOrigin::Own, "model-a");
    for other in [
        response(1, LineOrigin::Own, "model-b"),
        response(2, copy(3), "model-b"),
    ] {
        let result = table(&[own.clone(), other]);
        assert_eq!(
            result
                .sessions()
                .map(|s| result.calls(s).len())
                .sum::<usize>(),
            2
        );
    }
}

#[test]
fn a_response_copied_without_its_turn_keeps_its_original_model() {
    let response = |holder, origin, missing| {
        version(holder, 1, |v| {
            if let CallKey::Request { message, .. } = &mut v.id {
                *message = 0;
            }
            v.origin = origin;
            if missing {
                v.model = None;
            }
        })
    };
    let own = response(1, LineOrigin::Own, false);
    for repeat in [
        response(2, copy(1), true),
        response(1, LineOrigin::Own, true),
    ] {
        let result = table(&[own.clone(), repeat]);
        assert_eq!(result.calls(session(1)).len(), 1);
        assert!(result.calls(session(1))[0].cell.model.is_some());
        assert_eq!(result.calls(session(2)), []);
    }
}

#[test]
fn a_retimed_response_copied_under_a_different_turn_uses_the_originals_model() {
    let response = |holder, origin, model: &str| {
        version(holder, i64::from(holder), |v| {
            if let CallKey::Request { message, .. } = &mut v.id {
                *message = 0;
            }
            v.origin = origin;
            v.model = Some(model.parse().expect("a model"));
        })
    };
    let own = response(1, LineOrigin::Own, "original");
    let copied = response(
        2,
        LineOrigin::Copied {
            from: Some(session(1)),
            has_new_time: true,
        },
        "later",
    );
    let expected = table(std::slice::from_ref(&own));
    let result = table(&[own, copied]);
    assert_eq!(result.calls(session(1)), expected.calls(session(1)));
    assert_eq!(result.calls(session(2)), []);
}

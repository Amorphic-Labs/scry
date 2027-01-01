//! Compare the same tailers and conversation readers before and after choosing
//! the first row of each id. A call the readers omit is absent from both counts.

use scry_count::{CallKey, CallLine, CallList, Held, LineOrigin, ModelCallLine, PriceBook, count};
use scry_schema::{LlmCallId, MessageRole, TokenBuckets};

use super::*;

fn buckets(tokens: TokenBuckets) -> scry_count::Tokens {
    scry_count::Tokens(
        [
            tokens.input_uncached,
            tokens.cache_read,
            tokens.cache_write_5m,
            tokens.cache_write_1h,
            tokens.output,
            None,
        ]
        .map(|n| u32::try_from(n.unwrap_or_default()).expect("bounded counts")),
    )
}

pub(super) fn from_rows(import: &Import) -> BTreeMap<SessionId, Totals> {
    let readers = normalizers();
    let mut lines = BTreeMap::<_, Vec<_>>::new();
    for record in &import.records {
        let rows = test_util::rows(&readers, &record.readable());
        for row in &rows {
            let at = row.header().ts;
            let (session, holds) = match row {
                CoreRow::Session(s) => {
                    let Some(parent) = s.parent_session_id else {
                        continue;
                    };
                    (
                        SessionId::from_bytes(*s.header.event_id.as_bytes()),
                        Held::Parent(parent),
                    )
                }
                CoreRow::Turn(t) => (t.step.session_id, Held::Own),
                CoreRow::Message(m)
                    if m.role == MessageRole::User
                        && m.is_injected == Some(true)
                        && m.claude_code_is_sidechain == Some(true) =>
                {
                    (m.session_id, Held::CopiesEnd)
                }
                CoreRow::LlmCall(c) => {
                    let id = LlmCallId::from_bytes(*c.header.event_id.as_bytes());
                    let mut parts = Vec::new();
                    let mut is_finished = c.step.end_time.is_some();
                    for other in &rows {
                        match other {
                            CoreRow::ClaudeCodeLlmCallEnd(e)
                                if e.header.event_id == c.header.event_id =>
                            {
                                is_finished = true;
                            }
                            CoreRow::ClaudeCodeLlmCallIteration(i) if i.parent_event_id == id => {
                                parts.push((i.model.clone(), buckets(i.tokens)));
                            }
                            _ => {}
                        }
                    }
                    let source = c
                        .header
                        .attributes
                        .get(USAGE_SOURCE_ATTRIBUTE)
                        .map_or(UsageSource::Recorded, |s| s.parse().expect("usage source"));
                    (
                        c.step.session_id,
                        Held::Model(ModelCallLine {
                            id: if c.request_id.as_str().starts_with("token_count:") {
                                CallKey::RunningTotal {
                                    call: id,
                                    offset: c.source_offset.expect("rollout offset"),
                                }
                            } else {
                                CallKey::Request {
                                    call: id,
                                    message: 0,
                                }
                            },
                            model: c
                                .served_model
                                .as_ref()
                                .or(c.requested_model.as_ref())
                                .cloned(),
                            tokens: Some(buckets(c.tokens)),
                            parts: parts.into(),
                            reasoning: u32::try_from(c.output_reasoning.unwrap_or_default())
                                .expect("bounded"),
                            is_finished,
                            origin: LineOrigin::Own,
                            source,
                            speed: c.speed.or(c.requested_speed),
                            service_tier: c.service_tier.clone(),
                            region: c.claude_code_inference_geo.clone(),
                        }),
                    )
                }
                _ => continue,
            };
            lines
                .entry(session)
                .or_default()
                .push(CallLine { session, at, holds });
        }
    }
    let lists: Vec<_> = lines
        .into_iter()
        .map(|(session, lines)| {
            let mut list = CallList::new(session);
            list.join(lines).expect("one session");
            Arc::new(list)
        })
        .collect();
    let table = count(&lists, PriceBook::built_in());
    totals(&table)
}

fn totals(table: &scry_count::CallTable) -> BTreeMap<SessionId, Totals> {
    table
        .sum_by(
            DateTime::UNIX_EPOCH..DateTime::<chrono::Utc>::MAX_UTC,
            |cell| Some(cell.session),
        )
        .into_iter()
        .map(|(session, sum)| {
            let [
                input_uncached,
                cache_read,
                cache_write_5m,
                cache_write_1h,
                output,
                unknown,
            ] = sum.tokens;
            assert_eq!(unknown, 0);
            (
                session,
                Totals {
                    calls: sum.calls,
                    tokens: Tokens {
                        input_uncached,
                        cache_read,
                        cache_write_5m,
                        cache_write_1h,
                        output,
                    },
                    reasoning: sum.reasoning,
                    cost_nano_usd: sum.cost.nano_usd().try_into().expect("small cost"),
                },
            )
        })
        .collect()
}

#[tokio::test]
#[expect(
    clippy::print_stdout,
    reason = "show which histories change with the ownership rule"
)]
async fn the_lists_match_the_invented_sessions() {
    for harness in HarnessName::ALL {
        let single = Trouble::of(harness).iter().map(std::slice::from_ref);
        let combined = MISCOUNTED
            .iter()
            .filter(|m| m.harness == harness && m.troubles.len() > 1)
            .map(|m| m.troubles);
        for troubles in single.chain(combined).chain([&[][..]]) {
            let mut today_right = 0;
            let mut lists_right = 0;
            let mut changed = 0;
            for seed in 0..3 {
                let history = History::invent(harness, troubles, seed);
                let expected = expected(harness, &history);
                for reversed in [false, true] {
                    // One file at a time, since a folder lists files written together in any order.
                    let mut files: Vec<_> = history.files.iter().collect();
                    if reversed {
                        files.reverse();
                    }
                    let mut import = Import::new();
                    for file in files {
                        import.write(harness, &file.path, &file.bytes);
                        import.read().await;
                    }
                    let today = import.totals();
                    let lists = from_rows(&import);
                    today_right += usize::from(today == expected);
                    lists_right += usize::from(lists == expected);
                    changed += usize::from(lists != today);
                    let case =
                        format!("{harness:?} {troubles:?}, seed {seed}, reversed {reversed}");
                    // A missing reader output cannot be recovered from its normalized rows.
                    // With no identifying mark, an interactive fork can also win a tie by id.
                    let still_wrong = matches!(
                        (harness, troubles),
                        (
                            HarnessName::ClaudeCode,
                            [Trouble::InteractiveForkWithoutRequester]
                                | [Trouble::PlaceholderOutput, Trouble::ClockStepInHeadlessRun]
                        ) | (
                            HarnessName::Codex,
                            [Trouble::UnmarkedFork]
                                | [
                                    Trouble::OlderRelease | Trouble::MissingUsageRecords,
                                    Trouble::Fork,
                                    Trouble::ClockStep
                                ]
                        )
                    );
                    if troubles == [Trouble::InteractiveForkWithoutRequester] {
                        // Nothing marks the copies, so which file is read first decides whether
                        // today's rows are right, and only the sum is sure.
                        let all = |sessions: &BTreeMap<_, Totals>| {
                            sessions
                                .values()
                                .fold(Totals::default(), |mut sum, totals| {
                                    sum += *totals;
                                    sum
                                })
                        };
                        assert_eq!(all(&lists), all(&expected), "{case}");
                    } else if !still_wrong || today == expected {
                        assert_eq!(lists, expected, "{case}");
                    } else {
                        assert_eq!(lists, today, "{case}");
                    }
                }
            }
            println!(
                "{harness:?} {troubles:?} correct today {today_right}, correct from lists {lists_right}, changed {changed}"
            );
        }
    }
}

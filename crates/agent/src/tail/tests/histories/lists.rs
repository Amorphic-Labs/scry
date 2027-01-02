//! Feed the same records to the call readers as to the conversation readers.
use super::*;
use scry_count::{CallKey, CallLine, CallList, CallTable, PriceBook, count};

mod readings;

pub(super) fn read(raw: &RawRecord) -> Vec<CallLine> {
    let mut streams = ClaudeCode::default()
        .call_streams()
        .iter()
        .chain(Codex::default().call_streams());
    let stream = streams
        .find(|s| s.stream == raw.stream.as_str())
        .expect("file stream");
    (stream.read)(raw).unwrap_or_default()
}

fn table(records: &[RawRecord]) -> CallTable {
    listed(records, |_, _| {})
}

fn listed(records: &[RawRecord], mut observe: impl FnMut(&RawRecord, CallKey)) -> CallTable {
    let mut lines = BTreeMap::<_, Vec<_>>::new();
    for record in records {
        let record = record.readable();
        for line in read(&record) {
            if let scry_count::Held::Model(call) = &line.holds {
                observe(&record, call.id);
            }
            lines.entry(line.session).or_default().push(line);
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
    count(&lists, PriceBook::built_in())
}

pub(super) fn from_records(import: &Import) -> BTreeMap<SessionId, Totals> {
    totals(&table(&import.records))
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
                    let current = table(&import.records);
                    let lists = totals(&current);
                    today_right += usize::from(today == expected);
                    lists_right += usize::from(lists == expected);
                    changed += usize::from(lists != today);
                    let case =
                        format!("{harness:?} {troubles:?}, seed {seed}, reversed {reversed}");
                    check_totals(
                        &current,
                        &lists,
                        expected.clone(),
                        (troubles == [Trouble::InteractiveForkWithoutRequester])
                            .then(|| session_id(harness, &history.calls[0].session)),
                        &case,
                    );
                }
            }
            println!(
                "{harness:?} {troubles:?} correct today {today_right}, correct from lists {lists_right}, changed {changed}"
            );
        }
    }
}

// Keep the native names only in the test. A call list stores just their derived ids.
pub(super) fn damaged(import: &Import) -> Vec<CountedCall> {
    let mut names = HashMap::new();
    let table = listed(&import.records, |record, key| {
        let RawSignal::Log(log) = &record.signal else {
            unreachable!()
        };
        let body: serde_json::Value = serde_json::from_str(&log.body).expect("a whole line");
        let name = match key {
            CallKey::RunningTotal { .. } => record
                .resource
                .get("codex.counted_response")
                .cloned()
                .or_else(|| {
                    body.pointer("/payload/info/total_token_usage/total_tokens")
                        .and_then(|value| {
                            let text = value.to_string();
                            let mut number = serde_json::Deserializer::from_str(&text);
                            Some(scry_pipeline::token_count(&mut number).ok()??.to_string())
                        })
                }),
            CallKey::Request { .. } | CallKey::Message { .. } => {
                ["/requestId", "/message/id", "/payload/response_id", "/uuid"]
                    .into_iter()
                    .find_map(|path| body.pointer(path)?.as_str().map(str::to_owned))
            }
        };
        if let Some(id) = name.and_then(|name| name.parse::<NativeId>().ok()) {
            names.insert(key.event(), id);
        }
    });
    let mut requests = BTreeMap::new();
    for session in table.sessions() {
        for line in table.calls(session) {
            let Some(id) = names.get(&line.id.event()) else {
                continue;
            };
            let call = requests
                .entry((session, line.id))
                .or_insert_with(|| CountedCall {
                    is_call: false,
                    id: id.clone(),
                    session,
                    tokens: Tokens::default(),
                    reasoning: 0,
                    cost_nano_usd: 0,
                });
            call.is_call |= line.sum.calls > 0;
            call.reasoning += line.sum.reasoning;
            let [
                input_uncached,
                cache_read,
                cache_write_5m,
                cache_write_1h,
                output,
                _,
            ] = line.sum.tokens;
            call.tokens += Tokens {
                input_uncached,
                cache_read,
                cache_write_5m,
                cache_write_1h,
                output,
            };
        }
    }
    requests.into_values().collect()
}

pub(super) fn check_recording(
    harness: HarnessName,
    scenario: &Path,
    records: &[RawRecord],
    counted: &CountedFiles,
) {
    let mut expected = BTreeMap::new();
    for call in &counted.calls {
        let total = expected
            .entry(session_id(harness, &call.session))
            .or_insert_with(Totals::default);
        total.calls += 1;
        total.tokens += call.tokens;
        total.reasoning += call.reasoning;
    }
    for balance in &counted.unlisted {
        expected
            .entry(session_id(harness, &balance.session))
            .or_default()
            .tokens += balance.tokens;
    }
    let actual = table(records);
    let unmarked = ["2.1.302", "2.1.310", "2.1.316", "2.1.319", "2.1.325"]
        .iter()
        .any(|version| scenario.ends_with(Path::new(version).join("fork")));
    // Recordings provide usage but no independent price for it.
    let mut usage = totals(&actual);
    for amount in usage.values_mut() {
        amount.cost_nano_usd = 0;
    }
    let original = unmarked.then(|| {
        // In a scripted fork the first request is the only one shared.
        let first = counted
            .calls
            .iter()
            .min_by_key(|call| call.at)
            .expect("the original");
        session_id(harness, &first.session)
    });
    check_totals(
        &actual,
        &usage,
        expected,
        original,
        &scenario.display().to_string(),
    );
}

fn check_totals(
    table: &CallTable,
    lists: &BTreeMap<SessionId, Totals>,
    mut expected: BTreeMap<SessionId, Totals>,
    unmarked: Option<SessionId>,
    case: &str,
) {
    if let Some(original) = unmarked {
        // These forks kept the same request, message, line id and time in
        // both sessions, with no requester or fork marker to name the writer.
        let all = |sessions: &BTreeMap<_, Totals>| {
            sessions
                .values()
                .copied()
                .fold(Totals::default(), |mut sum, totals| {
                    sum += totals;
                    sum
                })
        };
        assert_eq!(all(lists), all(&expected), "{case}");
        // All the original's requests are shared. Only those tied requests
        // go to the smaller session id. The fork's new replies stay its own.
        let owner = *expected.keys().next().expect("two holders");
        let shared = expected.remove(&original).expect("the original");
        *expected.entry(owner).or_default() += shared;
        assert_eq!(lists, &expected, "{case}");
        assert_eq!(
            table.marks(owner).expect("the owner").owner_uncertain,
            shared.calls,
            "{case}"
        );
        assert!(
            table
                .sessions()
                .any(|s| table.marks(s).is_some_and(|m| m.owner_uncertain > 0)),
            "{case}"
        );
    } else {
        assert_eq!(lists, &expected, "{case}");
    }
}

#[tokio::test]
async fn storage_keeps_versions_and_ordered_iterations_across_retries() {
    let readers: Vec<_> = harnesses()
        .iter()
        .flat_map(|h| h.storage_normalizers())
        .filter(|n| n.reads_whole_stream())
        .collect();
    let mut parts = 0;
    let mut totals = 0;
    for (name, trouble) in [
        (HarnessName::ClaudeCode, Trouble::Advisor),
        (HarnessName::ClaudeCode, Trouble::Fork),
        (HarnessName::Codex, Trouble::OlderRelease),
        (HarnessName::Codex, Trouble::Fork),
    ] {
        let history = History::invent(name, &[trouble], 0);
        let mut import = Import::new();
        import.write_history(name, &history);
        import.read().await;
        for raw in import.records {
            let raw = raw.readable();
            let rows = test_util::rows(&readers, &raw);
            let mut retry = raw.clone().into_owned();
            retry.block += 1;
            let ids =
                |rows: &[CoreRow]| rows.iter().map(|r| r.header().event_id).collect::<Vec<_>>();
            let events = ids(&rows);
            assert_eq!(events, ids(&test_util::rows(&readers, &retry)));
            // The same reply at the same offset can be corrected independently
            // in each file. Both original positions must survive storage.
            if rows
                .iter()
                .any(|row| row.header().attributes.contains_key("scry.call_file"))
            {
                let RawSignal::Log(log) = &mut retry.signal else {
                    unreachable!()
                };
                log.attributes
                    .insert(envelope::FILE_ID.into(), "other".into());
                assert_ne!(events, ids(&test_util::rows(&readers, &retry)));
            }
            assert_eq!(events.iter().collect::<HashSet<_>>().len(), rows.len());
            let observations: Vec<_> = rows
                .iter()
                .map(|row| {
                    let CoreRow::CallCopy(copy) = row else {
                        panic!("only copies")
                    };
                    copy.as_ref()
                })
                .collect();
            let lines = read(&raw);
            let bases: Vec<_> = observations.iter().filter(|row| row.part == 0).collect();
            assert_eq!(bases.len(), lines.len());
            for (row, line) in bases.into_iter().zip(lines) {
                assert_eq!(row.source_id, row.header.event_id);
                assert_eq!(row.session_id, line.session);
                assert_eq!(row.header.ts, line.at);
                let scry_count::Held::Model(call) = line.holds else {
                    continue;
                };
                assert_eq!(row.call_id, Some(call.id.event()));
                if let Some((file, offset)) = call.position {
                    assert_eq!(row.header.attributes["scry.call_file"], file.to_string());
                    assert_eq!(row.source_offset, Some(offset));
                }
                assert_eq!(row.model, call.model);
                assert_eq!(row.output, call.tokens.map(|t| u64::from(t.0[4])));
                assert_eq!(row.output_reasoning, u64::from(call.reasoning));
                assert_eq!(row.source, call.source);
                match call.id {
                    CallKey::Request { message, .. } => assert_eq!(row.message_key, message),
                    CallKey::Message { line, .. } => assert_eq!(row.line_key, line),
                    CallKey::RunningTotal { offset, .. } => {
                        assert_eq!(row.source_offset, Some(offset));
                        totals += 1;
                    }
                }
                let mut iterations: Vec<_> = observations
                    .iter()
                    .filter(|r| r.source_id == row.source_id && r.part > 0)
                    .collect();
                iterations.sort_by_key(|r| r.part);
                assert_eq!(iterations.len(), call.parts.len());
                for (number, (iteration, (model, tokens))) in
                    (1..).zip(iterations.into_iter().zip(call.parts))
                {
                    assert_eq!(iteration.part, number);
                    assert_eq!(iteration.model, model);
                    assert_eq!(iteration.output, Some(u64::from(tokens.0[4])));
                    parts += 1;
                }
            }
        }
    }
    assert!(parts > 0 && totals > 0);
}

#[test]
fn copies_in_transcripts() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../cli/tests/fixtures/copies");
    for (case, owners, tools, mark, output) in [
        ("same-message", "ab", "", "", 6),
        ("same-message-no-request", "ab", "", "", 6),
        ("same-request", "ab", "", "", 6),
        ("same-tool", "ab", "ab", "", 6),
        ("four-blocks", "a", "", "", 4),
        ("fork", "a", "", "", 3),
        ("never-imported", "b", "", "", 3),
        ("kept", "a", "", "", 3),
        ("purged", "b", "", "", 3),
        ("two-forks", "c", "", "", 3),
        ("grandchild", "ab", "", "", 6),
        ("nearer-parent", "b", "", "", 3),
        ("named-holder", "c", "", "", 3),
        ("resume", "?", "", "owner", 3),
        ("resume-no-request", "?", "", "owner", 3),
        ("headless", "a", "", "", 3),
        ("headless-siblings", "c", "", "", 3),
        ("gateway", "bc", "", "", 6),
        ("directive", "a", "a", "", 3),
        ("cut-original", "a", "", "", 3),
        ("disagree", "a", "", "disagree", 9),
        ("write-order", "a", "", "disagree", 3),
        ("codex-write-order", "a", "", "disagree", 3),
        ("downward", "a", "", "disagree", 100),
        ("offline", "?", "", "owner disagree", 140),
        ("child-conflict", "a", "", "disagree", 9),
        ("parent-duration", "aab", "", "", 10),
        ("retimed", "a", "", "original-day", 3),
        ("retimed-alone", "b", "", "day", 3),
        ("codex-tools", "a", "a", "", 3),
        ("codex-tools-alone", "", "b", "without-counts", 0),
        ("parent-cycle", "b", "", "", 3),
    ] {
        let scenario = root.join(case);
        let (name, harness): (HarnessName, Box<dyn Harness>) = if scenario.join("sessions").exists()
        {
            (HarnessName::Codex, Box::new(Codex::default()))
        } else {
            (HarnessName::ClaudeCode, Box::new(ClaudeCode::default()))
        };
        let records: Vec<_> = test_util::recorded_files(&*harness, &scenario)
            .iter()
            .flat_map(|file| file.records(&*harness))
            .collect();
        let reversed = table(&records.iter().rev().cloned().collect::<Vec<_>>());
        let table = table(&records);
        assert_eq!(table, reversed, "{case}");
        if mark.contains("disagree") {
            check_disagreement(&table, case, output);
        }
        if case == "parent-duration" {
            check_fork_duration(&table, &records);
        }
        let mut actual = String::new();
        let mut invocations = String::new();
        let mut flags = Vec::new();
        let mut tokens = 0;
        for s in ["a", "b", "c"] {
            let id = session_id(name, s);
            let Some(marks) = table.marks(id) else {
                continue;
            };
            invocations.push_str(&s.repeat(usize::try_from(table.tools(id)).expect("few tools")));
            for call in table.calls(id) {
                actual.push_str(if marks.owner_uncertain > 0 { "?" } else { s });
                tokens += call.sum.tokens[4];
                if mark == "original-day" {
                    assert_eq!(call.at.to_rfc3339(), "2026-01-01T00:00:00+00:00");
                }
            }
            if marks.owner_uncertain > 0 {
                flags.push("owner");
            }
            if marks.day_uncertain > 0 {
                flags.push("day");
            }
            if marks.disagree > 0 {
                flags.push("disagree");
            }
            if marks.copied_without_counts {
                flags.push("without-counts");
            }
        }
        assert_eq!(
            (actual.as_str(), invocations.as_str(), tokens),
            (owners, tools, output),
            "{case}"
        );
        assert_eq!(
            flags.join(" "),
            if mark == "original-day" { "" } else { mark },
            "{case}"
        );
    }
}

#[tokio::test]
async fn known_miscounts_keep_their_per_session_totals_across_deliveries() {
    for known in MISCOUNTED {
        let harness = known.harness;
        for seed in 0..3 {
            let history = History::invent(harness, known.troubles, seed);
            let mixed = [Mixed {
                harness,
                seed,
                history,
            }];
            let mut random = Random::new(seed);
            for import in [
                in_another_order(&mixed, &mut random).await,
                in_pieces(&mixed, &mut random).await,
                twice(&mixed).await,
            ] {
                let history = &mixed[0].history;
                let current = table(&import.records);
                let original = (known.troubles == [Trouble::InteractiveForkWithoutRequester])
                    .then(|| session_id(harness, &history.calls[0].session));
                check_totals(
                    &current,
                    &totals(&current),
                    expected(harness, history),
                    original,
                    &format!("{harness:?} {:?} seed {seed}", known.troubles),
                );
            }
        }
    }
}

fn check_disagreement(table: &CallTable, case: &str, output: u64) {
    let mut seen: Vec<_> = table
        .sessions()
        .flat_map(|id| table.disagreements(id))
        .map(|v| (v.tokens[0], v.tokens[4], v.selected))
        .collect();
    seen.sort_unstable();
    let variants = match case {
        "downward" | "offline" => [(5, 100), (5, 140)],
        _ => [(5, 9), (8, 3)],
    };
    assert_eq!(seen, variants.map(|(i, o)| (i, o, o == output)), "{case}");
}

fn check_fork_duration(before: &CallTable, records: &[RawRecord]) {
    let parent = session_id(HarnessName::ClaudeCode, "a");
    let fork = session_id(HarnessName::ClaudeCode, "b");
    let calls = before.calls(parent);
    assert_eq!((calls[1].at - calls[0].at).num_seconds(), 21);
    assert_eq!(before.parent(fork), Some(parent));
    let own = before.calls(fork);
    assert_eq!(own.len(), 1);
    assert_eq!((own[0].at - calls[0].at).num_days(), 1);
    let remaining: Vec<_> = records
        .iter()
        .filter(|raw| read(raw).iter().any(|line| line.session == fork))
        .cloned()
        .collect();
    let after = table(&remaining);
    assert_eq!(after.sessions().collect::<Vec<_>>(), [fork]);
    assert_eq!(after.calls(fork).len(), 3);
    assert_eq!(after.calls(fork)[2], own[0]);
}

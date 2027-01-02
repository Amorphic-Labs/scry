use super::*;
use proptest::prelude::*;

fn at(ms: i64) -> Time {
    DateTime::UNIX_EPOCH + TimeDelta::milliseconds(ms)
}
fn id(s: &str) -> NativeId {
    s.parse().unwrap()
}
fn reading(status: LiveStatus, ms: i64) -> LiveReading {
    LiveReading {
        session: id("session"),
        status,
        at: at(ms),
        can_see_waits: false,
        continues_at_limit: false,
    }
}

#[derive(Clone, Copy, Debug)]
enum Line {
    End(i64, TurnEnding),
    Retry,
    Reply(i64),
    Stream,
    Question(FileAsk),
    Answer(Answer),
    Work(OwnWorkKind),
}

fn replay(lines: &[Line]) -> TurnFold {
    let mut file = TurnFold::default();
    file.start(at(0), Some(TurnStarter::Person));
    file.reply(at(2000), &id("first"));
    for line in lines {
        match *line {
            Line::End(ms, end) => file.end(at(ms), end),
            Line::Retry => file.start(at(9000), Some(TurnStarter::Person)),
            Line::Reply(ms) => file.reply(at(ms), &id("next")),
            Line::Stream => file.reply(at(3300), &id("first")),
            Line::Question(ask) => file.ask(at(3000), id("q"), ask, None),
            Line::Answer(answer) => file.answer(
                at(if answer == Answer::Given {
                    40000
                } else {
                    63000
                }),
                &id("q"),
                answer,
            ),
            Line::Work(kind) => file.begin_work(
                id("task"),
                StartedWork {
                    kind,
                    name: None,
                    since: at(3000),
                    output: None,
                },
            ),
        }
    }
    file
}

fn ask() -> HookFact {
    HookFact::Ask(
        EventId::from_bytes([1; 16]),
        at(3000),
        Some(id("call")),
        None,
        None,
    )
}

fn check_replay(
    order: &[usize],
    restart: usize,
    lines: &[Line],
    events: &[HookFact],
    live: Liveness<'_>,
    ms: i64,
    looked_at: Option<Time>,
) -> SessionState {
    let mut file = replay(&[]);
    let mut hooks = HookFold::default();
    let mut deliveries = events.iter().chain(events).collect::<Vec<_>>();
    let mut received = Vec::new();
    let mut read = 0;
    for (i, &n) in order.iter().enumerate() {
        if read < lines.len() && (deliveries.is_empty() || n.is_multiple_of(2)) {
            read += 1;
            file = replay(&lines[..read]);
        } else if !deliveries.is_empty() {
            let event = deliveries.swap_remove((n / 2) % deliveries.len());
            received.push(event);
            hooks.join(event.clone());
        } else {
            break;
        }
        if i == restart {
            file = replay(&lines[..read]);
            hooks = HookFold::default();
            for event in received.iter().rev() {
                hooks.join((*event).clone());
            }
        }
    }
    let facts = StateFacts {
        file: Some(&file),
        file_modified: file.last_line,
        hooks: &hooks,
        live,
        looked_at,
    };
    session_state(&facts, at(ms))
}

fn cases(order: &[usize], restart: usize) {
    use Line::{End, Question, Reply, Stream};
    use LiveStatus::{AskedQuestion, Idle, NeedsApproval, Working};
    use TurnEnding::Finished;
    let busy = reading(Working, 0);
    let idle = reading(Idle, 4000);
    let approval = reading(NeedsApproval, 3000);
    let informed = LiveReading {
        can_see_waits: true,
        ..reading(Working, 9000)
    };
    let working = Liveness::Seen(&busy);
    let done = Liveness::Seen(&idle);
    let unseen = Liveness::Unseen;
    let end = End(90000, Finished);
    let question = Question(FileAsk::Question);
    let timeout = Line::Answer(Answer::TimedOut);
    let answered = || HookFact::Done(id("call"), at(4000));
    let check = |lines: &[Line], events: &[HookFact], live: Liveness<'_>, ms: i64, want: &str| {
        let state = check_replay(order, restart, lines, events, live, ms, None);
        assert_eq!(
            state.words().label,
            want,
            "{lines:?} {events:?} {live:?} {ms}"
        );
    };
    check(&[], &[], Liveness::Seen(&approval), 3200, "Needs approval");
    check(&[], &[ask()], working, 3600, "Needs approval");
    check(&[], &[ask(), answered()], working, 9100, "Working");
    check(&[Reply(11000)], &[ask()], working, 11100, "Working");
    check(&[], &[ask()], Liveness::Seen(&informed), 9100, "Working");
    check(&[], &[ask(), answered()], working, 3100, "Working");
    check(
        &[],
        &[
            ask(),
            HookFact::Ask(
                EventId::from_bytes([2; 16]),
                at(3200),
                Some(id("second")),
                None,
                None,
            ),
            answered(),
        ],
        working,
        9000,
        "Needs approval",
    );
    check(&[question], &[], working, 3100, "Asked a question");
    check(
        &[question, Line::Answer(Answer::Given)],
        &[],
        working,
        41000,
        "Working",
    );
    check(
        &[Question(FileAsk::Plan)],
        &[],
        unseen,
        3100,
        "Needs approval",
    );
    check(
        &[question, timeout, end],
        &[],
        done,
        91000,
        "Went on without your answer",
    );
    check(&[Stream], &[ask()], working, 4000, "Needs approval");
    check(
        &[question, timeout, Reply(70000)],
        &[],
        working,
        71000,
        "Went on without your answer",
    );
    assert!(matches!(
        check_replay(
            order,
            restart,
            &[question, timeout, Reply(70000)],
            &[],
            working,
            71000,
            Some(at(70500))
        ),
        SessionState::Working { .. }
    ));
    check(
        &[],
        &[],
        Liveness::Seen(&reading(AskedQuestion, 3000)),
        3100,
        "Asked a question",
    );
    check(&[], &[ask()], working, 3499, "Working");
}

fn endings(order: &[usize], restart: usize) {
    use Line::{End, Reply, Retry, Work};
    use LiveStatus::{Idle, Working};
    use TurnEnding::{Cancelled, Failed, Finished};
    let busy = reading(Working, 0);
    let idle = reading(Idle, 4000);
    let auto = LiveReading {
        continues_at_limit: true,
        ..reading(Idle, 4000)
    };
    let working = Liveness::Seen(&busy);
    let done = Liveness::Seen(&idle);
    let gone = Liveness::Gone;
    let unseen = Liveness::Unseen;
    let end = End(4000, Finished);
    let limit = End(
        4000,
        TurnEnding::Limited {
            resets_at: Some(at(900_000)),
        },
    );
    let command = Work(OwnWorkKind::Command);
    let stop = || HookFact::Stop(at(4100), 0);
    let check = |lines: &[Line], events: &[HookFact], live: Liveness<'_>, ms: i64, want: &str| {
        let state = check_replay(order, restart, lines, events, live, ms, None);
        assert_eq!(
            state.words().label,
            want,
            "{lines:?} {events:?} {live:?} {ms}"
        );
    };
    check(&[], &[], working, 5000, "Working");
    check(&[end], &[stop()], done, 5000, "Finished");
    check(&[End(2500, Finished)], &[ask()], done, 5000, "Finished");
    check(
        &[End(2500, Finished)],
        &[HookFact::Prompt(at(2700)), ask()],
        working,
        5000,
        "Needs approval",
    );
    check(
        &[],
        &[],
        Liveness::Seen(&reading(Idle, 4100)),
        5000,
        "Stopped without finishing",
    );
    check(&[End(4000, Failed)], &[], done, 5000, "Failed");
    check(
        &[End(4000, Failed), Retry, Reply(11000)],
        &[],
        working,
        13000,
        "Working",
    );
    check(&[End(4000, Cancelled)], &[], done, 5000, "Cancelled");
    check(&[], &[], gone, 3000, "Stopped without finishing");
    check(&[], &[], unseen, 61000, "Working");
    check(&[], &[], unseen, 63000, "Stopped without finishing");
    check(&[], &[ask()], gone, 5000, "Stopped without finishing");
    check(
        &[command, end],
        &[],
        done,
        30000,
        "Waiting for its own work",
    );
    check(&[command, end], &[], done, 604_000, "Finished");
    check(
        &[Work(OwnWorkKind::Subagent), end],
        &[],
        done,
        1_200_000,
        "Waiting for its own work",
    );
    check(
        &[limit],
        &[],
        Liveness::Seen(&auto),
        500_000,
        "Continues at",
    );
    check(
        &[limit],
        &[],
        Liveness::Seen(&auto),
        1_100_000,
        "Hit a limit",
    );
    check(&[command, end], &[], gone, 5000, "Finished");
    check(
        &[end, Retry, Reply(11000)],
        &[stop()],
        working,
        12000,
        "Working",
    );
}

proptest! {
    #[test]
    fn waits_survive_hook_reordering_duplicates_and_restarts(order in any::<[usize; 10]>(), restart in 0usize..7) {
        cases(&order, restart);
        endings(&order, restart);
    }
}

#[test]
fn a_late_duplicate_cannot_reopen_an_answered_wait() {
    let mut hooks = HookFold::default();
    hooks.join(HookFact::Prompt(at(1000)));
    hooks.join(ask());
    hooks.join(HookFact::Done(id("call"), at(4000)));
    hooks.join(HookFact::Ask(
        EventId::from_bytes([2; 16]),
        at(500),
        Some(id("call")),
        None,
        None,
    ));
    hooks.join(HookFact::Prompt(at(1000)));
    assert_eq!(hooks.wait(&TurnFold::default(), None, at(5000)), None);
}

#[test]
fn completed_turns_do_not_accumulate_calls_or_waits() {
    let mut hooks = HookFold::default();
    let mut file = TurnFold::default();
    for turn in 0..5000 {
        let call = id(&format!("call-{turn}"));
        let wait = EventId::from_bytes(u128::try_from(turn).unwrap().to_be_bytes());
        hooks.join(HookFact::Ask(
            wait,
            at(turn),
            Some(call.clone()),
            None,
            None,
        ));
        hooks.join(HookFact::Done(call.clone(), at(turn)));
        hooks.join(HookFact::Done(id(&format!("unpaired-{turn}")), at(turn)));
        file.answer(at(turn), &call, Answer::Given);
        file.start(at(turn + 1), None);
        hooks.join(HookFact::Prompt(at(turn + 1)));
    }
    assert!(file.done.is_empty());
    assert!(hooks.asks.is_empty());
    assert!(hooks.done.is_empty());
}

#[test]
fn the_earliest_wait_time_survives_a_seed_and_a_process_report() {
    let mut hooks = HookFold::default();
    hooks.join(ask());
    hooks.join(HookFact::Ask(
        EventId::from_bytes([1; 16]),
        at(3000),
        None,
        None,
        None,
    ));
    let r = reading(LiveStatus::NeedsApproval, 3600);
    let facts = StateFacts {
        file: None,
        file_modified: None,
        hooks: &hooks,
        live: Liveness::Seen(&r),
        looked_at: None,
    };
    assert_eq!(
        session_state(&facts, at(4200)),
        SessionState::NeedsApproval {
            since: at(3000),
            in_subagent: None
        }
    );
    hooks.join(HookFact::Done(id("call"), at(4000)));
    assert_eq!(hooks.wait(&TurnFold::default(), None, at(4200)), None);
}

#[test]
fn an_unacknowledged_timeout_survives_process_exit() {
    let file = replay(&[
        Line::Question(FileAsk::Question),
        Line::Answer(Answer::TimedOut),
    ]);
    let facts = StateFacts {
        file: Some(&file),
        file_modified: None,
        hooks: &HookFold::default(),
        live: Liveness::Gone,
        looked_at: None,
    };
    assert_eq!(
        session_state(&facts, at(70000)),
        SessionState::WentOn { since: at(63000) }
    );
}

#[test]
fn a_future_write_is_not_evidence_of_life_after_a_clock_jump() {
    let file = replay(&[]);
    let facts = StateFacts {
        file: Some(&file),
        file_modified: Some(at(3_600_000)),
        hooks: &HookFold::default(),
        live: Liveness::Unseen,
        looked_at: None,
    };
    assert!(matches!(
        session_state(&facts, at(5000)),
        SessionState::Stopped { .. }
    ));
}

#[test]
fn only_waits_older_than_half_a_second_count() {
    let mut hooks = HookFold::default();
    hooks.join(ask());
    assert_eq!(hooks.wait(&TurnFold::default(), None, at(3500)), None);
    assert_eq!(
        hooks.wait(&TurnFold::default(), None, at(3501)),
        Some(at(3000))
    );
}

#[test]
fn continuation_expires_two_minutes_after_reset_and_excludes_a_full_day() {
    let reset = at(0);
    let file = replay(&[Line::End(
        4000,
        TurnEnding::Limited {
            resets_at: Some(reset),
        },
    )]);
    let mut process = reading(LiveStatus::Idle, 4000);
    process.continues_at_limit = true;
    let facts = StateFacts {
        file: Some(&file),
        file_modified: None,
        hooks: &HookFold::default(),
        live: Liveness::Seen(&process),
        looked_at: None,
    };
    for (ms, expected) in [
        (-86_400_000, None),
        (-86_399_999, Some(reset)),
        (120_000, Some(reset)),
        (120_001, None),
    ] {
        assert!(
            matches!(session_state(&facts, at(ms)), SessionState::HitLimit { continues_at, .. } if continues_at == expected)
        );
    }
}

#[test]
fn output_extends_the_oldest_command_and_only_the_latest_stop_counts() {
    let mut file = replay(&[
        Line::Work(OwnWorkKind::Command),
        Line::End(4000, TurnEnding::Finished),
    ]);
    file.output(&id("task"), at(600_000));
    let mut hooks = HookFold::default();
    hooks.join(HookFact::Stop(at(4500), 1));
    hooks.join(HookFact::Stop(at(4200), 3));
    assert!(matches!(
        own_work(&file, &hooks, at(4000), at(605_000)),
        Some(SessionState::OwnWork {
            work: OwnWork {
                kind: OwnWorkKind::Command,
                ..
            },
            more: 1,
            ..
        })
    ));
}

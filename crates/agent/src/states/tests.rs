use std::sync::LazyLock;

use scry_harness_claude_code::ClaudeCode;
use scry_pipeline::{FileAsk, LiveStatus, StartedWork, TurnEnding};

use super::*;

static POLICY: LazyLock<Policy> = LazyLock::new(Policy::local);

impl SessionStates {
    /// Wait until the live reader has published the evidence for this particular write.
    pub(crate) async fn wait_for_file(&self, session: SessionId, modified: SystemTime) {
        let observed = || {
            let inner = self.inner.lock().expect("session state");
            inner
                .sessions
                .get(&session)
                .and_then(|session| session.file.as_ref())
                .is_some_and(|file| file.modified == Time::from(modified))
        };
        while !observed() {
            self.changed.notified().await;
        }
    }

    pub(crate) fn turns(&self) -> BTreeMap<SessionId, Arc<TurnFold>> {
        self.inner
            .lock()
            .expect("session state")
            .sessions
            .iter()
            .filter_map(|(&key, session)| Some((key, Arc::clone(&session.file.as_ref()?.fold))))
            .collect()
    }

    pub(crate) fn hooks(&self) -> BTreeMap<SessionId, HookFold> {
        self.inner
            .lock()
            .expect("session state")
            .sessions
            .iter()
            .filter(|(_, session)| session.hooks != HookFold::default())
            .map(|(&key, session)| (key, session.hooks.clone()))
            .collect()
    }

    /// Publish once at the test's observation time without starting the periodic task.
    pub(crate) fn snapshot(&self, now: Time) -> BTreeMap<SessionId, LiveSession> {
        self.publish(&POLICY, now);
        self.subscribe().borrow().sessions.clone()
    }
}

fn native(name: &str) -> NativeId {
    name.parse().unwrap()
}

fn key(name: &str) -> SessionId {
    id(&HarnessKind::Codex, &native(name))
}

fn file(
    states: &SessionStates,
    name: &str,
    parent: Option<&str>,
    at: Time,
    update: impl FnOnce(&mut TurnFold),
) {
    let mut fold = TurnFold::default();
    if let Some(parent) = parent {
        fold.parent(native(parent));
    }
    fold.start(at, None);
    update(&mut fold);
    states.file(
        &HarnessKind::Codex,
        &native(name),
        FileFingerprint {
            device: 1,
            inode: 2,
            birth_unix_nanos: None,
        },
        &Arc::new(fold),
        at.into(),
    );
}

fn reading(name: &str, at: Time) -> LiveReading {
    LiveReading {
        session: native(name),
        status: LiveStatus::Alive,
        at,
        can_see_waits: false,
        continues_at_limit: false,
    }
}

#[test]
fn a_process_reporting_a_question_later_than_its_file_keeps_the_question() {
    let states = SessionStates::default();
    let at = Time::UNIX_EPOCH;
    file(&states, "one", None, at, |fold| {
        fold.ask(at, native("q"), FileAsk::Question, Some("Which file?"));
    });
    let later = at + TimeDelta::milliseconds(100);
    let mut status = reading("one", later);
    status.status = LiveStatus::AskedQuestion;
    states.readings(&HarnessKind::Codex, Some(&[status]), later);
    states.publish(&POLICY, later);
    let table = states.subscribe();
    assert_eq!(
        table.borrow().sessions[&key("one")].wait_detail.as_deref(),
        Some("Which file?")
    );
}

#[test]
fn identical_questions_opened_together_have_distinct_ids() {
    let states = SessionStates::default();
    let at = Time::UNIX_EPOCH;
    let publish = |answered| {
        file(&states, "one", None, at, |fold| {
            for name in ["a", "b"] {
                fold.ask(at, native(name), FileAsk::Question, Some("Which file?"));
            }
            if answered {
                fold.answer(at, &native("a"), scry_pipeline::Answer::Given);
            }
        });
        states.publish(&POLICY, at);
        states.subscribe().borrow().sessions[&key("one")]
            .wait_id
            .unwrap()
    };
    assert_ne!(publish(false), publish(true));
}

#[test]
fn two_approvals_at_the_same_instant_show_the_tool_still_waiting() {
    let states = SessionStates::default();
    let at = Time::UNIX_EPOCH;
    let now = at + TimeDelta::seconds(1);
    file(&states, "one", None, at, |fold| {
        fold.answer(at, &native("done"), scry_pipeline::Answer::Given);
    });
    let mut inner = states.inner.lock().unwrap();
    let hooks = &mut inner.sessions.get_mut(&key("one")).unwrap().hooks;
    for (byte, call, tool) in [(1, "done", "Read"), (2, "open", "invented-passphrase")] {
        hooks.join(HookFact::Ask(
            EventId::from_bytes([byte; 16]),
            at,
            Some(native(call)),
            None,
            Some(tool.into()),
        ));
    }
    drop(inner);
    states.publish(&Policy::local_on_host(&["invented-passphrase"], &[]), now);
    let table = states.subscribe();
    assert_eq!(
        table.borrow().sessions[&key("one")].wait_detail.as_deref(),
        Some("[redacted]")
    );
}

#[test]
fn a_question_is_masked_before_publication_and_clears_after_a_timeout_is_seen() {
    let states = SessionStates::default();
    let at = Time::UNIX_EPOCH;
    let policy = Policy::local_on_host(&["invented-passphrase"], &[]);
    file(&states, "one", None, at, |fold| {
        fold.ask(
            at,
            native("q"),
            FileAsk::Question,
            Some("Use invented-passphrase?"),
        );
        fold.answer(at, &native("q"), scry_pipeline::Answer::TimedOut);
    });
    states.publish(&policy, at);
    let table = states.subscribe();
    assert_eq!(
        table.borrow().sessions[&key("one")].wait_detail.as_deref(),
        Some("[redacted]")
    );
    states.looked(key("one"), at);
    states.publish(&policy, at);
    assert!(table.borrow().sessions[&key("one")].wait_detail.is_none());
}

#[test]
fn an_acknowledgement_restored_before_its_file_clears_the_old_timeout() {
    let states = SessionStates::awaiting_seed();
    let at = Time::UNIX_EPOCH;
    states.looked(key("one"), at);
    states.seed([]);
    for since in [at, at + TimeDelta::seconds(1)] {
        file(&states, "one", None, since, |fold| {
            fold.ask(since, native("q"), FileAsk::Question, Some("Which branch?"));
            fold.answer(since, &native("q"), scry_pipeline::Answer::TimedOut);
        });
        states.publish(&POLICY, since);
        assert_eq!(
            states.subscribe().borrow().sessions[&key("one")]
                .state
                .needs_person(),
            since > at
        );
    }
}

#[test]
fn a_deletion_removes_live_evidence_even_if_the_file_keeps_growing() {
    let states = SessionStates::default();
    let at = Time::UNIX_EPOCH;
    file(&states, "root", None, at, |_| {});
    file(&states, "child", Some("root"), at, |_| {});
    states.publish(&POLICY, at);
    let snapshot = states.subscribe();
    assert_eq!(snapshot.borrow().sessions.len(), 2);
    states
        .deleted
        .add(scry_pipeline::DeletedSession {
            session_id: key("root"),
            harness: HarnessKind::Codex,
            cause: scry_pipeline::DeletionCause::Asked,
            deleted_at: at,
            keeps_usage: true,
        })
        .unwrap();
    for _ in 0..2 {
        states.publish(&POLICY, at);
        assert!(!snapshot.borrow().sessions.contains_key(&key("root")));
        assert_eq!(snapshot.borrow().sessions[&key("child")].root, key("child"));
        file(&states, "root", None, at, |_| {});
        states.readings(&HarnessKind::Codex, Some(&[reading("root", at)]), at);
        assert!(
            !states
                .inner
                .lock()
                .unwrap()
                .sessions
                .contains_key(&key("root"))
        );
    }
}

#[test]
fn a_live_root_keeps_its_waiting_descendant_past_a_day() {
    let states = SessionStates::default();
    let at = Time::UNIX_EPOCH;
    let now = at + TimeDelta::days(2);
    file(&states, "root", None, at, |_| {});
    file(&states, "child", Some("root"), at, |f| {
        f.ask(at, native("q"), FileAsk::Question, None);
    });
    states.readings(&HarnessKind::Codex, Some(&[reading("root", now)]), now);
    states.publish(&POLICY, now);
    assert!(matches!(
        states.subscribe().borrow().sessions[&key("root")].state,
        SessionState::AskedQuestion { .. }
    ));
}

#[test]
fn an_unavailable_reader_falls_back_to_growth_until_it_confirms_exit() {
    let states = SessionStates::default();
    let at = Time::UNIX_EPOCH;
    file(&states, "one", None, at, |_| {});
    let table = states.subscribe();
    states.readings(&HarnessKind::Codex, Some(&[reading("one", at)]), at);
    states.readings(&HarnessKind::Codex, None, at);
    states.publish(&POLICY, at);
    assert!(matches!(
        table.borrow().sessions[&key("one")].state,
        SessionState::Working { .. }
    ));
    states.readings(&HarnessKind::Codex, Some(&[]), at);
    states.publish(&POLICY, at);
    assert!(matches!(
        table.borrow().sessions[&key("one")].state,
        SessionState::Stopped { .. }
    ));
}

#[test]
fn an_empty_first_listing_is_not_reported_until_restoration_finishes() {
    let states = SessionStates::default();
    let listing = states.restoring.token();
    let table = states.subscribe();
    states.publish(&POLICY, Time::UNIX_EPOCH);
    assert_eq!(table.borrow().number, 0);
    drop(listing);
    states.publish(&POLICY, Time::UNIX_EPOCH);
    assert_eq!(table.borrow().number, 1);
}

#[tokio::test]
async fn losing_a_reader_releases_its_last_approval() {
    let states = SessionStates::default();
    let now = Time::from(crate::tail::observed_time());
    file(&states, "one", None, now, |_| {});
    let mut wait = reading("one", now);
    wait.status = LiveStatus::NeedsApproval;
    states.readings(&HarnessKind::Codex, Some(&[wait]), now);
    states.publish(&POLICY, now);
    let table = states.subscribe();
    assert!(matches!(
        table.borrow().sessions[&key("one")].state,
        SessionState::NeedsApproval { .. }
    ));
    let (sender, receiver) = watch::channel(None);
    drop(sender);
    states.receive_readings(HarnessKind::Codex, receiver).await;
    states.publish(&POLICY, now);
    assert!(matches!(
        table.borrow().sessions[&key("one")].state,
        SessionState::Working { .. }
    ));
}

#[test]
fn a_stored_wait_cannot_win_before_the_file_that_closed_it() {
    let states = SessionStates::awaiting_seed();
    let at = Time::UNIX_EPOCH;
    let now = at + TimeDelta::seconds(3);
    states.readings(&HarnessKind::Codex, Some(&[reading("one", now)]), now);
    states.publish(&POLICY, now);
    let table = states.subscribe();
    assert_eq!(table.borrow().number, 0);
    states.seed([(key("one"), EventId::from_bytes([1; 16]), at)]);
    states.publish(&POLICY, now);
    assert_eq!(
        table.borrow().sessions[&key("one")].state,
        SessionState::Unknown
    );
    file(&states, "one", None, at, |f| {
        f.end(now, TurnEnding::Finished);
    });
    states.publish(&POLICY, now);
    assert_eq!(
        table.borrow().sessions[&key("one")].state,
        SessionState::Finished { since: now }
    );
}

#[test]
fn a_restart_restores_one_wait_and_progress_closes_it() {
    let at = Time::UNIX_EPOCH;
    let wait = EventId::from_bytes([1; 16]);
    let states = SessionStates::default();
    states.seed([(key("one"), wait, at); 2]);
    let table = states.subscribe();
    let now = at + TimeDelta::seconds(90);
    file(&states, "one", None, at, |_| {});
    states.readings(&HarnessKind::Codex, Some(&[reading("one", now)]), now);
    states.publish(&POLICY, now);
    assert_eq!(
        table.borrow().sessions[&key("one")].state,
        SessionState::NeedsApproval {
            since: at,
            in_subagent: None
        }
    );
    states.publish(&POLICY, now);
    assert_eq!(table.borrow().number, 1);
    file(&states, "one", None, at, |f| f.complete_reply(now));
    states.publish(&POLICY, now);
    assert!(matches!(
        table.borrow().sessions[&key("one")].state,
        SessionState::Working {
            can_see_approvals: true,
            ..
        }
    ));
    assert_eq!(table.borrow().number, 2);
}

#[test]
fn a_descendants_wait_takes_priority_over_running_codex_children() {
    let states = SessionStates::default();
    let at = Time::UNIX_EPOCH;
    let now = at + TimeDelta::minutes(5);
    file(&states, "root", None, at, |f| {
        f.end(at, TurnEnding::Finished);
    });
    file(&states, "child", Some("root"), at, |_| {});
    file(&states, "another", Some("root"), at, |_| {});
    states.readings(&HarnessKind::Codex, Some(&[reading("root", now)]), now);
    states.publish(&POLICY, now);
    let table = states.subscribe();
    assert!(matches!(
        table.borrow().sessions[&key("root")].state,
        SessionState::OwnWork { more: 1, .. }
    ));
    file(&states, "leaf", Some("child"), at, |f| {
        f.ask(at, native("q"), FileAsk::Question, None);
    });
    states.publish(&POLICY, now);
    assert_eq!(
        table.borrow().sessions[&key("root")].state,
        SessionState::AskedQuestion {
            since: at,
            in_subagent: Some(key("leaf"))
        }
    );
    states.readings(&HarnessKind::Codex, Some(&[]), now);
    states.publish(&POLICY, now);
    assert!(matches!(
        table.borrow().sessions[&key("root")].state,
        SessionState::Finished { .. }
    ));
    assert!(matches!(
        table.borrow().sessions[&key("leaf")].state,
        SessionState::Stopped { .. }
    ));
    states.publish(&POLICY, now + TimeDelta::days(1));
    assert!(table.borrow().sessions.is_empty());
    assert!(states.inner.lock().unwrap().sessions.is_empty());
}

#[test]
fn hooks_without_a_session_do_not_request_listings_or_keep_evidence() {
    let states = SessionStates::default();
    let harness = ClaudeCode::default();
    let wake = states.relist.subscribe();
    for index in 0..1000 {
        states.hook(
            &harness,
            br#"{"hook_event_name":"Stop"}"#,
            &format!("hook-{index}").parse().unwrap(),
            Time::UNIX_EPOCH,
        );
    }
    assert!(!wake.has_changed().unwrap());
    assert!(states.inner.lock().unwrap().sessions.is_empty());
}

#[test]
fn a_late_hook_does_not_revive_a_session_or_create_an_orphan_row() {
    let states = SessionStates::default();
    let at = Time::UNIX_EPOCH;
    let harness = ClaudeCode::default();
    let hook = br#"{"session_id":"one","hook_event_name":"PermissionRequest","tool_name":"Bash","tool_input":{}}"#;
    let mut wake = states.relist.subscribe();
    states.hook(&harness, hook, &"hook".parse().unwrap(), at);
    assert!(wake.has_changed().unwrap());
    wake.borrow_and_update();
    states.publish(&POLICY, at + TimeDelta::seconds(1));
    assert!(states.subscribe().borrow().sessions.is_empty());
    let mut fold = TurnFold::default();
    let end = at + TimeDelta::seconds(2);
    fold.end(end, TurnEnding::Finished);
    let kind = HarnessKind::ClaudeCode;
    states.file(
        &kind,
        &native("one"),
        FileFingerprint {
            device: 1,
            inode: 1,
            birth_unix_nanos: None,
        },
        &Arc::new(fold),
        end.into(),
    );
    states.hook(&harness, hook, &"hook".parse().unwrap(), at);
    states.publish(&POLICY, end);
    assert_eq!(
        states.subscribe().borrow().sessions[&id(&kind, &native("one"))].state,
        SessionState::Finished { since: end }
    );
    assert!(!wake.has_changed().unwrap());
}

#[test]
fn fresh_output_keeps_a_command_alive_but_its_secret_never_reaches_a_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("out");
    std::fs::write(&output, "running").unwrap();
    let now = Time::from(crate::tail::observed_time());
    let at = now - TimeDelta::hours(1);
    let states = SessionStates::default();
    let policy = Policy::local_on_host(&["invented-passphrase"], &[]);
    file(&states, "one", None, at, |f| {
        f.begin_work(
            native("command"),
            StartedWork {
                kind: OwnWorkKind::Command,
                since: at,
                name: Some("print invented-passphrase".into()),
                output: Some(output),
            },
        );
        f.end(at, TurnEnding::Finished);
    });
    states.readings(&HarnessKind::Codex, Some(&[reading("one", now)]), now);
    states.publish(&policy, now);
    assert!(
        matches!(&states.subscribe().borrow().sessions[&key("one")].state, SessionState::OwnWork { work, .. } if work.name.as_deref() == Some("[redacted]"))
    );
    states.publish(&policy, now + TimeDelta::seconds(601));
    assert!(matches!(
        states.subscribe().borrow().sessions[&key("one")].state,
        SessionState::Finished { .. }
    ));
}

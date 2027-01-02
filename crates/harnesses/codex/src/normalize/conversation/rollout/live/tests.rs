use super::*;
use crate::Codex;
use proptest::prelude::*;
use scry_pipeline::{
    Harness,
    test_util::{check_live_hooks, state_after_write},
};
use scry_schema::SessionState;
use serde_json::{Value, json};

fn feed(file: &mut TurnFold, mut line: Value) {
    line["timestamp"] = json!("1970-01-01T00:00:00Z");

    Codex::default().follow(&serde_json::to_vec(&line).unwrap(), file);
}

#[test]
fn hooks_keep_the_subagents_identity_and_match_their_own_call() {
    check_live_hooks(&Codex::default());
}

proptest! {
    #[test]
    fn malformed_records_never_panic(bytes in any::<Vec<u8>>()) {
        let harness = Codex::default();
        harness.follow(&bytes, &mut TurnFold::default());
        let _ = harness.hook_fact(&bytes, &"hook".parse().unwrap(), DateTime::UNIX_EPOCH);
    }
}

#[test]
fn only_quota_and_spend_limits_can_resume() {
    let mut file = TurnFold::default();
    for class in [
        "usage_limit_exceeded",
        "api_key_spend_limit_exceeded",
        "project_spend_limit_exceeded",
        "organization_spend_limit_exceeded",
        "gateway_spend_limit_exceeded",
        "rate_limit_exceeded",
    ] {
        feed(
            &mut file,
            json!({"type":"event_msg","payload":{"type":"task_complete","error":{"message":"limited","codex_error_info":class}}}),
        );
        assert_eq!(
            file.ending().unwrap().1,
            if class == "rate_limit_exceeded" {
                TurnEnding::Failed
            } else {
                TurnEnding::Limited { resets_at: None }
            }
        );
    }
    feed(
        &mut file,
        json!({"type":"event_msg","payload":{"type":"turn_aborted"}}),
    );
    assert!(matches!(
        state_after_write(&file),
        SessionState::Cancelled { .. }
    ));
}
#[test]
fn only_an_asynchronous_question_outlasts_the_turn() {
    let name = "rollout-2026-01-01T00-00-00-12345678-1234-1234-1234-123456789abc.jsonl";
    assert_eq!(
        Codex::default()
            .file_session(name.as_ref())
            .unwrap()
            .as_str(),
        "12345678-1234-1234-1234-123456789abc"
    );
    let mut file = TurnFold::default();
    feed(
        &mut file,
        json!({"type":"session_meta","payload":{"id":"child","source":{"subagent":{"thread_spawn":{"parent_thread_id":"parent"}}}}}),
    );
    assert_eq!(file.parent_id().unwrap().as_str(), "parent");
    feed(
        &mut file,
        json!({"type":"event_msg","payload":{"type":"task_started"}}),
    );
    for name in ["request_user_input", "request_user_input_async"] {
        feed(
            &mut file,
            json!({"type":"response_item","payload":{"type":"function_call","name":name,"call_id":"call",
                "arguments":json!({"questions":[{"question":"Which file?"}]}).to_string()}}),
        );
        if name == "request_user_input" {
            assert_eq!(
                file.question(&state_after_write(&file)),
                Some("Which file?")
            );
        }
        assert_eq!(
            matches!(state_after_write(&file), SessionState::AskedQuestion { .. }),
            name == "request_user_input"
        );
        feed(
            &mut file,
            json!({"type":"response_item","payload":{"type":"function_call_output","call_id":"call"}}),
        );
        assert!(matches!(
            state_after_write(&file),
            SessionState::Working { .. }
        ));
    }
    feed(
        &mut file,
        json!({"type":"event_msg","payload":{"type":"task_complete"}}),
    );
    feed(
        &mut file,
        json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"<environment_context>new</environment_context>"}]}}),
    );
    assert!(matches!(
        state_after_write(&file),
        SessionState::AskedQuestion { .. }
    ));
    feed(
        &mut file,
        json!({"type":"event_msg","payload":{"type":"user_message"}}),
    );
    assert!(matches!(
        state_after_write(&file),
        SessionState::Finished { .. }
    ));
}

#[test]
fn a_repeated_end_for_an_earlier_turn_cannot_finish_the_current_turn() {
    let mut file = TurnFold::default();
    for (event, turn) in [
        ("task_started", "first"),
        ("task_complete", "first"),
        ("task_started", "second"),
        ("task_complete", "first"),
    ] {
        feed(
            &mut file,
            json!({"type":"event_msg","payload":{"type":event,"turn_id":turn}}),
        );
    }
    assert!(matches!(
        state_after_write(&file),
        SessionState::Working { .. }
    ));
}

#[test]
fn a_fork_ignores_copied_questions_and_parentage() {
    let mut file = TurnFold::default();
    feed(
        &mut file,
        json!({"type":"session_meta","payload":{"id":"fork","cli_version":"0.179.0","forked_from_id":"source"}}),
    );
    feed(
        &mut file,
        json!({"type":"session_meta","payload":{"id":"source","source":{"subagent":{"thread_spawn":{"parent_thread_id":"parent"}}}}}),
    );
    feed(
        &mut file,
        json!({"type":"response_item","payload":{"type":"function_call","name":"request_user_input","call_id":"copied"}}),
    );
    assert_eq!(file.parent_id(), None);
    assert_eq!(state_after_write(&file), SessionState::Unknown);
    feed(
        &mut file,
        json!({"type":"event_msg","payload":{"type":"thread_settings_applied","thread_id":"fork","thread_settings":{}}}),
    );
    feed(
        &mut file,
        json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"own"}}),
    );
    assert!(matches!(
        state_after_write(&file),
        SessionState::Working { .. }
    ));
}

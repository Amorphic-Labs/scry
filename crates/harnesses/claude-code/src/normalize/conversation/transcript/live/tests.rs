use super::*;
use crate::ClaudeCode;
use proptest::prelude::*;
use scry_pipeline::{
    Harness,
    test_util::{check_live_hooks, state_after_write},
};
use scry_schema::SessionState;
use serde_json::{Value, json};

fn feed(file: &mut TurnFold, mut line: Value) {
    line["timestamp"] = json!("1970-01-01T00:00:00Z");
    line["uuid"] = json!("line");
    line["sessionId"] = json!("parent");
    ClaudeCode::default().follow(&serde_json::to_vec(&line).unwrap(), file);
}

#[test]
fn hooks_keep_the_subagents_identity_and_match_their_own_call() {
    check_live_hooks(&ClaudeCode::default());
}

proptest! {
    #[test]
    fn malformed_records_never_panic(bytes in any::<Vec<u8>>()) {
        let harness = ClaudeCode::default();
        harness.follow(&bytes, &mut TurnFold::default());
        let _ = harness.hook_fact(&bytes, &"hook".parse().unwrap(), DateTime::UNIX_EPOCH);
    }
}

fn call(name: &str) -> Value {
    json!({"type":"assistant","message":{"id":"reply","content":[{"type":"tool_use","id":"call","name":name,"input":{"description":"watch","run_in_background":true}}]}})
}
fn result_line(result: &Value) -> Value {
    json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"call"}]},"toolUseResult":result})
}
#[test]
fn questions_plans_timeouts_and_interrupts_follow_the_turn() {
    let mut file = TurnFold::default();
    let harness = ClaudeCode::default();
    assert_eq!(
        harness
            .file_session("agent-child.jsonl".as_ref())
            .unwrap()
            .as_str(),
        "child"
    );
    feed(
        &mut file,
        json!({"type":"user","promptId":"p","turnOrigin":"human"}),
    );
    assert!(matches!(
        state_after_write(&file),
        SessionState::Working { .. }
    ));
    feed(&mut file, call("ExitPlanMode"));
    assert!(matches!(
        state_after_write(&file),
        SessionState::NeedsApproval { .. }
    ));
    feed(&mut file, result_line(&json!({})));
    let mut question = call("AskUserQuestion");
    question["message"]["content"][0]["input"] =
        json!({"questions":[{"question":"Which branch?"}]});
    feed(&mut file, question);
    assert_eq!(
        file.question(&state_after_write(&file)),
        Some("Which branch?")
    );
    assert!(matches!(
        state_after_write(&file),
        SessionState::AskedQuestion { .. }
    ));
    feed(&mut file, result_line(&json!({"afkTimeoutMs":3000})));
    assert_eq!(
        file.question(&state_after_write(&file)),
        Some("Which branch?")
    );
    assert!(matches!(
        state_after_write(&file),
        SessionState::WentOn { .. }
    ));
    feed(
        &mut file,
        json!({"type":"user","promptId":"next","turnOrigin":"human"}),
    );
    feed(
        &mut file,
        json!({"type":"user","message":{"content":"[Request interrupted by user]"}}),
    );
    assert!(matches!(
        state_after_write(&file),
        SessionState::Cancelled { .. }
    ));
    feed(
        &mut file,
        json!({"type":"assistant","agentId":"child","isSidechain":true,"apiError":"usage_limit_reached","isApiErrorMessage":true,"quotaLimits":{"resetsAt":900}}),
    );
    assert_eq!(file.parent_id().unwrap().as_str(), "parent");
    assert!(
        matches!(state_after_write(&file),SessionState::HitLimit{resets_at:Some(t),..} if t.timestamp()==900)
    );
}

#[test]
fn only_results_start_work_and_completion_or_stop_removes_it() {
    for (name, result, kind) in [
        (
            "Bash",
            json!({"backgroundTaskId":"task","backgroundOutputPath":"out"}),
            OwnWorkKind::Command,
        ),
        (
            "Agent",
            json!({"agentId":"task","status":"async_launched"}),
            OwnWorkKind::Subagent,
        ),
        ("Monitor", json!({"taskId":"task"}), OwnWorkKind::Monitor),
        ("Workflow", json!({"runId":"task"}), OwnWorkKind::Workflow),
    ] {
        let mut file = TurnFold::default();
        feed(&mut file, call(name));
        assert_eq!(file.work().count(), 0);
        feed(&mut file, result_line(&result));
        feed(
            &mut file,
            json!({"type":"assistant","message":{"stop_reason":"end_turn"}}),
        );
        assert!(
            matches!(state_after_write(&file),SessionState::OwnWork{work,..} if work.kind==kind && work.name.as_deref()==Some("watch"))
        );
        let note = "<task-notification><task-id>task</task-id><status>completed</status></task-notification>";
        for line in [
            json!({"type":"attachment","attachment":{"type":"queued_command","prompt":note}}),
            json!({"type":"user","message":{"content":note}}),
            result_line(&json!({"task_id":"task"})),
        ] {
            let mut stopped = file.clone();
            feed(&mut stopped, line);
            assert_eq!(stopped.work().count(), 0);
        }
    }
}

#[test]
fn stop_reports_scheduled_wakeups() {
    let (_, fact) = ClaudeCode::default()
        .hook_fact(
            br#"{"hook_event_name":"Stop","session_id":"session","session_crons":[{},{}]}"#,
            &"stop".parse().unwrap(),
            DateTime::UNIX_EPOCH,
        )
        .unwrap();
    assert!(matches!(fact, scry_pipeline::HookFact::Stop(_, 2)));
}

#[test]
fn a_workflow_launch_uses_the_run_id_even_when_asynchronous() {
    let mut file = TurnFold::default();
    feed(&mut file, call("Workflow"));
    feed(
        &mut file,
        result_line(&json!({"status":"async_launched","taskType":"local_workflow","runId":"run"})),
    );
    let (id, work) = file.work().next().unwrap();
    assert_eq!(work.kind, OwnWorkKind::Workflow);
    assert_eq!(id.as_str(), "run");
    feed(&mut file, result_line(&json!({"task_id":"run"})));
    assert_eq!(file.work().count(), 0);
}

#[test]
fn a_resumed_child_starts_work_again_after_its_first_reply() {
    let mut file = TurnFold::default();
    feed(
        &mut file,
        json!({"type":"assistant","agentId":"child","message":{"stop_reason":"end_turn"}}),
    );
    assert!(matches!(
        state_after_write(&file),
        SessionState::Finished { .. }
    ));
    feed(
        &mut file,
        json!({"type":"user","agentId":"child","message":{"content":"Continue"}}),
    );
    assert!(matches!(
        state_after_write(&file),
        SessionState::Working { .. }
    ));
}

#[test]
fn a_tool_hook_can_cancel_a_turn_without_an_assistant_reply() {
    let mut file = TurnFold::default();
    feed(
        &mut file,
        json!({"type":"user","promptId":"p","turnOrigin":"human"}),
    );
    feed(
        &mut file,
        json!({"type":"attachment","attachment":{"type":"hook_stopped_continuation","hookEvent":"PreToolUse"}}),
    );
    assert!(matches!(
        state_after_write(&file),
        SessionState::Cancelled { .. }
    ));
}

#[test]
fn a_headless_fork_does_not_inherit_the_originals_background_work() {
    let mut file = TurnFold::default();
    follow(
        br#"{"type":"queue-operation","timestamp":"1970-01-01T00:00:01Z"}"#,
        &mut file,
    );
    feed(&mut file, call("Bash"));
    feed(
        &mut file,
        result_line(&json!({"backgroundTaskId":"copied"})),
    );
    assert_eq!(file.work().count(), 0);
    follow(br#"{"type":"user","timestamp":"1970-01-01T00:00:02Z","promptId":"own","uuid":"own","sessionId":"fork"}"#, &mut file);
    assert!(matches!(
        state_after_write(&file),
        SessionState::Working { .. }
    ));
}

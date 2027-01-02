//! Transcript evidence for live sessions, using the stored conversation's turn boundaries.

use chrono::{DateTime, Utc};
use scry_pipeline::{Answer, FileAsk, StartedWork, TurnEnding, TurnFold};
use scry_schema::{NativeId, OwnWorkKind, StepStatus};
use serde_json::Value;

use super::Entry;
use crate::capture::{HEADLESS_FORK_COPY, update_context};

#[cfg(test)]
mod tests;

pub(crate) fn follow(line: &[u8], fold: &mut TurnFold) {
    // Request replay blobs can be megabytes. Only skip a definite top-level type.
    if let Some(rest) = line[..line.len().min(120)].strip_prefix(br#"{"type":""#)
        && let Some(end) = rest.iter().position(|&byte| byte == b'"')
        && !matches!(
            &rest[..end],
            b"user" | b"assistant" | b"system" | b"attachment" | b"queue-operation"
        )
    {
        return;
    }
    // A headless fork only copies history before its first turn.
    if fold.started().is_none() {
        update_context(line, &mut fold.context);
        if fold.context.get(&HEADLESS_FORK_COPY).is_some() {
            return;
        }
    }
    let Ok(entry) = serde_json::from_slice::<Entry<Value>>(line) else {
        return;
    };
    let Some(kind @ ("user" | "assistant" | "system" | "attachment")) = entry.kind.as_deref()
    else {
        return;
    };
    if entry
        .forked_from
        .as_ref()
        .is_some_and(super::ForkedFrom::names_the_original)
    {
        return;
    }
    if entry.ids().chain().agent.is_some() {
        fold.parent(entry.session_id.clone());
        // Sidechains have no main-chain prompt row, even when the child is working.
        if (fold.started().is_none() && matches!(kind, "user" | "assistant"))
            || (fold.ending().is_some()
                && kind == "user"
                && !entry.has_tool_result()
                && !entry.is_meta.unwrap_or(false))
        {
            fold.start(entry.timestamp, Some(scry_schema::TurnStarter::Harness));
        }
    }
    let at = entry.timestamp;
    fold.line(at);
    match kind {
        "user" => {
            if entry.is_interrupt() || entry.prompt_stop_ends_turn == Some(true) {
                fold.end(at, TurnEnding::Cancelled);
                return;
            }
            if let Some((_, by)) = entry.turn_start() {
                fold.start(at, by);
            }
            notifications(&entry.text(), fold);
            for block in entry.blocks().iter().filter(|b| b["type"] == "tool_result") {
                if let Some(call) = native(&block["tool_use_id"]) {
                    result(
                        fold,
                        at,
                        &call,
                        entry.tool_use_result.as_ref(),
                        block["is_error"] == true,
                    );
                }
            }
        }
        "assistant" if !entry.is_zero_usage_copy() && !entry.is_fork_launch() => {
            if let Some(id) = entry.message.as_ref().and_then(|m| m.id.as_ref()) {
                fold.reply(at, id);
            }
            for block in entry.blocks().iter().filter(|b| b["type"] == "tool_use") {
                tool(fold, at, block);
            }
            if entry.api_error.as_deref() == Some("usage_limit_reached") {
                let resets_at = entry
                    .quota_limits
                    .as_ref()
                    .and_then(|q| q["resetsAt"].as_i64())
                    .and_then(|t| DateTime::from_timestamp(t, 0));
                fold.end(at, TurnEnding::Limited { resets_at });
            } else if entry.is_api_error_message == Some(true) {
                fold.end(at, TurnEnding::Failed);
            } else if entry.answer_end_status() == Some(StepStatus::Ok) {
                fold.end(at, TurnEnding::Finished);
            }
        }
        "attachment" => {
            if let Some(attachment) = entry.attachment {
                follow_attachment(fold, at, attachment);
            }
        }
        _ => {}
    }
}

fn follow_attachment(fold: &mut TurnFold, at: DateTime<Utc>, attachment: super::Attachment<Value>) {
    match attachment.kind.as_str() {
        "max_turns_reached" => fold.end(at, TurnEnding::Failed),
        "hook_stopped_continuation"
            if attachment
                .hook_event
                .is_some_and(|event| event.as_str().contains("Tool")) =>
        {
            fold.end(at, TurnEnding::Cancelled);
        }
        "queued_command" => match attachment.prompt {
            Some(Value::String(text)) => notifications(&text, fold),
            Some(Value::Array(blocks)) => {
                for text in blocks.iter().filter_map(|b| b["text"].as_str()) {
                    notifications(text, fold);
                }
            }
            _ => {}
        },
        _ => {}
    }
}

fn native(id: &Value) -> Option<NativeId> {
    id.as_str()?.parse().ok()
}

fn tool(fold: &mut TurnFold, at: DateTime<Utc>, block: &Value) {
    let Some(call) = native(&block["id"]) else {
        return;
    };
    let kind = match block["name"].as_str() {
        Some("AskUserQuestion") => {
            return fold.ask(
                at,
                call,
                FileAsk::Question,
                block["input"]["questions"][0]["question"].as_str(),
            );
        }
        Some("ExitPlanMode") => return fold.ask(at, call, FileAsk::Plan, None),
        Some("Bash") => OwnWorkKind::Command,
        Some("Agent" | "Task") => OwnWorkKind::Subagent,
        Some("Monitor") => OwnWorkKind::Monitor,
        Some("Workflow") => OwnWorkKind::Workflow,
        _ => return,
    };
    let input = &block["input"];
    let name = input["description"]
        .as_str()
        .map(Into::into)
        .or_else(|| Some(input["command"].as_str()?.chars().take(80).collect()));
    fold.tool(call, kind, name);
}

fn result(
    fold: &mut TurnFold,
    at: DateTime<Utc>,
    call: &NativeId,
    result: Option<&Value>,
    failed: bool,
) {
    let answer = if result.is_some_and(|r| r.get("afkTimeoutMs").is_some()) {
        Answer::TimedOut
    } else {
        Answer::Given
    };
    fold.answer(at, call, answer);
    let tool = fold.take_tool(call);
    let Some(r) = result.filter(|_| !failed) else {
        return;
    };
    if let Some(id) = native(&r["task_id"]) {
        fold.end_work(&id);
    }
    let (kind, id) = if let Some(id) = native(&r["backgroundTaskId"]) {
        (OwnWorkKind::Command, id)
    } else if let Some((kind @ (OwnWorkKind::Monitor | OwnWorkKind::Workflow), _)) = tool
        && let Some(id) = native(&r["taskId"]).or_else(|| native(&r["runId"]))
    {
        (kind, id)
    } else if r["status"] == "async_launched" {
        (
            OwnWorkKind::Subagent,
            native(&r["agentId"]).unwrap_or_else(|| call.clone()),
        )
    } else {
        return;
    };
    let output = r["backgroundOutputPath"].as_str().map(Into::into);
    if &id != call {
        fold.task(call.clone(), id.clone());
    }
    fold.begin_work(
        id,
        StartedWork {
            kind,
            name: tool.and_then(|(_, name)| name),
            since: at,
            output,
        },
    );
}

fn notifications(text: &str, fold: &mut TurnFold) {
    for part in text.split("<task-notification>").skip(1) {
        let Some((body, _)) = part.split_once("</task-notification>") else {
            continue;
        };
        if !body.contains("<status>") {
            continue;
        }
        for tag in ["<task-id>", "<tool-use-id>"] {
            if let Some((_, tail)) = body.split_once(tag)
                && let Some((id, _)) = tail.split_once('<')
                && let Ok(id) = id.parse()
            {
                fold.end_work(&id);
            }
        }
    }
}

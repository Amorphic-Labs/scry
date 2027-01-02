//! The rollout records that affect a thread's live state.

use chrono::{DateTime, Utc};
use scry_pipeline::{Answer, FileAsk, TurnEnding, TurnFold};
use scry_schema::{MessageRole, NativeId, Relation};
use serde::Deserialize;

use super::{Message, SessionMeta, TurnAttribution, TurnError};
use crate::capture::{INHERITED_BY, TURN_ID, update_context};

#[derive(Deserialize)]
struct Line {
    timestamp: DateTime<Utc>,
    #[serde(flatten)]
    item: Record,
}

#[derive(Deserialize)]
#[serde(tag = "type", content = "payload", rename_all = "snake_case")]
enum Record {
    SessionMeta(SessionMeta),
    EventMsg(Event),
    ResponseItem(Response),
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Event {
    TaskStarted {
        turn_attribution: Option<TurnAttribution>,
    },
    TaskComplete {
        turn_id: Option<NativeId>,
        error: Option<TurnError>,
    },
    TurnAborted {
        turn_id: Option<NativeId>,
    },
    UserMessage,
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Response {
    FunctionCall {
        name: String,
        arguments: Option<serde_json::Value>,
        call_id: NativeId,
    },
    FunctionCallOutput {
        call_id: NativeId,
    },
    Message(Message),
    #[serde(other)]
    Other,
}

#[cfg(test)]
mod tests;

pub(crate) fn follow(line: &[u8], fold: &mut TurnFold) {
    update_context(line, &mut fold.context);
    let Ok(Line {
        timestamp: at,
        item,
    }) = serde_json::from_slice(line)
    else {
        return;
    };
    if let Some(thread) = fold.context.get(&INHERITED_BY)
        && !matches!(&item, Record::SessionMeta(meta) if meta.id.as_str() == thread)
    {
        return;
    }
    if let Record::EventMsg(
        Event::TaskComplete {
            turn_id: Some(id), ..
        }
        | Event::TurnAborted { turn_id: Some(id) },
    ) = &item
        && fold
            .context
            .get(&TURN_ID)
            .is_some_and(|current| current != id.as_str())
    {
        return;
    }
    fold.line(at);
    match item {
        Record::SessionMeta(meta) => {
            if let Some((parent, Relation::Subagent)) = meta.parent() {
                fold.parent(parent);
            }
        }
        Record::EventMsg(event) => match event {
            Event::TaskStarted { turn_attribution } => {
                fold.start(at, turn_attribution.and_then(TurnAttribution::starter));
            }
            Event::TaskComplete { error, .. } => {
                fold.end(at, error.map_or(TurnEnding::Finished, |e| ending(&e)));
            }
            Event::TurnAborted { .. } => fold.end(at, TurnEnding::Cancelled),
            Event::UserMessage => fold.user_message(at),
            Event::Other => {}
        },
        Record::ResponseItem(response) => match response {
            Response::FunctionCall {
                name,
                call_id,
                arguments,
            } => {
                fold.reply(at, &call_id);
                if matches!(
                    name.as_str(),
                    "request_user_input" | "request_user_input_async"
                ) {
                    let ask = if name == "request_user_input" {
                        FileAsk::Question
                    } else {
                        FileAsk::Later
                    };
                    let input = arguments.and_then(|args| match args {
                        serde_json::Value::String(text) => serde_json::from_str(&text).ok(),
                        other => Some(other),
                    });
                    fold.ask(
                        at,
                        call_id,
                        ask,
                        input
                            .as_ref()
                            .and_then(|args| args["questions"][0]["question"].as_str()),
                    );
                }
            }
            Response::FunctionCallOutput { call_id } => fold.answer(at, &call_id, Answer::Given),
            Response::Message(message) => match message.role {
                MessageRole::User if !message.is_injected() => fold.user_message(at),
                MessageRole::Assistant => {
                    if let Some(id) = message.id {
                        fold.reply(at, &id);
                    } else {
                        fold.complete_reply(at);
                    }
                }
                MessageRole::User | MessageRole::Developer | MessageRole::System => {}
            },
            Response::Other => {}
        },
    }
}

fn ending(error: &TurnError) -> TurnEnding {
    match error
        .info()
        .class
        .as_ref()
        .map(scry_schema::ErrorClass::as_str)
    {
        Some(
            "usage_limit_exceeded"
            | "api_key_spend_limit_exceeded"
            | "project_spend_limit_exceeded"
            | "organization_spend_limit_exceeded"
            | "gateway_spend_limit_exceeded",
        ) => TurnEnding::Limited { resets_at: None },
        _ => TurnEnding::Failed,
    }
}

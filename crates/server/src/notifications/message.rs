//! Stored messages contain only names and numbers. Only destinations that opt in receive the
//! masked question, added at delivery.

use std::collections::BTreeMap;

use crate::api::attention::{InboxWaitKind as WaitKind, LiveWait};
use crate::curl::Request;
use chrono::{DateTime, Utc};
use scry_schema::HarnessKind;
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::{Address, Format};
use crate::features::{MONITORS_PATH, SESSIONS_PATH};
use crate::metrics::MetricUnit;
use crate::monitors::{Alert, AlertState, AlertTarget, Monitor, OpenedAlert, Severity};

/// The group dimensions whose values are names. A monitor may group by anything its query returns,
/// a command among it, so a message leaves out the value of every other dimension.
const NAMED_DIMENSIONS: [&str; 10] = [
    "billing_kind",
    "harness",
    "loop",
    "mcp_server",
    "model",
    "reason",
    "record_kind",
    "stream",
    "tool",
    "window",
];

/// The longest name a message repeats, in characters: a monitor's name fits, and ntfy takes a
/// longer body as a file.
const NAME_CHARS_MAX: usize = 200;

/// A message: what happened, and the page of the web app that shows it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct Message {
    /// The page's path, such as `/monitors/<id>`.
    page: String,
    /// What happened.
    #[serde(flatten)]
    event: Event,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Reading {
    id: uuid::Uuid,
    severity: Severity,
    group: BTreeMap<String, String>,
    is_no_data: bool,
    value: Option<f64>,
    threshold: Option<f64>,
    unit: Option<MetricUnit>,
    fired_at: DateTime<Utc>,
    resolved_at: Option<DateTime<Utc>>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
enum Event {
    Alert {
        monitor: String,
        alerts: Vec<Reading>,
    },
    Wait {
        id: scry_schema::EventId,
        harness: HarnessKind,
        wait_kind: WaitKind,
        tool: Option<String>,
        #[serde(skip)]
        question: Option<String>,
        #[serde(skip)]
        clear: bool,
        since: DateTime<Utc>,
    },
    Test,
}

impl Message {
    pub(super) fn of_alert(monitor: &Monitor, alert: &Alert) -> Option<Self> {
        let (opened, fired_at, value, resolved_at) = match &alert.state {
            AlertState::Firing {
                alert,
                fired_at,
                value,
            } => (alert, *fired_at, *value, None),
            AlertState::Resolved {
                alert,
                fired_at,
                value,
                resolved_at,
            } => (alert, *fired_at, *value, Some(*resolved_at)),
            AlertState::Pending { .. }
            | AlertState::Ok { .. }
            | AlertState::Waiting { .. }
            | AlertState::Snoozed { .. }
            | AlertState::Disabled { .. } => return None,
        };
        let reading = Reading {
            id: opened.alert_id,
            severity: opened.severity,
            group: named_group(opened),
            is_no_data: opened.target == AlertTarget::NoData,
            value,
            threshold: monitor.condition.threshold(opened.severity),
            unit: opened.unit,
            fired_at,
            resolved_at,
        };
        Some(Self {
            page: format!("{MONITORS_PATH}/{}", monitor.id),
            event: Event::Alert {
                monitor: name_text(&monitor.name),
                alerts: vec![reading],
            },
        })
    }

    pub(super) fn of_wait(wait: &LiveWait) -> Self {
        Self {
            page: format!("{SESSIONS_PATH}/{}", wait.session_id),
            event: Event::Wait {
                id: wait.id,
                question: None,
                clear: false,
                harness: wait.harness.clone(),
                wait_kind: wait.wait_kind,
                tool: wait
                    .detail
                    .as_deref()
                    .filter(|_| wait.wait_kind == WaitKind::Permission)
                    .map(name_text),
                since: wait.since,
            },
        }
    }

    pub(super) fn test() -> Self {
        Self {
            page: "/settings".into(),
            event: Event::Test,
        }
    }

    /// The query groups only firings together or recoveries together, never two waits.
    pub(super) fn merged(mut messages: Vec<Self>) -> Self {
        let mut message = messages.pop().expect("each batch has at least one event");
        if let Event::Alert { alerts, .. } = &mut message.event {
            for other in messages {
                if let Event::Alert { alerts: rest, .. } = other.event {
                    alerts.extend(rest);
                }
            }
            alerts.sort_by(|a, b| {
                b.severity
                    .cmp(&a.severity)
                    .then_with(|| {
                        b.value
                            .partial_cmp(&a.value)
                            .unwrap_or(std::cmp::Ordering::Equal)
                    })
                    .then(a.id.cmp(&b.id))
            });
        }
        message
    }

    pub(super) const fn wait_id(&self) -> Option<scry_schema::EventId> {
        match &self.event {
            Event::Wait { id, .. } => Some(*id),
            Event::Test | Event::Alert { .. } => None,
        }
    }

    /// Add a question only for the duration of a send. Never persist it with the message.
    pub(super) fn include_question(&mut self, wait: &LiveWait) {
        if let Event::Wait {
            wait_kind: WaitKind::UserInput | WaitKind::WentOn,
            question,
            ..
        } = &mut self.event
        {
            *question = wait.detail.as_deref().map(masked).map(str::to_owned);
        }
    }

    pub(super) fn clear(&mut self) {
        if let Event::Wait { clear, .. } = &mut self.event {
            *clear = true;
        }
    }

    fn words(&self, now: DateTime<Utc>, has_link: bool) -> Words {
        match &self.event {
            Event::Test => Words {
                mark: "",
                priority: "default",
                title: "Test from scry".into(),
                text: if has_link {
                    "It works. Open it to check that its link reaches scry."
                } else {
                    "It works. No link is included because scry has no address for other devices."
                }
                .into(),
            },
            Event::Wait {
                harness,
                wait_kind,
                tool,
                question,
                since,
                ..
            } => {
                let reason = match (wait_kind, tool) {
                    (WaitKind::UserInput | WaitKind::WentOn, _) => "an answer".to_owned(),
                    (WaitKind::Permission, Some(tool)) => format!("permission to use {tool}"),
                    (WaitKind::Permission, None) => "permission".into(),
                    (WaitKind::HitLimit, _) => "a limit to reset".into(),
                };
                Words {
                    mark: "",
                    priority: "high",
                    title: format!("{} is waiting for you", harness_name(harness)),
                    text: {
                        let mut body = format!(
                            "Waited {} for {reason}",
                            duration((now - *since).num_seconds())
                        );
                        if let Some(question) = question {
                            body.push('\n');
                            body.push_str(question);
                        }
                        body
                    },
                }
            }
            Event::Alert { monitor, alerts } => {
                let first = &alerts[0];
                let (mark, priority, level) = match (first.resolved_at, first.severity) {
                    (Some(_), _) => ("🟢 ", "low", "Resolved"),
                    (None, Severity::Critical) => ("🔴 ", "high", "Critical"),
                    (None, Severity::Warning) => ("🟡 ", "default", "Warning"),
                };
                let count = alerts.len();
                let mut title = format!("{level}: {monitor}");
                if count > 1 {
                    use std::fmt::Write as _;
                    write!(title, " ({count} alerts)").expect("writing a string");
                }
                let mut lines = alerts
                    .iter()
                    .take(10)
                    .map(Reading::line)
                    .collect::<Vec<_>>();
                if count > 10 {
                    lines.push(format!("and {} more", count - 10));
                }
                if first.resolved_at.is_none() {
                    let seconds = (now - first.fired_at).num_seconds();
                    lines.push(if seconds < 60 {
                        "Fired just now".into()
                    } else {
                        format!("Fired {} ago", duration(seconds))
                    });
                }
                Words {
                    mark,
                    priority,
                    title,
                    text: lines.join("\n"),
                }
            }
        }
    }

    pub(super) fn request(
        &self,
        address: &Address,
        format: Format,
        app_url: Option<&str>,
        now: DateTime<Utc>,
    ) -> Request {
        let Words {
            mark,
            priority,
            title,
            text,
        } = self.words(now, app_url.is_some());
        let link = app_url.map(|origin| format!("{origin}{}", self.page));
        let mut url = address.url().clone();
        if let Event::Wait {
            id, clear: true, ..
        } = &self.event
        {
            url.path_segments_mut()
                .expect("HTTP path")
                .pop_if_empty()
                .push(&id.to_string())
                .push("clear");
            return Request::put(&url).header("Idempotency-Key", &id.to_string());
        }
        let request = match format {
            Format::Ntfy => {
                let request = Request::post(&url, &text)
                    .header("Content-Type", "")
                    .header("Title", &format!("{mark}{title}"))
                    .header("Priority", priority);
                match link {
                    Some(link) => request.header("Click", &link),
                    None => request,
                }
            }
            Format::Slack => {
                let title = slack(&title);
                let title = match link {
                    Some(link) => format!("<{link}|{title}>"),
                    None => title,
                };
                Request::json(
                    &url,
                    &json!({"text":format!("{mark}{title}\n{}",slack(&text)),"unfurl_links":false,"unfurl_media":false}),
                )
            }
            Format::Discord => {
                let pairs: Vec<_> = url
                    .query_pairs()
                    .filter(|(k, _)| k != "wait")
                    .map(|(k, v)| (k.into_owned(), v.into_owned()))
                    .collect();
                url.query_pairs_mut()
                    .clear()
                    .extend_pairs(pairs)
                    .append_pair("wait", "true");
                let title = discord(&title);
                let title = match link {
                    Some(link) => format!("[{title}](<{link}>)"),
                    None => title,
                };
                let content = format!("{mark}{title}\n{}", discord(&text))
                    .chars()
                    .take(2000)
                    .collect::<String>();
                Request::json(
                    &url,
                    &json!({"content":content,"allowed_mentions":{"parse":[]}}),
                )
            }
            Format::Json => {
                let mut body = json!(self.event);
                match &self.event {
                    Event::Alert { alerts, .. } => {
                        let first = &alerts[0];
                        body["event"] = json!(if first.resolved_at.is_some() {
                            "alert_resolved"
                        } else {
                            "alert_fired"
                        });
                        body["severity"] = json!(first.severity);
                    }
                    Event::Wait { since, .. } => {
                        body["waited_seconds"] = json!((now - *since).num_seconds());
                    }
                    Event::Test => {}
                }
                body["title"] = json!(title);
                body["text"] = json!(text);
                if let Some(link) = link {
                    body["link"] = json!(link);
                }
                Request::json(&url, &body)
            }
        };
        let Some(id) = self.wait_id() else {
            return request;
        };
        let request = request.header("Idempotency-Key", &id.to_string());
        if format == Format::Ntfy {
            request.header("X-Sequence-ID", &id.to_string())
        } else {
            request
        }
    }
}

struct Words {
    mark: &'static str,
    priority: &'static str,
    title: String,
    text: String,
}

fn slack(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn discord(text: &str) -> String {
    let mut escaped = String::new();
    for ch in text.chars() {
        if "\\*_~`|[]<>#".contains(ch) {
            escaped.push('\\');
        }
        escaped.push(ch);
    }
    escaped
}

impl Reading {
    fn line(&self) -> String {
        let group = self
            .group
            .iter()
            .map(|(key, value)| {
                if !NAMED_DIMENSIONS.contains(&key.as_str()) {
                    return format!("{key}: open scry to see it");
                }
                if key == "harness"
                    && let Ok(harness) = value.parse::<HarnessKind>()
                {
                    return harness_name(&harness).to_owned();
                }
                value.clone()
            })
            .collect::<Vec<_>>()
            .join(", ");
        let reading = if let Some(end) = self.resolved_at {
            format!(
                "fired for {}",
                duration((end - self.fired_at).num_seconds())
            )
        } else if self.is_no_data {
            "its query returned no data".into()
        } else if let Some(value) = self.value {
            let value = value_text(value, self.unit);
            match self.threshold {
                Some(limit) => format!("{value}, threshold {}", value_text(limit, self.unit)),
                None => value,
            }
        } else {
            "matched".into()
        };
        if group.is_empty() {
            let mut line = reading;
            if let Some(initial) = line.get_mut(..1) {
                initial.make_ascii_uppercase();
            }
            line
        } else {
            format!("{group}: {reading}")
        }
    }
}

/// The values of `opened`'s group that are names, by dimension.
fn named_group(opened: &OpenedAlert) -> BTreeMap<String, String> {
    let AlertTarget::Group { group } = &opened.target else {
        return BTreeMap::new();
    };
    group
        .iter()
        .map(|value| {
            (
                name_text(&value.dimension),
                if NAMED_DIMENSIONS.contains(&value.dimension.as_str()) {
                    name_text(&value.value)
                } else {
                    "open scry to see it".into()
                },
            )
        })
        .collect()
}

// The live feed has already applied the host's policy. Also check names originating in monitors.
fn masked(text: &str) -> &str {
    static POLICY: std::sync::LazyLock<scry_sanitizer::Policy> =
        std::sync::LazyLock::new(scry_sanitizer::Policy::local);
    if POLICY.scan(text.as_bytes()).is_empty() {
        text
    } else {
        "[redacted]"
    }
}

/// `name` as a message repeats it: on one line, since a header holds no line break, and cut to a
/// name's length.
fn name_text(name: &str) -> String {
    let cleaned: String = masked(name)
        .chars()
        .filter(|character| !character.is_control())
        .take(NAME_CHARS_MAX)
        .collect();
    masked(&cleaned).to_owned()
}

/// A harness's name as the web app shows it, or its id when it has none.
fn harness_name(harness: &HarnessKind) -> &str {
    match harness {
        HarnessKind::ClaudeCode => "Claude Code",
        HarnessKind::Codex => "Codex",
        HarnessKind::Antigravity => "Antigravity",
        HarnessKind::GrokBuild => "Grok Build",
        HarnessKind::Other(_) => harness.as_str(),
    }
}

fn duration(seconds: i64) -> String {
    if seconds < 60 {
        format!("{} s", seconds.max(0))
    } else {
        minutes_text(seconds / 60)
    }
}
fn minutes_text(minutes: i64) -> String {
    if minutes < 60 {
        format!("{minutes} min")
    } else if minutes % 60 == 0 {
        format!("{} h", minutes / 60)
    } else {
        format!("{} h {} min", minutes / 60, minutes % 60)
    }
}

/// `value` in `unit`, to two decimals.
fn value_text(value: f64, unit: Option<MetricUnit>) -> String {
    let number = |value: f64| (value * 100.0).round() / 100.0;
    match unit {
        Some(MetricUnit::NanoUsd) => format!("${:.2}", value / 1e9),
        Some(MetricUnit::Ratio) => format!("{}%", number(value * 100.0)),
        Some(MetricUnit::Percent) => format!("{}%", number(value)),
        Some(MetricUnit::Milliseconds) => format!("{} ms", number(value)),
        Some(MetricUnit::Seconds) => format!("{} s", number(value)),
        Some(MetricUnit::Hours) => format!("{} h", number(value)),
        Some(MetricUnit::Multiple) => format!("{}×", number(value)),
        Some(MetricUnit::Tokens) => format!("{} tokens", number(value)),
        Some(MetricUnit::TokensPerSecond) => format!("{} tokens/s", number(value)),
        Some(MetricUnit::Bytes) => format!("{} GiB", number(value / f64::from(1 << 30))),
        Some(MetricUnit::Count | MetricUnit::UnixSeconds) | None => number(value).to_string(),
    }
}

#[cfg(test)]
mod tests {
    use axum::http::Method;
    use serde_json::Value;

    use super::*;
    use crate::notifications::outbox::send;
    use crate::notifications::receiver::{Received, Receiver};

    const MONITOR_ID: &str = "00000000-0000-4000-8000-000000000002";
    const SESSION_ID: &str = "000000000000000000000000000000a1";

    /// The monitor `name`, critical at 90 percent and warning at 75.
    fn monitor(name: &str) -> Monitor {
        serde_json::from_value(json!({
            "id": MONITOR_ID,
            "name": name,
            "condition": {
                "kind": "threshold",
                "comparison": "at_least",
                "thresholds": {
                    "critical": { "value": 90.0, "resolve_at": null },
                    "warning": { "value": 75.0, "resolve_at": null },
                },
                "min_count": 0,
            },
            "query": {
                "source": "metric",
                "metric_id": "quota.used_percent",
                "value_name": null,
                "filters": [],
            },
            "group_by": ["harness", "window", "account", "command", "session_id"],
            "range_seconds": 900,
            "every_seconds": 60,
            "delay_seconds": 60,
            "trigger_after_runs": 1,
            "trigger_from_runs": 1,
            "on_no_data": "keep",
            "is_per_group": true,
            "disabled_until": null,
            "category": "behaviour",
            "setting_key": null,
            "description": "",
            "is_enabled": true,
            "origin": { "kind": "custom" },
        }))
        .expect("a monitor")
    }

    /// The message about `name`'s alert in the state `kind`, `state` holding what that state adds.
    fn about_alert(name: &str, target: &Value, state: &Value) -> Message {
        let mut full = json!({
            "alert_id": "00000000-0000-4000-8000-0000000000aa",
            "target": target,
            "severity": "critical",
            "unit": "percent",
            "fired_at": "2026-01-05T12:34:56Z",
            "value": 92.456,
        });
        full.as_object_mut()
            .expect("an object")
            .extend(state.as_object().expect("an object").clone());
        let alert: Alert = serde_json::from_value(json!({
            "monitor_id": MONITOR_ID,
            "name": name,
            "category": "behaviour",
            "subject": format!("monitor:{MONITOR_ID}"),
            "fingerprint": format!("monitors:{MONITOR_ID}:[]"),
            "state": full,
        }))
        .expect("an alert");
        Message::of_alert(&monitor(name), &alert).expect("it fires or resolves")
    }

    /// A group with every dimension [`monitor`] fires per, three of them not names.
    fn group() -> Value {
        let group = [
            ("harness", "codex"),
            ("window", "5h"),
            ("account", "private-account"),
            ("command", "private-command --flag"),
            ("session_id", SESSION_ID),
        ];
        json!({
            "kind": "group",
            "group": group.map(|(dimension, value)| {
                json!({ "dimension": dimension, "value": value })
            }),
        })
    }

    fn wait(kind: &str, tool: Option<&str>) -> Message {
        let wait: LiveWait = serde_json::from_value(json!({
            "id": "000000000000000000000000000000b1",
            "session_id": SESSION_ID,
            "turn_id": null,
            "harness": "claude-code",
            "wait_kind": kind, "label": "Waiting",
            "since": "2026-01-05T12:34:56Z",
            "detail": tool,
            "tool_kind": null,
            "mcp_server": null,
        }))
        .expect("a wait");
        Message::of_wait(&wait)
    }

    /// The one request that sending `message` as `format` makes.
    async fn sent(message: &Message, format: Format) -> Received {
        let receiver = Receiver::start().await;
        let address = Address::try_from(format!("{}/secret-topic", receiver.url)).expect("parses");
        send(
            &tokio_util::sync::CancellationToken::new(),
            message,
            &address,
            format,
            Some("http://localhost:4320"),
            "2026-01-05T12:35:00Z".parse().unwrap(),
        )
        .await
        .expect("arrives");
        let mut received = receiver.drain();
        assert_eq!(received.len(), 1);
        received.pop().expect("one")
    }

    fn headers(headers: &[(&str, &str)]) -> BTreeMap<String, String> {
        headers
            .iter()
            .map(|&(name, value)| (name.to_owned(), value.to_owned()))
            .collect()
    }

    #[tokio::test]
    async fn each_format_posts_the_request_its_service_reads() {
        let message = about_alert(
            "Quota window nearly used",
            &group(),
            &json!({ "kind": "firing" }),
        );
        let text = "account: open scry to see it, command: open scry to see it, Codex, session_id: open scry to see it, 5h: 92.46%, threshold 90%\nFired just now";
        let link = format!("http://localhost:4320/monitors/{MONITOR_ID}");
        assert_eq!(
            sent(&message, Format::Ntfy).await,
            Received {
                method: Method::POST,
                path: "/secret-topic".to_owned(),
                headers: headers(&[
                    ("title", "🔴 Critical: Quota window nearly used"),
                    ("priority", "high"),
                    ("click", &link),
                ]),
                body: text.to_owned(),
            }
        );

        let json_headers = headers(&[("content-type", "application/json")]);
        let slack = sent(&message, Format::Slack).await;
        assert_eq!(slack.headers, json_headers);
        assert_eq!(
            serde_json::from_str::<Value>(&slack.body).expect("JSON"),
            json!({ "text": format!("🔴 <{link}|Critical: Quota window nearly used>\n{text}"),"unfurl_links":false,"unfurl_media":false })
        );

        let discord = sent(&message, Format::Discord).await;
        assert_eq!(discord.headers, json_headers);
        assert_eq!(discord.path, "/secret-topic?wait=true");
        assert_eq!(
            serde_json::from_str::<Value>(&discord.body).unwrap(),
            json!({"content":format!("🔴 [Critical: Quota window nearly used](<{link}>)\n{}",text.replace('_',"\\_")),"allowed_mentions":{"parse":[]}})
        );
        let object = sent(&message, Format::Json).await;
        assert_eq!(object.headers, json_headers);
        assert_eq!(
            serde_json::from_str::<Value>(&object.body).expect("JSON"),
            json!({
                "title": "Critical: Quota window nearly used",
                "text": text,
                "link": link,
                "event": "alert_fired",
                "monitor": "Quota window nearly used",
                "severity": "critical",
                "alerts":[{"id":"00000000-0000-4000-8000-0000000000aa","severity":"critical","group": { "harness": "codex", "window": "5h","account":"open scry to see it","session_id":"open scry to see it","command":"open scry to see it" },
                "is_no_data": false,
                "value": 92.456,
                "threshold": 90.0,
                "unit": "percent",
                "fired_at": "2026-01-05T12:34:56Z","resolved_at":null}],
            })
        );
    }

    #[test]
    fn a_message_says_what_happened_and_when() {
        let everything = json!({ "kind": "group", "group": [] });
        let said = [
            about_alert(
                "Quota",
                &everything,
                &json!({ "kind": "firing", "severity": "warning", "value": 80.0 }),
            ),
            about_alert(
                "Quota",
                &json!({ "kind": "no_data" }),
                &json!({ "kind": "firing", "value": null }),
            ),
            about_alert(
                "Quota",
                &group(),
                &json!({ "kind": "resolved", "resolved_at": "2026-01-05T13:00:00Z" }),
            ),
            wait("permission", Some("Bash")),
            wait("permission", None),
            wait("user_input", Some("AskUserQuestion")),
            Message::test(),
        ]
        .map(|message| {
            let words = message.words("2026-01-05T12:37:21Z".parse().unwrap(), false);
            (words.title, words.text, words.priority == "high")
        });
        let expected = [
            (
                "Warning: Quota",
                "80%, threshold 75%\nFired 2 min ago",
                false,
            ),
            (
                "Critical: Quota",
                "Its query returned no data\nFired 2 min ago",
                true,
            ),
            (
                "Resolved: Quota",
                "account: open scry to see it, command: open scry to see it, Codex, session_id: open scry to see it, 5h: fired for 25 min",
                false,
            ),
            (
                "Claude Code is waiting for you",
                "Waited 2 min for permission to use Bash",
                true,
            ),
            (
                "Claude Code is waiting for you",
                "Waited 2 min for permission",
                true,
            ),
            (
                "Claude Code is waiting for you",
                "Waited 2 min for an answer",
                true,
            ),
            (
                "Test from scry",
                "It works. No link is included because scry has no address for other devices.",
                false,
            ),
        ]
        .map(|(title, text, is_urgent)| (title.to_owned(), text.to_owned(), is_urgent));
        assert_eq!(said, expected);
        assert_eq!(minutes_text(325), "5 h 25 min");
    }

    #[tokio::test]
    async fn a_name_neither_breaks_a_header_nor_calls_a_slack_channel() {
        let long = "x".repeat(300);
        let message = about_alert(
            &format!("Überlast\r\n<!channel> & {long}"),
            &json!({ "kind": "group", "group": [] }),
            &json!({ "kind": "firing" }),
        );
        let kept = "x".repeat(NAME_CHARS_MAX - "Überlast<!channel> & ".chars().count());
        assert_eq!(
            sent(&message, Format::Ntfy).await.headers["title"],
            format!("🔴 Critical: Überlast<!channel> & {kept}")
        );
        let slack: Value =
            serde_json::from_str(&sent(&message, Format::Slack).await.body).expect("JSON");
        let text = slack["text"].as_str().expect("text");
        assert!(
            text.starts_with(&format!(
                "🔴 <http://localhost:4320/monitors/{MONITOR_ID}|Critical: Überlast&lt;!channel&gt; &amp; {kept}>\n"
            )),
            "{text}"
        );
    }

    #[test]
    fn removing_controls_cannot_assemble_an_unmasked_token() {
        assert_eq!(
            name_text(&format!("gh\np_{}", "AbcD12Ef9".repeat(4))),
            "[redacted]"
        );
    }

    #[test]
    fn a_value_reads_in_its_unit() {
        let read = [
            (12_345_678_900.0, MetricUnit::NanoUsd, "$12.35"),
            (0.254, MetricUnit::Ratio, "25.4%"),
            (90.0, MetricUnit::Percent, "90%"),
            (61_234.5, MetricUnit::Milliseconds, "61234.5 ms"),
            (6_442_450_944.0, MetricUnit::Bytes, "6 GiB"),
            (1.084, MetricUnit::Multiple, "1.08×"),
            (3.0, MetricUnit::Count, "3"),
        ];
        for (value, unit, text) in read {
            assert_eq!(value_text(value, Some(unit)), text);
        }
        assert_eq!(value_text(0.5, None), "0.5");
    }
}

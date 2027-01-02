//! What Claude Code hands its status line command on standard input, and the record scry keeps
//! of the quota in it (code.claude.com/docs/en/statusline, 2.1.346).
//!
//! The quota comes from the answer to the session's last request, with no time of its own, so a
//! window's used share is rounded down: it is then never above what the usage cache reports
//! at the same moment, and can't read as a fall when the two alternate.

pub mod settings;

use chrono::{DateTime, Utc};
use scry_pipeline::Roots;
use scry_schema::{ExtId, HarnessKind, NativeId, QuotaWindow};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::capture::global_config_dir;

/// The event the record names itself by on the hook stream. Claude Code has no hook of this name.
pub(crate) const STATUS_LINE: &str = "StatusLine";

/// The fields of the input scry reads.
#[derive(Debug, Deserialize)]
pub struct StatusLine {
    session_id: NativeId,
    /// Each window's share, for a login with a plan after the session's first answer.
    #[serde(default)]
    rate_limits: Map<String, Value>,
}

/// The record of one status line run: its quota as Claude Code wrote it.
#[derive(Deserialize, Serialize)]
pub(crate) struct Record<'a> {
    #[serde(borrow)]
    hook_event_name: std::borrow::Cow<'a, str>,
    pub(crate) session_id: NativeId,
    pub(crate) account_uuid: Option<NativeId>,
    rate_limits: Map<String, Value>,
}

/// One quota window of the input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Window {
    /// The window, such as `five_hour`.
    pub name: QuotaWindow,
    /// Its used share in whole percent, rounded down.
    pub used_percent: u32,
    /// When it resets.
    pub resets_at: DateTime<Utc>,
}

impl StatusLine {
    /// The input's fields; `None` when it isn't a status line's.
    pub fn parse(input: &[u8]) -> Option<Self> {
        serde_json::from_slice(input).ok()
    }

    /// The input's quota windows.
    pub fn windows(&self) -> Vec<Window> {
        windows(&self.rate_limits)
    }

    /// Keep the original precision and extra fields of just the new windows. A single input
    /// can mix new readings with old ones.
    pub fn retain_windows(&mut self, names: &[QuotaWindow]) {
        self.rate_limits
            .retain(|key, _| names.iter().any(|name| name.as_str() == key));
    }

    /// The payload that keeps the input's quota, for the agent's hook receiver, as `account`'s.
    pub fn record(self, account: Option<NativeId>) -> Vec<u8> {
        let record = Record {
            hook_event_name: STATUS_LINE.into(),
            session_id: self.session_id,
            account_uuid: account,
            rate_limits: self.rate_limits,
        };
        serde_json::to_vec(&record).expect("JSON values serialize")
    }
}

impl Record<'_> {
    pub(crate) fn windows(&self) -> Vec<Window> {
        windows(&self.rate_limits)
    }
}

/// The windows of `rate_limits`; the server names them, and an entry without a share or a reset
/// is left out.
fn windows(rate_limits: &Map<String, Value>) -> Vec<Window> {
    rate_limits
        .iter()
        .filter_map(|(name, window)| {
            let used = window.get("used_percentage")?.as_f64()?.floor();
            let resets_at = window.get("resets_at")?.as_i64()?;
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "checked to be a small whole number"
            )]
            let used_percent = (0.0..=1_000.0).contains(&used).then_some(used as u32)?;
            Some(Window {
                name: name.parse().ok()?,
                used_percent,
                resets_at: DateTime::from_timestamp(resets_at, 0)?,
            })
        })
        .collect()
}

/// The account logged in to Claude Code under `roots`; `None` when its config names none.
pub fn account(roots: &Roots) -> Option<NativeId> {
    #[derive(Deserialize)]
    struct Config {
        #[serde(rename = "oauthAccount")]
        account: Account,
    }
    #[derive(Deserialize)]
    struct Account {
        #[serde(rename = "accountUuid")]
        uuid: NativeId,
    }
    let owner = ExtId::from(&HarnessKind::ClaudeCode);
    let file = roots
        .resolve(&owner, &global_config_dir())
        .join(".claude.json");
    let config: Config = serde_json::from_slice(&std::fs::read(file).ok()?).ok()?;
    Some(config.account.uuid)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn the_record_keeps_the_quota_as_written_and_nothing_else_of_the_input() {
        let limits = json!({
            "five_hour": { "used_percentage": 23.9, "resets_at": 1_793_650_000 },
            "seven_day": { "used_percentage": 0, "resets_at": 1_794_000_000, "later": true },
            "closed": null,
            "odd": { "used_percentage": -1, "resets_at": 1_794_000_000 },
        });
        let input = json!({
            "session_id": "s-1", "cwd": "/work/demo", "session_name": "Rename the helper",
            "cost": { "total_cost_usd": 1.5 }, "rate_limits": limits,
        });
        let line = StatusLine::parse(input.to_string().as_bytes()).expect("parses");
        let windows = line.windows();
        let window = |name: &str, used_percent, at| Window {
            name: name.parse().expect("a window"),
            used_percent,
            resets_at: DateTime::from_timestamp(at, 0).expect("a time"),
        };
        assert_eq!(
            windows,
            [
                window("five_hour", 23, 1_793_650_000),
                window("seven_day", 0, 1_794_000_000)
            ]
        );
        let record = line.record("a-1".parse().ok());
        assert_eq!(
            serde_json::from_slice::<Value>(&record).expect("JSON"),
            json!({
                "hook_event_name": "StatusLine", "session_id": "s-1", "account_uuid": "a-1",
                "rate_limits": limits,
            })
        );
    }

    #[test]
    fn a_login_without_a_plan_hands_no_window() {
        let line = StatusLine::parse(br#"{"session_id":"s-1"}"#).expect("parses");
        assert_eq!(line.windows(), []);
        assert!(StatusLine::parse(b"not JSON").is_none());
    }

    proptest::proptest! {
        #[test]
        fn no_input_panics(input in ".*", used in proptest::num::f64::ANY, at in proptest::num::i64::ANY) {
            let _ = StatusLine::parse(input.as_bytes());
            let limits = json!({ "five_hour": { "used_percentage": used, "resets_at": at } });
            let Value::Object(limits) = limits else { unreachable!() };
            let _ = windows(&limits);
        }
    }
}

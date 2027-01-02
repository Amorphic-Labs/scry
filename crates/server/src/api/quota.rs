//! quota's endpoints: `GET /quota/route-hint`, whose logins the MCP tool `get_status` also gives,
//! and `GET /quota/extra-usage`.

use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use chrono::{DateTime, TimeDelta, Utc};
use scry_feature_quota::{self as quota, extra_usage_states, latest_readings, route_options};
use scry_query::TimeRange;
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

use scry_schema::{HarnessKind, QuotaWindow};

use super::Params;
use crate::caller::Caller;
use crate::{App, Problem};

/// How far back a login's latest readings are read: a seven-day window's whole period and a day.
pub(super) const READINGS_DAYS: u32 = 8;

/// How far back an account's extra-usage readings are read: a monthly billing period and a day.
const EXTRA_USAGE_DAYS: u32 = 32;

/// What a route hint is asked about.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct RouteHintParams {
    /// The harness the task would run on; absent to compare every harness.
    #[param(value_type = Option<String>)]
    pub(crate) harness: Option<HarnessKind>,
}

/// Which harness and login to run the next task on, per task and never pooling subscriptions.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub(crate) struct RouteHint {
    /// The options, best first: each one login, never two logins' quota summed.
    pub(crate) options: Vec<RouteOption>,
    /// How many days before now each login's latest readings are read from: a login with no
    /// reading in them has no option.
    pub(crate) readings_days: u32,
}

/// How close a window is to stopping its login's work, with what each case knows.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum Tightness {
    /// It lasts until it resets at the current rate, isn't being used up, or runs out with no
    /// reset known.
    Lasts {
        /// Hours from now until it runs out at the recent rate; null when no rate shows it being
        /// used up.
        #[schema(required = true)]
        runway_hours: Option<f64>,
        /// When it resets; null while it isn't open or once it has reset since its reading.
        #[schema(required = true)]
        resets_at: Option<DateTime<Utc>>,
    },
    /// It runs out at the current rate before it resets.
    RunsOutBeforeReset {
        /// Hours from now until it runs out at the recent rate.
        runway_hours: f64,
        /// When it resets.
        resets_at: DateTime<Utc>,
    },
    /// It is used up until it resets.
    UsedUp {
        /// When it resets; null while no reset is known.
        #[schema(required = true)]
        resets_at: Option<DateTime<Utc>>,
    },
    /// Its reading projected that it runs out by now, and no newer reading shows the use since,
    /// so its rate since that reading is unknown.
    RunwayUnknown {
        /// When it resets; null while it isn't open.
        #[schema(required = true)]
        resets_at: Option<DateTime<Utc>>,
    },
}

impl From<quota::Tightness> for Tightness {
    fn from(tightness: quota::Tightness) -> Self {
        match tightness {
            quota::Tightness::Lasts {
                runway_hours,
                resets_at,
            } => Self::Lasts {
                runway_hours,
                resets_at,
            },
            quota::Tightness::RunsOutBeforeReset {
                runway_hours,
                resets_at,
            } => Self::RunsOutBeforeReset {
                runway_hours,
                resets_at,
            },
            quota::Tightness::UsedUp { resets_at } => Self::UsedUp { resets_at },
            quota::Tightness::RunwayUnknown { resets_at } => Self::RunwayUnknown { resets_at },
        }
    }
}

/// One window of a login, judged as of now: a window whose reset has passed starts over, and
/// runway counts from now.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub(crate) struct WindowOutlook {
    /// The window, such as `five_hour`.
    #[schema(value_type = String)]
    pub(crate) window: QuotaWindow,
    /// How close it is to stopping work.
    pub(crate) tightness: Tightness,
    /// Its used share now, 0 to 100: 0 once it has reset since its reading; null when its sample
    /// holds none.
    #[schema(required = true)]
    pub(crate) used_percent: Option<f64>,
}

impl From<quota::WindowOutlook> for WindowOutlook {
    fn from(outlook: quota::WindowOutlook) -> Self {
        let quota::WindowOutlook {
            window,
            used_percent,
            tightness,
        } = outlook;
        Self {
            window,
            tightness: tightness.into(),
            used_percent,
        }
    }
}

/// One harness and login a task could run on: every window it has, judged as of now, and the
/// tightest of them, which ranks it.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub(crate) struct RouteOption {
    /// The harness, such as `claude-code`.
    #[schema(value_type = String)]
    pub(crate) harness: HarnessKind,
    /// The login's account, as the harness names it; null when unknown.
    #[schema(required = true)]
    pub(crate) account: Option<String>,
    /// The account's email, from its OTel calls; null when none names one.
    #[schema(required = true)]
    pub(crate) email: Option<String>,
    /// Its tightest window.
    pub(crate) tightest: WindowOutlook,
    /// Every window of the login, the tightest included, by name.
    pub(crate) windows: Vec<WindowOutlook>,
    /// Why this option ranks where it does, for a person.
    pub(crate) reason: String,
}

impl From<quota::RouteOption> for RouteOption {
    fn from(option: quota::RouteOption) -> Self {
        let reason = option.reason();
        let tightest = option.tightest().clone().into();
        let windows = option
            .windows()
            .iter()
            .cloned()
            .map(WindowOutlook::from)
            .collect();
        let quota::RouteOption {
            harness,
            account,
            email,
            ..
        } = option;
        Self {
            harness,
            account,
            email,
            tightest,
            windows,
            reason,
        }
    }
}

/// Ranks where to run the next task by each login's quota runway.
#[utoipa::path(
    get,
    path = "/api/v0/quota/route-hint",
    tag = "quota",
    params(RouteHintParams),
    responses(
        (status = 200, description = "The options, best first", body = RouteHint),
        (status = 400, description = "A parameter doesn't parse", body = Problem, content_type = "application/problem+json"),
        (status = 500, description = "The query failed", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "ClickHouse is busy: send the request again after its `retry_after` seconds", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(crate) async fn route_hint(
    State(app): State<Arc<App>>,
    caller: Caller,
    Params(RouteHintParams { harness }): Params<RouteHintParams>,
) -> Result<Json<RouteHint>, Problem> {
    app.reader_tenant(caller).await?;
    #[expect(
        clippy::disallowed_methods,
        reason = "a route hint judges each login's windows as of now"
    )]
    let now = Utc::now();
    let range = TimeRange::new(now - TimeDelta::days(READINGS_DAYS.into()), now)
        .map_err(Problem::internal)?;
    let readings = app
        .stores
        .clickhouse
        .fetch(&latest_readings(range))
        .await
        .map_err(Problem::internal)?;
    let readings = readings
        .into_iter()
        .filter(|reading| harness.as_ref().is_none_or(|kind| reading.harness == *kind))
        .collect();
    let options = route_options(readings, now)
        .into_iter()
        .map(RouteOption::from)
        .collect();
    Ok(Json(RouteHint {
        options,
        readings_days: READINGS_DAYS,
    }))
}

/// Each Claude Code account's extra-usage state, so a counter the usage cache stopped sending
/// reads as "off" with its reason rather than as no data.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct ExtraUsage {
    /// Each account's state at its latest reading, by account.
    pub(crate) accounts: Vec<ExtraUsageState>,
    /// How many days before now readings are read from: an account with no reading in them is
    /// absent, and a state held through all of them has no `since`.
    pub(crate) readings_days: u32,
}

/// A Claude Code account's extra-usage state at its latest reading, each field as the usage cache
/// states it; null when the reading holds none.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct ExtraUsageState {
    /// The login's account, as Claude Code names it; null when unknown.
    #[schema(required = true)]
    pub(crate) account: Option<String>,
    /// Whether extra usage is switched on.
    #[schema(required = true)]
    pub(crate) is_enabled: Option<bool>,
    /// Why extra usage is off, as the server spells it, such as `org_level_disabled_until`.
    #[schema(required = true)]
    pub(crate) disabled_reason: Option<String>,
    /// Whether the spend limit is reached.
    #[schema(required = true)]
    pub(crate) is_spend_limit_reached: Option<bool>,
    /// Whether the person switched extra usage off themselves.
    #[schema(required = true)]
    pub(crate) is_user_disabled: Option<bool>,
    /// The monthly limit, in cents.
    #[schema(required = true)]
    pub(crate) monthly_limit_cents: Option<u64>,
    /// The currency, such as `USD`.
    #[schema(required = true)]
    pub(crate) currency: Option<String>,
    /// The first reading in this state; null when every reading of the last `readings_days` is
    /// in it, so it held since before them.
    #[schema(required = true)]
    pub(crate) since: Option<DateTime<Utc>>,
    /// When the provider computed the latest reading.
    pub(crate) fetched_at: DateTime<Utc>,
}

impl From<quota::ExtraUsageState> for ExtraUsageState {
    fn from(state: quota::ExtraUsageState) -> Self {
        let quota::ExtraUsageState {
            account,
            is_enabled,
            disabled_reason,
            is_spend_limit_reached,
            is_user_disabled,
            monthly_limit_cents,
            currency,
            since,
            fetched_at,
        } = state;
        Self {
            account,
            is_enabled,
            disabled_reason,
            is_spend_limit_reached,
            is_user_disabled,
            monthly_limit_cents,
            currency,
            since,
            fetched_at,
        }
    }
}

/// Reads whether each Claude Code account's extra usage is on, why not, and since when.
#[utoipa::path(
    get,
    path = "/api/v0/quota/extra-usage",
    tag = "quota",
    responses(
        (status = 200, description = "Each account's extra-usage state", body = ExtraUsage),
        (status = 500, description = "The query failed", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "ClickHouse is busy: send the request again after its `retry_after` seconds", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(crate) async fn extra_usage(
    State(app): State<Arc<App>>,
    caller: Caller,
) -> Result<Json<ExtraUsage>, Problem> {
    app.reader_tenant(caller).await?;
    #[expect(
        clippy::disallowed_methods,
        reason = "the state is each account's latest reading up to now"
    )]
    let now = Utc::now();
    let range = TimeRange::new(now - TimeDelta::days(EXTRA_USAGE_DAYS.into()), now)
        .map_err(Problem::internal)?;
    let states = app
        .stores
        .clickhouse
        .fetch(&extra_usage_states(range))
        .await
        .map_err(Problem::internal)?;
    Ok(Json(ExtraUsage {
        accounts: states.into_iter().map(ExtraUsageState::from).collect(),
        readings_days: EXTRA_USAGE_DAYS,
    }))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn an_option_sends_each_windows_case_with_its_runway_and_reset() {
        let resets_at: DateTime<Utc> = "2026-01-01T14:00:00Z".parse().expect("an RFC 3339 time");
        let outlook = |window: &str, used_percent, tightness| quota::WindowOutlook {
            window: window.parse().expect("a window name"),
            used_percent,
            tightness,
        };
        let used_up = outlook(
            "seven_day",
            Some(100.0),
            quota::Tightness::UsedUp {
                resets_at: Some(resets_at),
            },
        );
        let option = quota::RouteOption::new(
            HarnessKind::Codex,
            Some("acct-a".to_owned()),
            None,
            vec![
                outlook(
                    "five_hour",
                    Some(70.0),
                    quota::Tightness::RunsOutBeforeReset {
                        runway_hours: 1.5,
                        resets_at,
                    },
                ),
                outlook(
                    "one_day",
                    None,
                    quota::Tightness::Lasts {
                        runway_hours: Some(30.0),
                        resets_at: None,
                    },
                ),
                outlook(
                    "one_year",
                    Some(40.0),
                    quota::Tightness::RunwayUnknown {
                        resets_at: Some(resets_at),
                    },
                ),
                used_up,
            ],
        )
        .expect("an option with windows");
        let used_up = json!({
            "window": "seven_day",
            "tightness": { "kind": "used_up", "resets_at": "2026-01-01T14:00:00Z" },
            "used_percent": 100.0,
        });
        assert_eq!(
            serde_json::to_value(RouteOption::from(option)).expect("serializes"),
            json!({
                "harness": "codex",
                "account": "acct-a",
                "email": null,
                "tightest": used_up,
                "windows": [
                    {
                        "window": "five_hour",
                        "tightness": {
                            "kind": "runs_out_before_reset",
                            "runway_hours": 1.5,
                            "resets_at": "2026-01-01T14:00:00Z",
                        },
                        "used_percent": 70.0,
                    },
                    {
                        "window": "one_day",
                        "tightness": { "kind": "lasts", "runway_hours": 30.0, "resets_at": null },
                        "used_percent": null,
                    },
                    {
                        "window": "one_year",
                        "tightness": {
                            "kind": "runway_unknown",
                            "resets_at": "2026-01-01T14:00:00Z",
                        },
                        "used_percent": 40.0,
                    },
                    used_up,
                ],
                "reason": "its seven_day window is used up until 2026-01-01T14:00:00+00:00",
            })
        );
    }

    #[test]
    fn an_extra_usage_state_sends_why_it_is_off_and_since_when() {
        let at = |text: &str| text.parse::<DateTime<Utc>>().expect("an RFC 3339 time");
        let state = quota::ExtraUsageState {
            account: Some("acct-a".to_owned()),
            is_enabled: Some(false),
            disabled_reason: Some("org_level_disabled_until".to_owned()),
            is_spend_limit_reached: Some(true),
            is_user_disabled: Some(false),
            monthly_limit_cents: None,
            currency: Some("USD".to_owned()),
            since: Some(at("2026-01-01T03:00:00Z")),
            fetched_at: at("2026-01-01T04:00:00Z"),
        };
        assert_eq!(
            serde_json::to_value(ExtraUsageState::from(state)).expect("serializes"),
            json!({
                "account": "acct-a",
                "is_enabled": false,
                "disabled_reason": "org_level_disabled_until",
                "is_spend_limit_reached": true,
                "is_user_disabled": false,
                "monthly_limit_cents": null,
                "currency": "USD",
                "since": "2026-01-01T03:00:00Z",
                "fetched_at": "2026-01-01T04:00:00Z",
            })
        );
    }
}

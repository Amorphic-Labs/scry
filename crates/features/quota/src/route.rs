//! Where to run the next task: each login's windows judged as of now, and the logins ranked by
//! their tightest window, per task and never pooling subscriptions.

use std::cmp::Ordering;
use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use scry_query::{CompiledQuery, RANGE_END_SQL, RANGE_START_SQL, TimeRange};
use scry_schema::{HarnessKind, QuotaWindow};
use serde::Deserialize;

use crate::readings::{EXTRA_USAGE_WINDOW, readings_sql};

/// A window's latest reading in a range.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LatestReading {
    /// The harness whose login it is.
    pub harness: HarnessKind,
    /// The login's account; null when unknown.
    pub account: Option<String>,
    /// The account's email; null when no OTel call names one.
    pub email: Option<String>,
    /// The window, such as `five_hour`.
    pub window: QuotaWindow,
    /// The used share, 0 to 100; null when the sample holds none.
    pub used_percent: Option<f64>,
    /// Hours from the reading until the window runs out at the current rate; null when that rate
    /// isn't positive.
    pub runway_hours: Option<f64>,
    /// When the window resets; null while it isn't open.
    pub resets_at: Option<DateTime<Utc>>,
    /// When the provider computed the reading.
    pub fetched_at: DateTime<Utc>,
}

/// Each window's latest reading of every login of the tenant over `range`, sorted by harness,
/// account and window.
pub fn latest_readings(range: TimeRange) -> CompiledQuery<LatestReading> {
    CompiledQuery::over(
        range,
        format!(
            "SELECT harness, account, window, latest.1 AS email, latest.2 AS used_percent, \
                latest.3 AS runway_hours, latest.4 AS resets_at, latest.5 AS fetched_at \
             FROM (SELECT assumeNotNull(harness) AS harness, account, \
                    assumeNotNull(window) AS window, \
                    argMax(tuple(email, used_percent, runway_hours, resets_at, ts), ts) AS latest \
                FROM {} WHERE window != '{EXTRA_USAGE_WINDOW}' \
                AND ts >= {RANGE_START_SQL} AND ts < {RANGE_END_SQL} \
                GROUP BY harness, account, window) \
             ORDER BY harness, account, window",
            readings_sql()
        ),
        Vec::new(),
    )
}

/// How close a window is to stopping its login's work as of now, with what each case knows.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Tightness {
    /// Used up until it resets at `resets_at`; null while no reset is known.
    UsedUp {
        /// When it resets.
        resets_at: Option<DateTime<Utc>>,
    },
    /// Runs out at the current rate `runway_hours` from now, before it resets at `resets_at`.
    RunsOutBeforeReset {
        /// Hours from now until it runs out.
        runway_hours: f64,
        /// When it resets.
        resets_at: DateTime<Utc>,
    },
    /// Lasts until it resets at the current rate, isn't being used up, or runs out with no reset
    /// known.
    Lasts {
        /// Hours from now until it runs out at the current rate; null when no rate shows it being
        /// used up.
        runway_hours: Option<f64>,
        /// When it resets; null while it isn't open or once it has reset since its reading.
        resets_at: Option<DateTime<Utc>>,
    },
    /// Its reading projected that it runs out by now, and no newer reading shows the use since,
    /// so its rate since that reading is unknown.
    RunwayUnknown {
        /// When it resets; null while it isn't open.
        resets_at: Option<DateTime<Utc>>,
    },
}

/// One window of a login, judged as of now.
#[derive(Clone, Debug, PartialEq)]
pub struct WindowOutlook {
    /// The window, such as `five_hour`.
    pub window: QuotaWindow,
    /// Its used share now, 0 to 100: 0 once it has reset since its reading; null when its
    /// reading holds none.
    pub used_percent: Option<f64>,
    /// How close it is to stopping work.
    pub tightness: Tightness,
}

impl WindowOutlook {
    /// `reading`'s window as of `now`: a window whose reset has passed starts over, and runway
    /// counts from `now`. A runway the reading's age has used up is unknown, not 0: no newer
    /// reading shows the use it projected.
    fn from_reading(reading: LatestReading, now: DateTime<Utc>) -> Self {
        let LatestReading {
            window,
            used_percent,
            runway_hours,
            resets_at,
            fetched_at,
            ..
        } = reading;
        if resets_at.is_some_and(|at| at <= now) {
            return Self {
                window,
                used_percent: Some(0.0),
                tightness: Tightness::Lasts {
                    runway_hours: None,
                    resets_at: None,
                },
            };
        }
        if used_percent.is_some_and(|used| used >= 100.0) {
            return Self {
                window,
                used_percent,
                tightness: Tightness::UsedUp { resets_at },
            };
        }
        let age_hours = (now - fetched_at).as_seconds_f64() / 3600.0;
        let runway_hours = runway_hours.map(|hours| hours - age_hours);
        let tightness = match (runway_hours, resets_at) {
            (Some(runway_hours), _) if runway_hours <= 0.0 => {
                Tightness::RunwayUnknown { resets_at }
            }
            (Some(runway_hours), Some(resets_at))
                if runway_hours * 3600.0 < (resets_at - now).as_seconds_f64() =>
            {
                Tightness::RunsOutBeforeReset {
                    runway_hours,
                    resets_at,
                }
            }
            _ => Tightness::Lasts {
                runway_hours,
                resets_at,
            },
        };
        Self {
            window,
            used_percent,
            tightness,
        }
    }

    /// How `self` compares with `other` by how soon it stops work, tighter first: used up, then
    /// running out, then lasting or of unknown runway; a used-up window by its later reset, one
    /// running out by its shorter runway, and one that lasts or whose runway is unknown by its
    /// higher used share; then by name.
    fn cmp_tighter(&self, other: &Self) -> Ordering {
        use Tightness::{Lasts, RunsOutBeforeReset, RunwayUnknown, UsedUp};
        let by_tightness = match (self.tightness, other.tightness) {
            (UsedUp { resets_at }, UsedUp { resets_at: other }) => other.cmp(&resets_at),
            (UsedUp { .. }, RunsOutBeforeReset { .. } | Lasts { .. } | RunwayUnknown { .. })
            | (RunsOutBeforeReset { .. }, Lasts { .. } | RunwayUnknown { .. }) => Ordering::Less,
            (RunsOutBeforeReset { .. } | Lasts { .. } | RunwayUnknown { .. }, UsedUp { .. })
            | (Lasts { .. } | RunwayUnknown { .. }, RunsOutBeforeReset { .. }) => Ordering::Greater,
            (
                RunsOutBeforeReset { runway_hours, .. },
                RunsOutBeforeReset {
                    runway_hours: other,
                    ..
                },
            ) => runway_hours.total_cmp(&other),
            // A reading with no used share ranks as an unused window.
            (Lasts { .. } | RunwayUnknown { .. }, Lasts { .. } | RunwayUnknown { .. }) => other
                .used_percent
                .unwrap_or(0.0)
                .total_cmp(&self.used_percent.unwrap_or(0.0)),
        };
        by_tightness.then_with(|| self.window.cmp(&other.window))
    }
}

/// One login a task could run on: every window it has, judged as of now, the tightest of which
/// ranks it.
#[derive(Clone, Debug, PartialEq)]
pub struct RouteOption {
    /// The harness.
    pub harness: HarnessKind,
    /// The login's account; null when unknown.
    pub account: Option<String>,
    /// The account's email; null when unknown.
    pub email: Option<String>,
    /// Every window of the login, by name; never empty.
    windows: Vec<WindowOutlook>,
}

impl RouteOption {
    /// The option of `harness`'s `account` over its `windows`; `None` when it has none.
    pub fn new(
        harness: HarnessKind,
        account: Option<String>,
        email: Option<String>,
        mut windows: Vec<WindowOutlook>,
    ) -> Option<Self> {
        if windows.is_empty() {
            return None;
        }
        windows.sort_by(|a, b| a.window.cmp(&b.window));
        Some(Self {
            harness,
            account,
            email,
            windows,
        })
    }

    /// Every window of the login, by name.
    pub fn windows(&self) -> &[WindowOutlook] {
        &self.windows
    }

    /// The window that ranks the login: the one that stops its work soonest.
    pub fn tightest(&self) -> &WindowOutlook {
        self.windows
            .iter()
            .min_by(|a, b| a.cmp_tighter(b))
            .expect("an option has a window, as `new` checks")
    }

    /// Why the option ranks where it does, for a person.
    pub fn reason(&self) -> String {
        let WindowOutlook {
            window,
            used_percent,
            tightness,
        } = self.tightest();
        let used = used_percent.map_or_else(
            || "with no used share".to_owned(),
            |used| format!("{used:.0}% used"),
        );
        match tightness {
            Tightness::UsedUp {
                resets_at: Some(at),
            } => format!("its {window} window is used up until {}", at.to_rfc3339()),
            Tightness::UsedUp { resets_at: None } => format!("its {window} window is used up"),
            Tightness::RunsOutBeforeReset { runway_hours, .. } => format!(
                "its {window} window is {used} and runs out in {runway_hours:.1} h at the current \
                 rate, before it resets"
            ),
            Tightness::Lasts {
                runway_hours: Some(runway_hours),
                resets_at: None,
            } => format!(
                "its tightest window, {window}, is {used} and runs out in {runway_hours:.1} h at \
                 the current rate, with no reset known"
            ),
            Tightness::Lasts {
                runway_hours: Some(_),
                resets_at: Some(_),
            } => format!(
                "its tightest window, {window}, is {used} and lasts until it resets at the \
                 current rate"
            ),
            Tightness::Lasts {
                runway_hours: None, ..
            } => format!("its tightest window, {window}, is {used} and isn't being used up"),
            Tightness::RunwayUnknown { .. } => format!(
                "its tightest window, {window}, is {used}, and its rate since its last reading is \
                 unknown"
            ),
        }
    }
}

/// A login's email and windows, as [`route_options`] gathers them.
struct LoginWindows {
    email: Option<String>,
    windows: Vec<WindowOutlook>,
}

/// The logins `readings` name, each with every window judged as of `now`, ranked best first by
/// their tightest window.
///
/// Logins that last or whose runway is unknown, by lower used share, come before those running
/// out, and those before used-up ones. Each login is one option of its own: no option sums two
/// accounts' quota, since a task runs on one login.
pub fn route_options(readings: Vec<LatestReading>, now: DateTime<Utc>) -> Vec<RouteOption> {
    let mut logins: BTreeMap<(HarnessKind, Option<String>), LoginWindows> = BTreeMap::new();
    for reading in readings {
        // The map owns each login's key, so a reading's harness and account are copied.
        let login = logins
            .entry((reading.harness.clone(), reading.account.clone()))
            .or_insert_with(|| LoginWindows {
                email: reading.email.clone(),
                windows: Vec::new(),
            });
        login
            .windows
            .push(WindowOutlook::from_reading(reading, now));
    }
    let mut options: Vec<RouteOption> = logins
        .into_iter()
        .filter_map(|((harness, account), LoginWindows { email, windows })| {
            RouteOption::new(harness, account, email, windows)
        })
        .collect();
    // The loosest login first; the map's order breaks ties, so the ranking is stable.
    options.sort_by(|a, b| b.tightest().cmp_tighter(a.tightest()));
    options
}

#[cfg(test)]
mod tests {
    use chrono::TimeDelta;

    use super::*;

    fn now() -> DateTime<Utc> {
        "2026-01-01T12:00:00Z".parse().expect("an RFC 3339 time")
    }

    fn hours(n: i64) -> DateTime<Utc> {
        now() + TimeDelta::hours(n)
    }

    fn reading(
        account: &str,
        window: &str,
        used: f64,
        runway: Option<f64>,
        resets_in: i64,
    ) -> LatestReading {
        LatestReading {
            harness: HarnessKind::ClaudeCode,
            account: Some(account.to_owned()),
            email: None,
            window: window.parse().expect("a window name"),
            used_percent: Some(used),
            runway_hours: runway,
            resets_at: Some(hours(resets_in)),
            fetched_at: now(),
        }
    }

    /// The tightest window of `reading`'s login alone, as of [`now`].
    fn judged(reading: LatestReading) -> WindowOutlook {
        let [option] =
            <[RouteOption; 1]>::try_from(route_options(vec![reading], now())).expect("one login");
        option.tightest().clone()
    }

    #[test]
    fn two_accounts_are_two_options_never_one_pooled_quota() {
        let options = route_options(
            vec![
                reading("a", "five_hour", 60.0, None, 2),
                reading("b", "five_hour", 60.0, None, 2),
            ],
            now(),
        );
        assert_eq!(options.len(), 2);
        assert!(
            options
                .iter()
                .all(|option| option.tightest().used_percent == Some(60.0))
        );
    }

    #[test]
    fn a_login_is_judged_by_its_tightest_window_and_carries_every_window() {
        let options = route_options(
            vec![
                reading("a", "seven_day", 80.0, Some(3.0), 48),
                reading("a", "five_hour", 20.0, None, 2),
            ],
            now(),
        );
        let [option] = options.as_slice() else {
            panic!("one login: {options:?}");
        };
        assert_eq!(
            *option.tightest(),
            WindowOutlook {
                window: "seven_day".parse().expect("a window name"),
                used_percent: Some(80.0),
                tightness: Tightness::RunsOutBeforeReset {
                    runway_hours: 3.0,
                    resets_at: hours(48),
                },
            }
        );
        assert_eq!(
            option
                .windows()
                .iter()
                .map(|window| (window.window.as_str(), window.tightness))
                .collect::<Vec<_>>(),
            [
                (
                    "five_hour",
                    Tightness::Lasts {
                        runway_hours: None,
                        resets_at: Some(hours(2)),
                    }
                ),
                ("seven_day", option.tightest().tightness),
            ]
        );
    }

    // Logins that last rank by their lower used share, and a runway the reading's age has used
    // up ranks with them; those running out by their longer runway, and used-up ones by their
    // earlier reset.
    #[test]
    fn logins_that_last_rank_before_those_running_out_and_used_up_ones_last() {
        // A runway the reading's age has used up ranks among the logins that last, by its used
        // share, between the idle and the busy one.
        let unknown_runway = LatestReading {
            fetched_at: hours(-2),
            ..reading("unknown-runway", "five_hour", 30.0, Some(1.0), 3)
        };
        let options = route_options(
            vec![
                reading("used-up-later", "five_hour", 100.0, Some(0.0), 3),
                reading("used-up", "five_hour", 100.0, Some(0.0), 1),
                reading("runs-out-sooner", "five_hour", 80.0, Some(1.0), 5),
                reading("runs-out", "five_hour", 70.0, Some(2.0), 5),
                unknown_runway,
                reading("busy", "five_hour", 50.0, Some(9.0), 3),
                reading("idle", "five_hour", 10.0, None, 3),
            ],
            now(),
        );
        assert_eq!(
            options
                .iter()
                .map(|option| option.account.as_deref())
                .collect::<Vec<_>>(),
            [
                Some("idle"),
                Some("unknown-runway"),
                Some("busy"),
                Some("runs-out"),
                Some("runs-out-sooner"),
                Some("used-up"),
                Some("used-up-later"),
            ]
        );
        assert_eq!(
            options[5].tightest().tightness,
            Tightness::UsedUp {
                resets_at: Some(hours(1))
            }
        );
    }

    #[test]
    fn a_login_with_no_window_is_no_option() {
        assert_eq!(
            RouteOption::new(HarnessKind::Codex, None, None, Vec::new()),
            None
        );
    }

    #[test]
    fn a_window_whose_reset_has_passed_starts_over() {
        assert_eq!(
            judged(reading("a", "five_hour", 100.0, Some(0.0), -1)),
            WindowOutlook {
                window: "five_hour".parse().expect("a window name"),
                used_percent: Some(0.0),
                tightness: Tightness::Lasts {
                    runway_hours: None,
                    resets_at: None,
                },
            }
        );
    }

    // Fetched at 10:00 at 70% with 3 h of runway, it runs out at 13:00, before its 14:00 reset.
    #[test]
    fn runway_counts_from_now_not_from_the_reading() {
        let stale = LatestReading {
            fetched_at: hours(-2),
            ..reading("a", "five_hour", 70.0, Some(3.0), 2)
        };
        assert_eq!(
            judged(stale).tightness,
            Tightness::RunsOutBeforeReset {
                runway_hours: 1.0,
                resets_at: hours(2),
            }
        );
    }

    // A reading 4 h old projected 3 h of runway: no newer reading shows that use, so the runway
    // is unknown rather than 0 h.
    #[test]
    fn a_runway_the_readings_age_has_used_up_is_unknown() {
        let stale = LatestReading {
            fetched_at: hours(-4),
            ..reading("a", "five_hour", 30.0, Some(3.0), 48)
        };
        let window = judged(stale.clone());
        assert_eq!(
            window.tightness,
            Tightness::RunwayUnknown {
                resets_at: Some(hours(48)),
            }
        );
        assert_eq!(window.used_percent, Some(30.0));
        let at_its_runway = LatestReading {
            fetched_at: hours(-3),
            ..stale
        };
        assert!(matches!(
            judged(at_its_runway).tightness,
            Tightness::RunwayUnknown { .. }
        ));
    }

    #[test]
    fn the_reason_names_the_tightest_windows_case() {
        let reason = |reading| route_options(vec![reading], now())[0].reason();
        let used_up_without_reset = LatestReading {
            resets_at: None,
            ..reading("a", "five_hour", 100.0, Some(0.0), 0)
        };
        let unknown_runway = LatestReading {
            fetched_at: hours(-2),
            ..reading("a", "five_hour", 95.0, Some(1.0), 3)
        };
        let runway_without_reset = LatestReading {
            resets_at: None,
            ..reading("a", "five_hour", 50.0, Some(9.0), 3)
        };
        assert_eq!(
            [
                reason(reading("a", "five_hour", 100.0, Some(0.0), 1)),
                reason(used_up_without_reset),
                reason(reading("a", "five_hour", 70.0, Some(1.5), 3)),
                reason(reading("a", "five_hour", 50.0, Some(9.0), 3)),
                reason(reading("a", "five_hour", 10.0, None, 3)),
                reason(unknown_runway),
                reason(runway_without_reset),
            ],
            [
                "its five_hour window is used up until 2026-01-01T13:00:00+00:00",
                "its five_hour window is used up",
                "its five_hour window is 70% used and runs out in 1.5 h at the current rate, \
                 before it resets",
                "its tightest window, five_hour, is 50% used and lasts until it resets at the \
                 current rate",
                "its tightest window, five_hour, is 10% used and isn't being used up",
                "its tightest window, five_hour, is 95% used, and its rate since its last reading \
                 is unknown",
                "its tightest window, five_hour, is 50% used and runs out in 9.0 h at the current \
                 rate, with no reset known",
            ]
        );
    }
}

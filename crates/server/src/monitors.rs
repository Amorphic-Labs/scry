//! Monitors and their alerts: a monitor is a query scry runs on a schedule, over a registry
//! metric or SQL of its own, which fires an alert per group that crosses a threshold or per row
//! it matches. This module holds the monitor and alert API, the preview of a query's rows, the
//! runner loop and the read of the alerts Attention's inbox lists.

pub(crate) mod backtest;
pub(crate) mod match_history;
mod runner;
#[cfg(test)]
mod stored_tests;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::str::FromStr;
use std::sync::{Arc, OnceLock};

use axum::Json;
use axum::extract::rejection::JsonRejection;
use axum::extract::{FromRequestParts, Path, State};
use axum::http::request::Parts;
use axum::http::{HeaderName, StatusCode, header};
use chrono::{DateTime, TimeDelta, Utc};
use scry_query::{
    ColumnName, CompileError, CompiledQuery, DimensionFilter, MetricDef, MetricQuery, MetricValue,
    PAGE_SIZE_MAX, Page, PageSize, Param, ParamValue, QueryShape, Registry, Statement, TENANT_SQL,
    TimeRange,
};
use scry_schema::{
    InboxFingerprint, InboxItem, InboxProducer, MetricId, ReadStats, SessionId, SubjectRef,
    TenantId,
};
use scry_store::server::mcp::SqlLimits;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

#[cfg(test)]
pub(crate) use runner::run_tenant;
pub(crate) use runner::spawn as spawn_runner;

use crate::api::{InvalidPageTokenError, PageParams, Params, next_page};
use crate::caller::Caller;
use crate::counter::UsageRead;
use crate::metrics::{MetricUnit, counted};
use crate::problem::FieldError;
use crate::{App, Problem, ProblemKind};

/// The longest range, run period or delay a monitor may take: Postgres keeps each as an `integer`.
const SECONDS_MAX: u32 = i32::MAX.cast_unsigned();
/// The shortest run period a monitor may take: how often the runner looks for due monitors.
const EVERY_SECONDS_MIN: u32 = runner::TICK_SECONDS;
/// The most runs a monitor's trigger may count.
const TRIGGER_RUNS_MAX: u32 = 12;
/// The largest minimum count a monitor may take: wire integers stay within 2^53, which TypeScript
/// reads exactly.
const MIN_COUNT_MAX: u64 = (1 << 53) - 1;
/// The longest name a monitor may take, so Postgres's unique index on names holds it in one entry.
const NAME_LENGTH_MAX: usize = 200;

/// Which side of a threshold crosses; a value equal to the threshold crosses.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Comparison {
    /// Fires while the value is at or above the threshold.
    AtLeast,
    /// Fires while the value is at or below the threshold.
    AtMost,
}

impl Comparison {
    /// Whether `value` meets `threshold` from the firing side; a value that isn't a finite
    /// number never does.
    fn is_met(self, value: f64, threshold: f64) -> bool {
        value.is_finite()
            && match self {
                Self::AtLeast => value >= threshold,
                Self::AtMost => value <= threshold,
            }
    }

    /// Whether `value` has come back past `resolve_at` from the firing side, so an alert at that
    /// level ends; a value that isn't a finite number has.
    fn is_past(self, value: f64, resolve_at: f64) -> bool {
        !value.is_finite()
            || match self {
                Self::AtLeast => value < resolve_at,
                Self::AtMost => value > resolve_at,
            }
    }

    /// Its stored and wire spelling.
    const fn as_str(self) -> &'static str {
        match self {
            Self::AtLeast => "at_least",
            Self::AtMost => "at_most",
        }
    }
}

/// How urgent an alert is; Attention's "Needs you" holds every critical one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    /// Worth a look.
    Warning,
    /// Needs a person.
    Critical,
}

impl Severity {
    /// Its stored and wire spelling.
    const fn as_str(self) -> &'static str {
        match self {
            Self::Warning => "warning",
            Self::Critical => "critical",
        }
    }
}

/// One level of a threshold monitor: where a group starts to cross it, and where it stops.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Level {
    /// The value a group crosses at, in the query's unit.
    pub(crate) value: f64,
    /// The value an open alert at this level must come back past to end it; null for `value`
    /// itself.
    #[schema(required = true)]
    pub(crate) resolve_at: Option<f64>,
}

impl Level {
    /// Where an alert at this level ends.
    fn resolves_at(self) -> f64 {
        self.resolve_at.unwrap_or(self.value)
    }
}

/// A threshold monitor's levels, at least one of them, parsed from [`ThresholdLevels`].
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "ThresholdLevels", into = "ThresholdLevels")]
pub(crate) enum Thresholds {
    /// A critical level alone.
    Critical(Level),
    /// A warning level alone.
    Warning(Level),
    /// Both levels.
    Both {
        /// The critical level.
        critical: Level,
        /// The warning level.
        warning: Level,
    },
}

/// A threshold monitor's levels, at least one of them: a group fires at the highest level it
/// crosses, and an open alert stays at a level until its value comes back past that level's
/// `resolve_at`. A parse refuses neither level set.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
#[schema(as = Thresholds)]
struct ThresholdLevels {
    /// The critical level; null for none.
    #[schema(required = true)]
    critical: Option<Level>,
    /// The warning level, on the quiet side of the critical one when both are set; null for
    /// none.
    #[schema(required = true)]
    warning: Option<Level>,
}

/// Thresholds that set neither level.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("`thresholds` sets a critical or a warning level")]
struct NoLevelError;

impl TryFrom<ThresholdLevels> for Thresholds {
    type Error = NoLevelError;

    fn try_from(levels: ThresholdLevels) -> Result<Self, NoLevelError> {
        match (levels.critical, levels.warning) {
            (Some(critical), Some(warning)) => Ok(Self::Both { critical, warning }),
            (Some(critical), None) => Ok(Self::Critical(critical)),
            (None, Some(warning)) => Ok(Self::Warning(warning)),
            (None, None) => Err(NoLevelError),
        }
    }
}

impl From<Thresholds> for ThresholdLevels {
    fn from(thresholds: Thresholds) -> Self {
        let (critical, warning) = match thresholds {
            Thresholds::Critical(critical) => (Some(critical), None),
            Thresholds::Warning(warning) => (None, Some(warning)),
            Thresholds::Both { critical, warning } => (Some(critical), Some(warning)),
        };
        Self { critical, warning }
    }
}

impl Thresholds {
    /// The levels, highest first.
    fn levels(self) -> impl Iterator<Item = (Severity, Level)> {
        let ThresholdLevels { critical, warning } = self.into();
        [
            critical.map(|level| (Severity::Critical, level)),
            warning.map(|level| (Severity::Warning, level)),
        ]
        .into_iter()
        .flatten()
    }

    /// The severity of a group with no open alert at `value`: the highest level it crosses.
    fn entered(self, comparison: Comparison, value: f64) -> Option<Severity> {
        self.levels()
            .find(|(_, level)| comparison.is_met(value, level.value))
            .map(|(severity, _)| severity)
    }

    /// The severity of an alert open at `open` once its value is `value`: the highest level it
    /// crosses, or a level no higher than `open` that it hasn't come back past; `None` once it
    /// is past them all.
    fn held(self, comparison: Comparison, value: f64, open: Severity) -> Option<Severity> {
        self.levels()
            .find(|&(severity, level)| {
                comparison.is_met(value, level.value)
                    || (severity <= open && !comparison.is_past(value, level.resolves_at()))
            })
            .map(|(severity, _)| severity)
    }

    /// The highest level set, which a no-data alert takes.
    const fn top(self) -> Severity {
        match self {
            Self::Critical(_) | Self::Both { .. } => Severity::Critical,
            Self::Warning(_) => Severity::Warning,
        }
    }
}

/// What a monitor watches, which says where its alerts show.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum MonitorCategory {
    /// The agents' behaviour, such as quota, errors, tools and spend; shown in Attention.
    Behaviour,
    /// scry losing, or about to lose, records; shown in Attention.
    DataLoss,
    /// A harness setup that hides data; shown in Attention and listed as a setup check.
    Setup,
    /// scry's own resources; shown on pipeline health only.
    Resource,
}

impl MonitorCategory {
    /// Its stored and wire spelling.
    const fn as_str(self) -> &'static str {
        match self {
            Self::Behaviour => "behaviour",
            Self::DataLoss => "data_loss",
            Self::Setup => "setup",
            Self::Resource => "resource",
        }
    }
}

/// What a monitor does on a run that returns no row for an open alert.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum OnNoData {
    /// Leaves the alert as it is, for a reading whose source stopped.
    Keep,
    /// Ends it, for a count or a rate, where no row means nothing to count.
    Resolve,
    /// Ends it, and while the query returns no row at all, opens the monitor's no-data alert,
    /// which fires on the trigger's count of empty runs and resolves when rows return.
    Alert,
}

impl OnNoData {
    /// Its stored and wire spelling.
    const fn as_str(self) -> &'static str {
        match self {
            Self::Keep => "keep",
            Self::Resolve => "resolve",
            Self::Alert => "alert",
        }
    }
}

/// A metric dimension and one of its values: a monitor's equality filter, or one dimension of the
/// group a firing belongs to.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct DimensionValue {
    /// The metric dimension, or SQL column, the value belongs to.
    pub(crate) dimension: String,
    /// The text the dimension or column holds.
    pub(crate) value: String,
}

/// A group's dimension values, in its monitor's `group_by` order; empty for a monitor with no
/// `group_by`. The API types spell it out, since utoipa names an alias's schema for its target.
pub(crate) type Group = Vec<DimensionValue>;

/// Whose data a monitor watches, and so who holds it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum MonitorScope {
    /// The tenant's own: every tenant holds its own copy.
    Tenant,
    /// The install's own, such as its cursors, collector, disks and ClickHouse: the install's
    /// operator, its first tenant, alone holds it, so one install alert fires once.
    Install,
}

/// Where a monitor came from; `kind` names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum MonitorOrigin {
    /// scry seeded it. Its query, name and other definition are scry's; a person may change its
    /// parameters, thresholds, schedule, no-data setting, on/off and snooze, and reset them, but
    /// not delete it.
    Builtin {
        /// Whether a person changed it from scry's definition, which a reset restores.
        is_edited: bool,
        /// Whose data it watches.
        scope: MonitorScope,
    },
    /// A person made it; it watches the tenant's own data.
    Custom,
}

/// When a monitor's group or row crosses, and how urgent its alert is: per group past a
/// threshold, or per row its query returns; `kind` names it.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum MonitorCondition {
    /// Each group whose value crosses one of `thresholds`' levels fires, at the highest one, as
    /// Axiom's threshold monitors do.
    Threshold {
        /// Which side of the thresholds crosses.
        comparison: Comparison,
        /// Its critical and warning levels, at least one of them.
        #[schema(value_type = ThresholdLevels)]
        thresholds: Thresholds,
        /// The fewest samples, the records a group's value comes from, before it may fire; 0
        /// for no minimum.
        #[schema(maximum = 9_007_199_254_740_991_u64)]
        min_count: u64,
    },
    /// Each row the query returns fires, keyed by its `group_by` columns, as Axiom's match
    /// monitors do.
    Match {
        /// The severity of its alerts.
        severity: Severity,
    },
}

impl MonitorCondition {
    /// Its kind's stored and wire spelling, the `kind` tag.
    const fn kind(self) -> &'static str {
        match self {
            Self::Threshold { .. } => "threshold",
            Self::Match { .. } => "match",
        }
    }

    /// The value an alert at `severity` crosses; `None` for a match monitor, and for a level that
    /// isn't set.
    pub(crate) fn threshold(self, severity: Severity) -> Option<f64> {
        match self {
            Self::Threshold { thresholds, .. } => thresholds
                .levels()
                .find(|&(level, _)| level == severity)
                .map(|(_, level)| level.value),
            Self::Match { .. } => None,
        }
    }
}

/// What a monitor's query reads; `source` names it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "source", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum MonitorQuery {
    /// A registry metric, one row per group.
    Metric {
        /// The registry id of the metric it reads.
        #[schema(value_type = String)]
        metric_id: MetricId,
        /// Which of the metric's values it reads, such as `p95`; null for the metric's only
        /// value.
        #[schema(required = true)]
        value_name: Option<String>,
        /// Equality filters on the metric's dimensions, all of which must hold.
        filters: Vec<DimensionValue>,
    },
    /// One ClickHouse SELECT over the views and tables `query_sql` reads, run as its reader with
    /// each of its parameters bound; the views read the run's range, which scry sends as the
    /// settings `SQL_scry_from` and `SQL_scry_to`. A threshold monitor's rows name a `value`
    /// column, and a `samples` column when it has a minimum count.
    Sql {
        /// The statement, without a FORMAT clause.
        sql: String,
        /// The values of its placeholders, one per name.
        parameters: Vec<SqlParameter>,
    },
}

/// The value of one typed placeholder of a monitor's SQL, such as `{repeats:UInt32}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct SqlParameter {
    /// Its name, as the placeholder spells it.
    pub(crate) name: String,
    /// Its ClickHouse type, as the placeholder spells it, such as `UInt32`.
    pub(crate) r#type: String,
    /// Its value, as ClickHouse reads the type's text, such as `5`.
    pub(crate) value: String,
    /// The value it was seeded with, which a reset restores.
    pub(crate) default: String,
}

/// The live state a built-in monitor requires of a session.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RequiredState {
    Working,
}

/// A monitor: a query, the groups it fires per, when a group or row is crossing, and when it runs
/// and fires, after Axiom's monitor fields.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Monitor {
    /// Only live runs require the session to be in this state. Backtests ignore it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) requires_state: Option<RequiredState>,
    /// The monitor's id.
    pub(crate) id: Uuid,
    /// Its name, for a person; unique among the tenant's monitors.
    pub(crate) name: String,
    /// Whether it fires per group past a threshold or per row its query returns, and at what
    /// level.
    pub(crate) condition: MonitorCondition,
    /// What it reads.
    pub(crate) query: MonitorQuery,
    /// The dimensions, or for a SQL query the columns, it fires per: one alert for each
    /// combination of their values that crosses; empty for one alert over all of the rows.
    pub(crate) group_by: Vec<String>,
    /// The range the query reads, ending `delay_seconds` before each run.
    #[schema(minimum = 1, maximum = 2_147_483_647)]
    pub(crate) range_seconds: u32,
    /// How often it runs.
    #[schema(minimum = 10, maximum = 2_147_483_647)]
    pub(crate) every_seconds: u32,
    /// How long before a run its range ends, so late exports land first; 60 by default, the
    /// harnesses' slowest export interval.
    #[schema(maximum = 2_147_483_647)]
    pub(crate) delay_seconds: u32,
    /// How many of its last `trigger_from_runs` runs a group must cross on to fire; equal to
    /// `trigger_from_runs` to fire only once a group has crossed throughout.
    #[schema(minimum = 1, maximum = 12)]
    pub(crate) trigger_after_runs: u32,
    /// How many of its latest runs the trigger counts, this one included.
    #[schema(minimum = 1, maximum = 12)]
    pub(crate) trigger_from_runs: u32,
    /// What an open alert does on a run that returns no row for it: for a threshold monitor,
    /// no row for its group; for a match monitor, no row at all.
    pub(crate) on_no_data: OnNoData,
    /// Whether each group holds an alert of its own; off, the monitor holds one alert, keyed by
    /// the monitor alone and open while any group crosses, at the furthest value.
    pub(crate) is_per_group: bool,
    /// When a snooze ends; until then it isn't run. Null, or past, when it isn't snoozed.
    #[schema(required = true)]
    pub(crate) disabled_until: Option<DateTime<Utc>>,
    /// What it watches, which says where its alerts show.
    pub(crate) category: MonitorCategory,
    /// The harness setting a `setup` monitor is about, as its setting check names it
    /// (`OTEL_LOG_TOOL_DETAILS`, `otel.log_user_prompt`), whose description the harness gives;
    /// null for every other category.
    #[schema(required = true)]
    pub(crate) setting_key: Option<String>,
    /// What an alert means and how to fix it; empty when the name says enough.
    pub(crate) description: String,
    /// Whether it runs.
    pub(crate) is_enabled: bool,
    /// Whether scry seeded it, and if so whose data it watches and whether a person edited it.
    pub(crate) origin: MonitorOrigin,
}

/// Every monitor.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub(crate) struct MonitorList {
    /// The monitors, by name.
    pub(crate) monitors: Vec<Monitor>,
}

/// A monitor to create or replace.
#[derive(Clone, Debug, PartialEq, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct NewMonitor {
    /// Its name, for a person; unique among the tenant's monitors.
    pub(crate) name: String,
    /// Whether it fires per group past a threshold or per row its query returns, and at what
    /// level.
    pub(crate) condition: MonitorCondition,
    /// What it reads; an unknown metric is refused, except on a monitor that keeps the metric,
    /// value, filters and groups it has, so a built-in monitor waiting for its metric can still
    /// be edited.
    pub(crate) query: MonitorQuery,
    /// The dimensions or columns it fires per, each named once.
    pub(crate) group_by: Vec<String>,
    /// The range the query reads.
    #[schema(minimum = 1, maximum = 2_147_483_647)]
    pub(crate) range_seconds: u32,
    /// How often it runs.
    #[schema(minimum = 10, maximum = 2_147_483_647)]
    pub(crate) every_seconds: u32,
    /// How long before a run its range ends.
    #[schema(maximum = 2_147_483_647)]
    pub(crate) delay_seconds: u32,
    /// How many of its last `trigger_from_runs` runs a group must cross on to fire.
    #[schema(minimum = 1, maximum = 12)]
    pub(crate) trigger_after_runs: u32,
    /// How many of its latest runs the trigger counts, at most 12.
    #[schema(minimum = 1, maximum = 12)]
    pub(crate) trigger_from_runs: u32,
    /// What an open alert does on a run that returns no row for it.
    pub(crate) on_no_data: OnNoData,
    /// Whether each group holds an alert of its own.
    pub(crate) is_per_group: bool,
    /// When a snooze ends; null when it isn't snoozed.
    #[schema(required = true)]
    pub(crate) disabled_until: Option<DateTime<Utc>>,
    /// What it watches.
    pub(crate) category: MonitorCategory,
    /// The harness setting a `setup` monitor is about; null for every other category.
    #[schema(required = true)]
    pub(crate) setting_key: Option<String>,
    /// What an alert means and how to fix it; empty when the name says enough.
    pub(crate) description: String,
    /// Whether it runs.
    pub(crate) is_enabled: bool,
}

/// A monitor's state, or one of its groups'. The live feed's `alert` event carries one for each
/// firing and resolution.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct Alert {
    /// The id of the monitor the alert belongs to.
    pub monitor_id: Uuid,
    /// The monitor's name.
    pub name: String,
    /// What it watches, which says where the alert shows.
    pub(crate) category: MonitorCategory,
    /// What the alert is about, as the inbox mutes it: the monitor, `monitor:<id>`.
    #[schema(value_type = String)]
    pub(crate) subject: SubjectRef,
    /// The alert's inbox fingerprint: `monitors`, the monitor's id, then its group as JSON or
    /// `no_data`, joined by `:`; it never holds a window or a version, so an acknowledgement
    /// keyed on it holds while the group fires again. Null for a monitor-wide state.
    #[schema(value_type = Option<String>, required = true)]
    pub(crate) fingerprint: Option<InboxFingerprint>,
    /// Where it stands.
    pub state: AlertState,
}

impl Alert {
    /// `monitor`'s alert in `state`.
    fn of(monitor: &Monitor, state: AlertState) -> Self {
        let fingerprint = state.opened().map(|alert| {
            let key = match &alert.target {
                AlertTarget::NoData => "no_data".to_owned(),
                AlertTarget::Group { group } => json_text(group),
            };
            InboxFingerprint::new(InboxProducer::Monitors, format!("{}:{key}", monitor.id))
                .expect("a key starts with its monitor's id")
        });
        Self {
            monitor_id: monitor.id,
            name: monitor.name.clone(),
            category: monitor.category,
            subject: SubjectRef::monitor(monitor.id),
            fingerprint,
            state,
        }
    }

    /// The alert as an inbox item, once it fired: about its monitor, then the session its group
    /// names; `None` for a state that never fired.
    pub(crate) fn to_inbox_item(&self) -> Option<InboxItem> {
        let (opened, opened_at, resolved_at) = match &self.state {
            AlertState::Firing {
                alert: opened,
                fired_at,
                ..
            } => (opened, *fired_at, None),
            AlertState::Resolved {
                alert: opened,
                fired_at,
                resolved_at,
                ..
            } => (opened, *fired_at, Some(*resolved_at)),
            AlertState::Pending { .. }
            | AlertState::Ok { .. }
            | AlertState::Waiting { .. }
            | AlertState::Snoozed { .. }
            | AlertState::Disabled { .. } => return None,
        };
        let fingerprint = self.fingerprint.clone()?;
        // A match monitor keys its rows by their columns; one named `session_id` names the session.
        let session_id: Option<SessionId> = match &opened.target {
            AlertTarget::Group { group } => group
                .iter()
                .find(|value| value.dimension == "session_id")
                .and_then(|value| value.value.parse().ok()),
            AlertTarget::NoData => None,
        };
        Some(InboxItem {
            id: opened.alert_id.into(),
            fingerprint,
            other_subjects: vec![self.subject.clone()],
            session_id,
            title: self.name.clone().into(),
            is_urgent: opened.severity == Severity::Critical,
            opened_at,
            resolved_at,
        })
    }
}

/// What an alert is about; `kind` names it.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum AlertTarget {
    /// The monitor's no-data alert, open while its query returns no row.
    NoData,
    /// One of the monitor's groups, or a match monitor's row by its `group_by` columns.
    Group {
        /// The group's dimension values, in the monitor's `group_by` order; empty for a
        /// monitor that isn't per group.
        group: Vec<DimensionValue>,
    },
}

/// What an alert that opened holds in each of its states: pending, firing and resolved.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct OpenedAlert {
    /// The alert's id, which it keeps from pending to resolved.
    pub(crate) alert_id: Uuid,
    /// What it is about: a group, or the monitor's query returning no row.
    pub(crate) target: AlertTarget,
    /// How urgent it is: the level a threshold monitor's group crosses, which may rise and
    /// fall while the alert stays open, or a match monitor's severity.
    pub severity: Severity,
    /// What the state's value counts; null for a SQL query, or once the monitor's metric isn't
    /// registered.
    #[schema(required = true)]
    pub(crate) unit: Option<MetricUnit>,
}

/// Where a monitor, or one of its groups, stands; `kind` names the state.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AlertState {
    /// The group crosses, and hasn't yet on enough of the monitor's runs.
    Pending {
        /// What the alert holds in every state.
        #[serde(flatten)]
        alert: OpenedAlert,
        /// The first run it crossed on.
        pending_since: DateTime<Utc>,
        /// The value at the latest run it crossed; null for a match monitor.
        #[schema(required = true)]
        value: Option<f64>,
    },
    /// The group has crossed on enough of the monitor's runs.
    Firing {
        /// What the alert holds in every state.
        #[serde(flatten)]
        alert: OpenedAlert,
        /// When it started.
        fired_at: DateTime<Utc>,
        /// The value at the latest run it crossed; null for a match monitor.
        #[schema(required = true)]
        value: Option<f64>,
    },
    /// The group fired and stopped crossing.
    Resolved {
        /// What the alert holds in every state.
        #[serde(flatten)]
        alert: OpenedAlert,
        /// When it started.
        fired_at: DateTime<Utc>,
        /// When it ended.
        resolved_at: DateTime<Utc>,
        /// The value at the last run it crossed; null for a match monitor.
        #[schema(required = true)]
        value: Option<f64>,
    },
    /// It runs, and no group is open.
    Ok {
        /// The monitor's last change.
        since: DateTime<Utc>,
    },
    /// Its metric isn't registered, or lacks a dimension the monitor names, so it never runs.
    Waiting {
        /// The monitor's last change.
        since: DateTime<Utc>,
    },
    /// A person snoozed it, so it isn't run until the snooze ends.
    Snoozed {
        /// The monitor's last change.
        since: DateTime<Utc>,
        /// When the snooze ends.
        until: DateTime<Utc>,
    },
    /// A person turned it off, so it never runs.
    Disabled {
        /// The monitor's last change.
        since: DateTime<Utc>,
    },
}

impl AlertState {
    /// Where the state sorts in a list: firing first, then pending, resolved, ok, waiting,
    /// snoozed and disabled.
    const fn rank(&self) -> u8 {
        match self {
            Self::Firing { .. } => 0,
            Self::Pending { .. } => 1,
            Self::Resolved { .. } => 2,
            Self::Ok { .. } => 3,
            Self::Waiting { .. } => 4,
            Self::Snoozed { .. } => 5,
            Self::Disabled { .. } => 6,
        }
    }

    /// The alert that opened, which a monitor-wide state has none of.
    const fn opened(&self) -> Option<&OpenedAlert> {
        match self {
            Self::Pending { alert, .. }
            | Self::Firing { alert, .. }
            | Self::Resolved { alert, .. } => Some(alert),
            Self::Ok { .. }
            | Self::Waiting { .. }
            | Self::Snoozed { .. }
            | Self::Disabled { .. } => None,
        }
    }

    /// What an alert is about; `None` for a monitor-wide state.
    fn target(&self) -> Option<&AlertTarget> {
        self.opened().map(|alert| &alert.target)
    }
}

/// How a run went; `kind` names it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum RunStatus {
    /// It judged every group and wrote every change.
    Ok,
    /// The query failed, so the alerts stayed as they were.
    QueryFailed {
        /// ClickHouse's message, or what else failed.
        error: String,
    },
    /// The query's rows gave no one value per group, lacked a column the monitor reads, or
    /// passed the most a run reads, so no group crossed.
    RowsUnfit {
        /// Why the rows didn't fit.
        error: String,
    },
    /// An alert's write failed; the next run tries it again.
    WriteFailed,
}

impl RunStatus {
    /// The status as `core_monitor_run` keeps it, in its `status` and `error` columns.
    fn from_columns(kind: RunStatusKind, error: String) -> Self {
        match kind {
            RunStatusKind::Ok => Self::Ok,
            RunStatusKind::QueryFailed => Self::QueryFailed { error },
            RunStatusKind::RowsUnfit => Self::RowsUnfit { error },
            RunStatusKind::WriteFailed => Self::WriteFailed,
        }
    }

    /// Its kind, the `kind` tag and the `status` column.
    const fn kind(&self) -> RunStatusKind {
        match self {
            Self::Ok => RunStatusKind::Ok,
            Self::QueryFailed { .. } => RunStatusKind::QueryFailed,
            Self::RowsUnfit { .. } => RunStatusKind::RowsUnfit,
            Self::WriteFailed => RunStatusKind::WriteFailed,
        }
    }

    /// Its `error` column: the message of a failed query or of unfit rows, else empty.
    fn into_error(self) -> String {
        match self {
            Self::QueryFailed { error } | Self::RowsUnfit { error } => error,
            Self::Ok | Self::WriteFailed => String::new(),
        }
    }
}

/// How a run went, without its message: `core_monitor_run`'s `status` column.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RunStatusKind {
    /// See [`RunStatus::Ok`].
    Ok,
    /// See [`RunStatus::QueryFailed`].
    QueryFailed,
    /// See [`RunStatus::RowsUnfit`].
    RowsUnfit,
    /// See [`RunStatus::WriteFailed`].
    WriteFailed,
}

impl RunStatusKind {
    /// Its stored and wire spelling.
    const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::QueryFailed => "query_failed",
            Self::RowsUnfit => "rows_unfit",
            Self::WriteFailed => "write_failed",
        }
    }
}

/// A group that crossed on a run, with its value.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct CrossingGroup {
    /// The group, or a match monitor's row by its `group_by` columns.
    pub(crate) group: Vec<DimensionValue>,
    /// The level it crossed, or a match monitor's severity.
    pub(crate) severity: Severity,
    /// Its value; null for a match monitor.
    #[schema(required = true)]
    pub(crate) value: Option<f64>,
}

impl CrossingGroup {
    /// The crossing groups of a stored run, from the JSON its runner wrote; an error when the
    /// text isn't today's format.
    fn parse_list(text: &str) -> Result<Vec<Self>, serde_json::Error> {
        serde_json::from_str(text)
    }
}

/// One run of a monitor.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct MonitorRun {
    /// When it was due, which with the monitor names the run.
    pub(crate) scheduled_at: DateTime<Utc>,
    /// When it ran.
    pub(crate) ran_at: DateTime<Utc>,
    /// The range it read: its start, included.
    pub(crate) range_start: DateTime<Utc>,
    /// The range's end, excluded.
    pub(crate) range_end: DateTime<Utc>,
    /// How it went, with ClickHouse's message when its query failed and why its rows didn't fit
    /// when they didn't.
    pub(crate) status: RunStatus,
    /// How many groups, or a match monitor's rows by key, the query returned.
    pub(crate) groups_returned: u32,
    /// The groups that crossed, with their values; one group with no dimensions when the
    /// monitor isn't per group.
    pub(crate) crossing: Vec<CrossingGroup>,
    /// The monitor's firing alerts after it.
    pub(crate) alert_ids: Vec<Uuid>,
    /// What ClickHouse reported reading for its query; null when it reported nothing, as for a
    /// query that failed.
    #[schema(required = true)]
    pub(crate) read: Option<ReadStatsBody>,
}

/// A page of a monitor's runs, newest first, and when the next is due.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub(crate) struct MonitorRunList {
    /// The monitor's runs on this page, newest first.
    pub(crate) runs: Vec<MonitorRun>,
    /// When the next run is due; null before the monitor's first.
    #[schema(required = true)]
    pub(crate) next_run_at: Option<DateTime<Utc>>,
    /// The token of the next page; null on the last.
    #[schema(required = true)]
    pub(crate) next_page_token: Option<String>,
}

/// A query to run over a range: a monitor editor's preview, or the Query page's records SQL.
#[derive(Clone, Debug, PartialEq, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct QueryRequest {
    /// What to run: a registry metric or one ClickHouse SELECT.
    pub(crate) query: MonitorQuery,
    /// The dimensions a metric query keeps, one row per group of them, as a monitor's
    /// `group_by`: none keeps none, so its one row merges every group, and dropping one its
    /// metric requires is refused. A SQL query's rows come as its SQL returns them.
    #[serde(default)]
    pub(crate) group_by: Vec<String>,
    /// The range's start, included.
    pub(crate) range_start: DateTime<Utc>,
    /// The range's end, excluded.
    pub(crate) range_end: DateTime<Utc>,
}

/// The rows a query returns over a range, and what ClickHouse read for them.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
#[schema(as = QueryResult)]
pub(crate) struct QueryAnswerBody {
    /// The column names, in the query's order: the dimensions a metric query keeps, then
    /// `samples` and `value`.
    pub(crate) columns: Vec<String>,
    /// Each column's ClickHouse type, such as `DateTime64(9, 'UTC')`, in the order of `columns`:
    /// a metric query's dimensions are `String`, `samples` is `UInt64` and `value` is
    /// `Nullable(Float64)`.
    pub(crate) column_types: Box<[Box<str>]>,
    /// Each row's values in the order of `columns`. A `FixedString` value, alone or in a
    /// `Nullable`, `LowCardinality` or `Array`, is its bytes as lowercase hex, as an `event_id`
    /// reads everywhere else; any other string's bytes that aren't UTF-8 read as U+FFFD.
    pub(crate) rows: Vec<Vec<serde_json::Value>>,
    /// Whether rows past the request's row or byte limit, or an MCP answer's byte budget, were
    /// dropped.
    pub(crate) is_truncated: bool,
    /// What ClickHouse reported reading, up to where the answer was cut when it was; null when
    /// it reported nothing.
    #[schema(required = true)]
    pub(crate) read: Option<ReadStatsBody>,
}

/// What ClickHouse reported reading for a query: its own counts, never an estimate.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
#[schema(as = ReadStats)]
pub(crate) struct ReadStatsBody {
    /// The rows it read.
    #[schema(maximum = 9_007_199_254_740_991_u64)]
    pub(crate) rows_read: u64,
    /// The bytes it read, uncompressed.
    #[schema(maximum = 9_007_199_254_740_991_u64)]
    pub(crate) bytes_read: u64,
    /// How long it ran, in milliseconds.
    #[schema(maximum = 9_007_199_254_740_991_u64)]
    pub(crate) elapsed_ms: u64,
}

impl From<ReadStats> for ReadStatsBody {
    fn from(read: ReadStats) -> Self {
        Self {
            rows_read: read.rows_read,
            bytes_read: read.bytes_read,
            elapsed_ms: read.elapsed_ms(),
        }
    }
}

impl From<runner::QueryAnswer> for QueryAnswerBody {
    fn from(answer: runner::QueryAnswer) -> Self {
        let runner::QueryAnswer {
            columns,
            column_types,
            rows,
            is_truncated,
            read,
        } = answer;
        Self {
            columns,
            column_types,
            rows,
            is_truncated,
            read: read.map(ReadStatsBody::from),
        }
    }
}

/// What a change to a monitor did; `kind` names it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum ChangeAction {
    /// A person created it.
    Created,
    /// A person changed one of its fields.
    Edited {
        /// The field, as the monitor's JSON names it.
        field: String,
        /// Its value before.
        before: serde_json::Value,
        /// Its value after.
        after: serde_json::Value,
    },
    /// A person turned it on.
    TurnedOn,
    /// A person turned it off.
    TurnedOff,
    /// A person snoozed it.
    Snoozed {
        /// When the snooze ends.
        until: DateTime<Utc>,
    },
    /// A person ended its snooze.
    Woken,
    /// A person reset a built-in monitor to scry's definition.
    Reset,
}

/// One change to a monitor, with who made it and when.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct MonitorChange {
    /// The change's id.
    pub(crate) change_id: Uuid,
    /// When it was made.
    pub(crate) changed_at: DateTime<Utc>,
    /// Who made it: `local` for this install's own caller.
    pub(crate) actor: String,
    /// What it did.
    pub(crate) action: ChangeAction,
}

/// A page of a monitor's changes, newest first.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub(crate) struct MonitorChangeList {
    /// The monitor's changes on this page, newest first.
    pub(crate) changes: Vec<MonitorChange>,
    /// The token of the next page; null on the last.
    #[schema(required = true)]
    pub(crate) next_page_token: Option<String>,
}

/// Every monitor's state: one per open alert of a monitor that runs, and one for each other
/// monitor.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct AlertList {
    /// Open waits reported by the local agent, separate from monitor episodes.
    #[serde(default)]
    pub(crate) waits: Vec<crate::api::attention::LiveWait>,
    /// Which waits this agent can observe.
    pub(crate) wait_coverage: Option<String>,
    /// Firing first, then pending, resolved, ok, waiting, snoozed and disabled, each by monitor
    /// name and group.
    pub alerts: Vec<Alert>,
}

/// Lists every monitor.
#[utoipa::path(
    get,
    path = "/api/v0/monitors",
    tag = "monitors",
    responses(
        (status = 200, description = "The monitors", body = MonitorList),
        (status = 500, description = "The query failed", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(crate) async fn list_monitors(
    State(app): State<Arc<App>>,
    caller: Caller,
) -> Result<Json<MonitorList>, Problem> {
    let tenant = app.tenant(caller).await?;
    let monitors = fetch_monitors(&app, tenant).await?;
    Ok(Json(MonitorList {
        monitors: monitors.into_iter().map(|stored| stored.monitor).collect(),
    }))
}

/// Creates a monitor.
#[utoipa::path(
    post,
    path = "/api/v0/monitors",
    tag = "monitors",
    request_body = NewMonitor,
    responses(
        (status = 201, description = "The monitor, at the `Location` header's URL", body = Monitor,
            headers(("Location" = String, description = "The new monitor's URL"))),
        (status = 409, description = "A monitor with this name exists", body = Problem, content_type = "application/problem+json"),
        (status = 422, description = "The body doesn't parse, or a field is refused, such as an unknown metric", body = Problem, content_type = "application/problem+json"),
        (status = 500, description = "The write failed", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(crate) async fn create_monitor(
    State(app): State<Arc<App>>,
    caller: Caller,
    body: Result<Json<NewMonitor>, JsonRejection>,
) -> Result<(StatusCode, [(HeaderName, String); 1], Json<Monitor>), Problem> {
    let monitor = parsed_new_monitor(new_monitor_id(), body, &app.registry, runner::now())?;
    let actor = caller.actor();
    let tenant = app.tenant(caller).await?;
    let created = [ChangeAction::Created];
    let insert = insert_monitor_statement(tenant, &monitor);
    let inserted = app
        .stores
        .postgres
        .execute(tenant, &recorded(&insert, tenant, actor, &created))
        .await
        .map_err(Problem::internal)?;
    if inserted == 0 {
        return Err(name_taken(&monitor.name));
    }
    let location = format!("/api/v0/monitors/{}", monitor.id);
    Ok((
        StatusCode::CREATED,
        [(header::LOCATION, location)],
        Json(monitor),
    ))
}

/// A new monitor's id, drawn at the edge (crates/STYLE.md Data 6).
#[expect(
    clippy::disallowed_methods,
    reason = "each monitor a person creates is a new one"
)]
fn new_monitor_id() -> Uuid {
    Uuid::new_v4()
}

/// Replaces a monitor.
#[utoipa::path(
    put,
    path = "/api/v0/monitors/{monitor_id}",
    tag = "monitors",
    params(("monitor_id" = Uuid, Path, description = "The monitor's id")),
    request_body = NewMonitor,
    responses(
        (status = 200, description = "The monitor", body = Monitor),
        (status = 404, description = "No monitor has this id", body = Problem, content_type = "application/problem+json"),
        (status = 409, description = "Another monitor has this name", body = Problem, content_type = "application/problem+json"),
        (status = 422, description = "The body doesn't parse, or a field is refused", body = Problem, content_type = "application/problem+json"),
        (status = 500, description = "The write failed", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(crate) async fn update_monitor(
    State(app): State<Arc<App>>,
    caller: Caller,
    MonitorPath(monitor_id): MonitorPath,
    body: Result<Json<NewMonitor>, JsonRejection>,
) -> Result<Json<Monitor>, Problem> {
    let new = parse_body(body)?;
    let actor = caller.actor();
    let tenant = app.tenant(caller).await?;
    let before = fetch_monitor(&app, tenant, monitor_id).await?.monitor;
    save_edit(&app, tenant, actor, before, new).await.map(Json)
}

/// A change to a monitor's on/off switch or snooze, leaving every other field as it is.
#[derive(Clone, Debug, PartialEq, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct MonitorPatch {
    /// Whether it runs; absent leaves it as it is.
    #[serde(default, deserialize_with = "deserialize_some")]
    #[schema(value_type = bool)]
    is_enabled: Option<bool>,
    /// When a snooze ends: absent leaves it as it is, null ends the snooze, and a time snoozes
    /// the monitor until then.
    #[serde(default, deserialize_with = "deserialize_some")]
    #[schema(value_type = Option<DateTime<Utc>>)]
    #[expect(
        clippy::option_option,
        reason = "absent, null and a time are the three states of a JSON merge patch field"
    )]
    disabled_until: Option<Option<DateTime<Utc>>>,
}

/// Reads a present field as `Some`, so a JSON null becomes `Some(None)` for an `Option` field; with
/// `#[serde(default)]` an absent field stays `None`.
fn deserialize_some<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

/// Turns a monitor on or off, or snoozes or wakes it.
#[utoipa::path(
    patch,
    path = "/api/v0/monitors/{monitor_id}",
    tag = "monitors",
    params(("monitor_id" = Uuid, Path, description = "The monitor's id")),
    request_body = MonitorPatch,
    responses(
        (status = 200, description = "The monitor", body = Monitor),
        (status = 404, description = "No monitor has this id", body = Problem, content_type = "application/problem+json"),
        (status = 422, description = "The body doesn't parse, or a field is refused", body = Problem, content_type = "application/problem+json"),
        (status = 500, description = "The write failed", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(crate) async fn patch_monitor(
    State(app): State<Arc<App>>,
    caller: Caller,
    MonitorPath(monitor_id): MonitorPath,
    body: Result<Json<MonitorPatch>, JsonRejection>,
) -> Result<Json<Monitor>, Problem> {
    let patch = parse_body(body)?;
    let actor = caller.actor();
    let tenant = app.tenant(caller).await?;
    let before = fetch_monitor(&app, tenant, monitor_id).await?.monitor;
    let mut new = NewMonitor::from(before.clone());
    if let Some(is_enabled) = patch.is_enabled {
        new.is_enabled = is_enabled;
    }
    if let Some(disabled_until) = patch.disabled_until {
        new.disabled_until = disabled_until;
    }
    save_edit(&app, tenant, actor, before, new).await.map(Json)
}

/// Saves `new` over monitor `before`, which a built-in monitor keeps as overrides, and records
/// what changed.
async fn save_edit(
    app: &App,
    tenant: TenantId,
    actor: &str,
    before: Monitor,
    new: NewMonitor,
) -> Result<Monitor, Problem> {
    let mut errors = field_errors(&new);
    let (after, write) = if matches!(before.origin, MonitorOrigin::Builtin { .. }) {
        let BuiltinEdit {
            overrides,
            departures,
        } = BuiltinEdit::of(new, &before);
        errors.extend(departures);
        let write = overrides_statement(before.id, &overrides);
        let mut after = before.clone();
        overrides.apply(&mut after);
        (after, write)
    } else {
        let after = Monitor::created(before.id, new);
        let write = update_monitor_statement(&after);
        (after, write)
    };
    let now = runner::now();
    errors.extend(edited_metric_errors(&before, &after, &app.registry, now));
    refuse_errors(errors)?;
    let changed = changes(&before, &after, now);
    let updated = app
        .stores
        .postgres
        .execute(tenant, &recorded(&write, tenant, actor, &changed))
        .await
        .map_err(Problem::internal)?;
    if updated == 0 {
        // The write matches no row when the monitor went away since it was read, which is no
        // name conflict.
        fetch_monitor(app, tenant, after.id).await?;
        return Err(name_taken(&after.name));
    }
    Ok(after)
}

/// Drops a person's changes to a built-in monitor, back to scry's definition.
#[utoipa::path(
    post,
    path = "/api/v0/monitors/{monitor_id}/reset",
    tag = "monitors",
    params(("monitor_id" = Uuid, Path, description = "The monitor's id")),
    responses(
        (status = 200, description = "The monitor as scry defines it", body = Monitor),
        (status = 404, description = "No monitor has this id", body = Problem, content_type = "application/problem+json"),
        (status = 409, description = "The monitor is a person's, which has no definition of scry's to go back to", body = Problem, content_type = "application/problem+json"),
        (status = 500, description = "The write failed", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(crate) async fn reset_monitor(
    State(app): State<Arc<App>>,
    caller: Caller,
    MonitorPath(monitor_id): MonitorPath,
) -> Result<Json<Monitor>, Problem> {
    let actor = caller.actor();
    let tenant = app.tenant(caller).await?;
    let stored = fetch_monitor(&app, tenant, monitor_id).await?;
    if !matches!(stored.monitor.origin, MonitorOrigin::Builtin { .. }) {
        return Err(Problem::detailed(
            ProblemKind::Conflict,
            "only a built-in monitor resets to scry's definition".to_owned(),
        ));
    }
    let reset = [ChangeAction::Reset];
    let write = reset_overrides_statement(monitor_id);
    app.stores
        .postgres
        .execute(tenant, &recorded(&write, tenant, actor, &reset))
        .await
        .map_err(Problem::internal)?;
    Ok(Json(fetch_monitor(&app, tenant, monitor_id).await?.monitor))
}

/// Lists a monitor's changes, newest first: the Firings and Runs tabs interleave them with
/// its alerts and runs.
#[utoipa::path(
    get,
    path = "/api/v0/monitors/{monitor_id}/changes",
    tag = "monitors",
    params(("monitor_id" = Uuid, Path, description = "The monitor's id"), PageParams),
    responses(
        (status = 200, description = "The changes", body = MonitorChangeList),
        (status = 400, description = "A parameter doesn't parse or is out of range", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "No monitor has this id", body = Problem, content_type = "application/problem+json"),
        (status = 500, description = "The query failed", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(crate) async fn list_changes(
    State(app): State<Arc<App>>,
    caller: Caller,
    MonitorPath(monitor_id): MonitorPath,
    Params(page): Params<PageParams>,
) -> Result<Json<MonitorChangeList>, Problem> {
    let limit = page.limit_or_default();
    let after = page.cursor::<ChangeCursor>()?;
    let tenant = app.tenant(caller).await?;
    fetch_monitor(&app, tenant, monitor_id).await?;
    let mut changes: Vec<MonitorChange> = app
        .stores
        .postgres
        .fetch(tenant, &changes_query(monitor_id, after, limit + 1))
        .await
        .map_err(Problem::internal)?;
    let next_page_token =
        next_page(&mut changes, limit).map(|last| ChangeCursor::from(last).to_string());
    Ok(Json(MonitorChangeList {
        changes,
        next_page_token,
    }))
}

/// Where a page of a monitor's changes starts: after the last change served, by time and id,
/// since one edit writes a row per field at one time. Its token is `{hex nanoseconds}.{id}`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ChangeCursor {
    changed_at_nanos: i64,
    change_id: Uuid,
}

impl From<&MonitorChange> for ChangeCursor {
    fn from(change: &MonitorChange) -> Self {
        let changed_at_nanos = change.changed_at.timestamp_nanos_opt();
        Self {
            changed_at_nanos: changed_at_nanos.expect("a stored time fits Int64 nanoseconds"),
            change_id: change.change_id,
        }
    }
}

impl FromStr for ChangeCursor {
    type Err = InvalidPageTokenError;

    fn from_str(token: &str) -> Result<Self, Self::Err> {
        let (at, change_id) = token.split_once('.').ok_or(InvalidPageTokenError)?;
        Ok(Self {
            changed_at_nanos: i64::from_str_radix(at, 16).map_err(|_| InvalidPageTokenError)?,
            change_id: change_id.parse().map_err(|_| InvalidPageTokenError)?,
        })
    }
}

impl fmt::Display for ChangeCursor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:x}.{}", self.changed_at_nanos, self.change_id)
    }
}

/// Monitor `monitor_id`'s `limit` latest changes from `after`, the last time and id served,
/// newest first.
fn changes_query(
    monitor_id: Uuid,
    after: Option<ChangeCursor>,
    limit: u32,
) -> CompiledQuery<MonitorChange> {
    let (at, change_id) = after.map_or((DateTime::<Utc>::MAX_UTC, Uuid::max()), |after| {
        (
            DateTime::from_timestamp_nanos(after.changed_at_nanos),
            after.change_id,
        )
    });
    CompiledQuery::new(
        "SELECT change_id, changed_at, actor, CASE kind \
         WHEN 'edited' THEN jsonb_build_object('kind', kind, 'field', field, 'before', before, \
         'after', after) \
         WHEN 'snoozed' THEN jsonb_build_object('kind', kind, 'until', after) \
         ELSE jsonb_build_object('kind', kind) END AS action FROM monitor_changes \
         WHERE monitor_id = $1::uuid AND (changed_at, change_id) < ($2, $3::uuid) \
         ORDER BY changed_at DESC, change_id DESC LIMIT $4",
        vec![
            text("monitor_id", monitor_id.to_string()),
            param("at", ParamValue::Instant(at)),
            text("change_id", change_id.to_string()),
            param("limit", ParamValue::UInt32(limit)),
        ],
    )
}

/// Deletes a monitor and its alerts; a built-in monitor is refused.
#[utoipa::path(
    delete,
    path = "/api/v0/monitors/{monitor_id}",
    tag = "monitors",
    params(("monitor_id" = Uuid, Path, description = "The monitor's id")),
    responses(
        (status = 204, description = "The monitor is gone"),
        (status = 404, description = "No monitor has this id", body = Problem, content_type = "application/problem+json"),
        (status = 409, description = "The monitor is built in", body = Problem, content_type = "application/problem+json"),
        (status = 500, description = "The write failed", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(crate) async fn delete_monitor(
    State(app): State<Arc<App>>,
    caller: Caller,
    MonitorPath(monitor_id): MonitorPath,
) -> Result<StatusCode, Problem> {
    let tenant = app.tenant(caller).await?;
    let stored = fetch_monitor(&app, tenant, monitor_id).await?;
    if matches!(stored.monitor.origin, MonitorOrigin::Builtin { .. }) {
        return Err(Problem::detailed(
            ProblemKind::Conflict,
            "a built-in monitor can be turned off but not deleted".to_owned(),
        ));
    }
    let statement = Statement::new(
        "DELETE FROM monitors WHERE monitor_id = $1::uuid AND NOT is_builtin",
        vec![text("monitor_id", monitor_id.to_string())],
    );
    app.stores
        .postgres
        .execute(tenant, &statement)
        .await
        .map_err(Problem::internal)?;
    Ok(StatusCode::NO_CONTENT)
}

/// Lists every monitor's state.
#[utoipa::path(
    get,
    path = "/api/v0/alerts",
    tag = "monitors",
    responses(
        (status = 200, description = "The alerts", body = AlertList),
        (status = 500, description = "The query failed", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(crate) async fn list_alerts(
    State(app): State<Arc<App>>,
    caller: Caller,
) -> Result<Json<AlertList>, Problem> {
    let tenant = app.tenant(caller).await?;
    let monitors = fetch_monitors(&app, tenant).await?;
    let stored: Vec<StoredAlert> = app
        .stores
        .postgres
        .fetch(tenant, &latest_alerts_query())
        .await
        .map_err(Problem::internal)?;
    let attention = crate::api::attention::live_waits(&app, tenant, caller).await?;
    Ok(Json(AlertList {
        waits: attention.waits,
        wait_coverage: Some(attention.coverage),
        alerts: alerts(&monitors, stored, &app.registry, runner::now()),
    }))
}

/// Lists a monitor's latest runs and when the next is due.
#[utoipa::path(
    get,
    path = "/api/v0/monitors/{monitor_id}/runs",
    tag = "monitors",
    params(("monitor_id" = Uuid, Path, description = "The monitor's id"), PageParams),
    responses(
        (status = 200, description = "The runs", body = MonitorRunList),
        (status = 400, description = "A parameter doesn't parse or is out of range", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "No monitor has this id", body = Problem, content_type = "application/problem+json"),
        (status = 500, description = "The query failed", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "ClickHouse is busy: send the request again after its `retry_after` seconds", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(crate) async fn list_runs(
    State(app): State<Arc<App>>,
    caller: Caller,
    MonitorPath(monitor_id): MonitorPath,
    Params(page): Params<PageParams>,
) -> Result<Json<MonitorRunList>, Problem> {
    let limit = page.limit_or_default();
    let before = page
        .cursor::<RunCursor>()?
        .map_or(i64::MAX, |cursor| cursor.scheduled_at_nanos);
    let tenant = app.reader_tenant(caller).await?;
    fetch_monitor(&app, tenant, monitor_id).await?;
    let mut stored: Vec<StoredRun> = app
        .stores
        .clickhouse
        .fetch(&runs_query(monitor_id, before, limit + 1))
        .await
        .map_err(Problem::internal)?;
    let next_page_token =
        next_page(&mut stored, limit).map(|last| RunCursor::from(last).to_string());
    let next_run_at = app
        .stores
        .postgres
        .fetch(tenant, &schedule_query(monitor_id))
        .await
        .map_err(Problem::internal)?
        .pop()
        .map(|schedule: runner::Schedule| schedule.next_at);
    let runs = stored
        .into_iter()
        .map(StoredRun::run)
        .collect::<Result<_, _>>()
        .map_err(Problem::internal)?;
    Ok(Json(MonitorRunList {
        runs,
        next_run_at,
        next_page_token,
    }))
}

/// How many of a monitor's latest runs the Monitors page draws in its strip.
const RECENT_RUNS_MAX: u32 = 12;

/// How many days back the Monitors page reads a monitor's runs: `core_monitor_run`'s TTL, past
/// which the run log holds none.
const RUN_LOG_DAYS: u32 = 7;

/// How many days of firings the Monitors page counts per monitor, each the 24 hours that end
/// that many days before now.
const FIRING_DAYS: usize = 7;

/// What one run found, as a monitor's strip of recent runs draws it; `kind` names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum RunOutcome {
    /// It judged its groups and none crossed.
    Ok,
    /// A group crossed, or a match monitor's query returned a row.
    Crossing {
        /// The highest level a group crossed at.
        severity: Severity,
    },
    /// Its query returned no row.
    NoData,
    /// Its query failed, its rows didn't fit, or its changes didn't save.
    Failed,
}

/// One of a monitor's latest runs, as its strip draws it.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub(crate) struct RecentRun {
    /// When it was due, which with the monitor names the run.
    pub(crate) scheduled_at: DateTime<Utc>,
    /// What it found.
    pub(crate) outcome: RunOutcome,
}

/// A monitor's recent history: its latest runs and how often it fired.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub(crate) struct MonitorActivity {
    /// The monitor's id.
    pub(crate) monitor_id: Uuid,
    /// Its latest runs in the run log's 7 days, at most 12, newest first; empty when none ran in
    /// them.
    #[schema(max_items = 12)]
    pub(crate) recent_runs: Vec<RecentRun>,
    /// How many of its alerts fired in each of the last 7 days, oldest first: each the 24 hours
    /// that end that many days before now, the last ending now.
    #[schema(min_items = 7, max_items = 7)]
    pub(crate) daily_firing_counts: [u32; FIRING_DAYS],
}

/// Every monitor's recent history.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub(crate) struct MonitorActivityList {
    /// One per monitor, by monitor id.
    pub(crate) monitors: Vec<MonitorActivity>,
}

/// Lists every monitor's latest runs and its firings per day over the last 7 days.
#[utoipa::path(
    get,
    path = "/api/v0/monitors/activity",
    tag = "monitors",
    responses(
        (status = 200, description = "Every monitor's recent history", body = MonitorActivityList),
        (status = 500, description = "A query failed", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "ClickHouse is busy: send the request again after its `retry_after` seconds", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(crate) async fn list_activity(
    State(app): State<Arc<App>>,
    caller: Caller,
) -> Result<Json<MonitorActivityList>, Problem> {
    let tenant = app.reader_tenant(caller).await?;
    let now = runner::now();
    let (monitors, runs, firings) = tokio::try_join!(
        fetch_monitors(&app, tenant),
        async {
            app.stores
                .clickhouse
                .fetch(&recent_runs_query(now))
                .await
                .map_err(Problem::internal)
        },
        async {
            app.stores
                .postgres
                .fetch(tenant, &daily_firings_query(now))
                .await
                .map_err(Problem::internal)
        },
    )?;
    Ok(Json(MonitorActivityList {
        monitors: activity(&monitors, runs, firings).map_err(Problem::internal)?,
    }))
}

/// Each of `monitors`' history from its stored recent runs and firings, by monitor id.
fn activity(
    monitors: &[StoredMonitor],
    runs: Vec<StoredRecentRun>,
    firings: Vec<StoredDailyFiringCount>,
) -> Result<Vec<MonitorActivity>, serde_json::Error> {
    let mut runs_by_monitor: BTreeMap<Uuid, Vec<RecentRun>> = BTreeMap::new();
    for run in runs {
        let monitor_id = run.monitor_id;
        runs_by_monitor
            .entry(monitor_id)
            .or_default()
            .push(RecentRun::try_from(run)?);
    }
    let mut counts_by_monitor: BTreeMap<Uuid, [u32; FIRING_DAYS]> = BTreeMap::new();
    for StoredDailyFiringCount {
        monitor_id,
        days_ago,
        firing_count,
    } in firings
    {
        let counts = counts_by_monitor.entry(monitor_id).or_default();
        // The query keeps 0 to `FIRING_DAYS - 1` days back, so the slot is always in the array.
        if let Some(slot) = usize::try_from(days_ago)
            .ok()
            .and_then(|days_ago| (FIRING_DAYS - 1).checked_sub(days_ago))
            .and_then(|index| counts.get_mut(index))
        {
            *slot = u32::try_from(firing_count).unwrap_or(u32::MAX);
        }
    }
    let mut activity: Vec<MonitorActivity> = monitors
        .iter()
        .map(|StoredMonitor { monitor, .. }| MonitorActivity {
            monitor_id: monitor.id,
            recent_runs: runs_by_monitor.remove(&monitor.id).unwrap_or_default(),
            daily_firing_counts: counts_by_monitor.remove(&monitor.id).unwrap_or_default(),
        })
        .collect();
    activity.sort_by_key(|monitor| monitor.monitor_id);
    Ok(activity)
}

/// One of a monitor's latest runs, as `core_monitor_run` holds it.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredRecentRun {
    monitor_id: Uuid,
    scheduled_at: DateTime<Utc>,
    status: RunStatusKind,
    groups_returned: u32,
    /// The crossing groups as the API's JSON, which ClickHouse keeps as text.
    crossing: String,
}

/// The run as its monitor's strip draws it: a failure first, then a crossing at its highest level,
/// then no row at all; an error when the crossing text isn't today's format.
impl TryFrom<StoredRecentRun> for RecentRun {
    type Error = serde_json::Error;

    fn try_from(run: StoredRecentRun) -> Result<Self, Self::Error> {
        let outcome = match run.status {
            RunStatusKind::QueryFailed | RunStatusKind::RowsUnfit | RunStatusKind::WriteFailed => {
                RunOutcome::Failed
            }
            RunStatusKind::Ok => {
                let crossing = CrossingGroup::parse_list(&run.crossing)?;
                match crossing.iter().map(|group| group.severity).max() {
                    Some(severity) => RunOutcome::Crossing { severity },
                    None if run.groups_returned == 0 => RunOutcome::NoData,
                    None => RunOutcome::Ok,
                }
            }
        };
        Ok(Self {
            scheduled_at: run.scheduled_at,
            outcome,
        })
    }
}

/// How many of a monitor's alerts fired in one day, `days_ago` days back.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredDailyFiringCount {
    monitor_id: Uuid,
    days_ago: i32,
    firing_count: i64,
}

/// The reading tenant's latest runs of each monitor, at most [`RECENT_RUNS_MAX`] each, from the
/// [`RUN_LOG_DAYS`] days before `now`, by monitor, newest first.
fn recent_runs_query(now: DateTime<Utc>) -> CompiledQuery<StoredRecentRun> {
    CompiledQuery::new(
        format!(
            "SELECT monitor_id, scheduled_at, status, groups_returned, crossing \
             FROM core_monitor_run \
             WHERE {TENANT_SQL} \
                AND scheduled_at > fromUnixTimestamp64Nano({{now:Int64}}, 'UTC') - INTERVAL {{days:UInt32}} DAY \
             ORDER BY monitor_id, scheduled_at DESC LIMIT {RECENT_RUNS_MAX} BY monitor_id"
        ),
        vec![
            param("now", ParamValue::Instant(now)),
            param("days", ParamValue::UInt32(RUN_LOG_DAYS)),
        ],
    )
}

/// How many alerts each monitor fired in each of the [`FIRING_DAYS`] days before `now`, as days
/// back from it (0 is the 24 hours that end now); days with none are left out.
fn daily_firings_query(now: DateTime<Utc>) -> CompiledQuery<StoredDailyFiringCount> {
    CompiledQuery::new(
        "SELECT monitor_id, \
            floor(extract(epoch FROM ($1::timestamptz - fired_at)) / 86400)::int AS days_ago, \
            count(*) AS firing_count \
         FROM alerts \
         WHERE fired_at > $1::timestamptz - make_interval(days => $2::int) \
            AND fired_at <= $1::timestamptz \
         GROUP BY monitor_id, days_ago ORDER BY monitor_id, days_ago",
        vec![
            param("now", ParamValue::Instant(now)),
            param(
                "days",
                ParamValue::UInt32(u32::try_from(FIRING_DAYS).expect("a week of days fits in u32")),
            ),
        ],
    )
}

/// Runs a query over a range and answers its rows and what ClickHouse read: the monitor
/// editor's preview and the Query page.
#[utoipa::path(
    post,
    path = "/api/v0/query",
    tag = "monitors",
    request_body = QueryRequest,
    responses(
        (status = 200, description = "The rows", body = QueryAnswerBody),
        (status = 422, description = "The body doesn't parse, a field is refused, ClickHouse refused the SQL (a validation problem, its message `/query/sql`'s error), or the SQL changes a setting (`/problems/setting-refused`)", body = Problem, content_type = "application/problem+json"),
        (status = 500, description = "The query failed", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "ClickHouse is busy: send the request again after its `retry_after` seconds", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(crate) async fn run_query(
    State(app): State<Arc<App>>,
    caller: Caller,
    body: Result<Json<QueryRequest>, JsonRejection>,
) -> Result<axum::response::Response, Problem> {
    let request = parse_body(body)?;
    let (answer, usage) = answer_query(&app, caller, request, runner::PREVIEW_LIMITS).await?;
    counted::json(&app, usage, answer).await
}

/// The rows `request`'s query returns for `caller`, within `limits`, and what ClickHouse read
/// for them: `POST /api/v0/query`'s answer, and MCP's `query_sql`'s.
pub(crate) async fn answer_query(
    app: &App,
    caller: Caller,
    request: QueryRequest,
    limits: SqlLimits,
) -> Result<(QueryAnswerBody, Option<UsageRead>), Problem> {
    let mut errors = query_errors(&request.query);
    errors.extend(group_by_errors(&request.group_by));
    refuse_errors(errors)?;
    let range = TimeRange::new(request.range_start, request.range_end).map_err(|_| {
        Problem::validation(vec![FieldError {
            field: "/range_end".to_owned(),
            message: "a range ends at or after its start".to_owned(),
        }])
    })?;
    let source =
        source(&request.query, &request.group_by, &app.registry).map_err(Problem::validation)?;
    if let Source::Metric(metric) = &source
        && let Some(error) = compile_error(metric, range, |_| "/range_start")
    {
        return Err(Problem::validation(vec![error]));
    }
    let tenant = app.tenant(caller).await?;
    let answer = runner::query_answer(app, &source, tenant, range, limits)
        .await
        .map_err(runner::QueryError::problem)?;
    Ok((answer.into(), source.usage()))
}

/// The metric query to compile to the SQL monitor query that reads the same rows.
#[derive(Clone, Debug, PartialEq, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct CompileRequest {
    /// The metric query, as a metric monitor holds it; a SQL query has nothing to compile.
    pub(crate) query: MonitorQuery,
    /// The dimensions it keeps, as a monitor's `group_by`.
    #[serde(default)]
    pub(crate) group_by: Vec<String>,
}

/// The SQL that reads the rows a metric query reads, with the parameters it names: the fields of a
/// SQL monitor query, which a monitor saves it as.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct CompiledSql {
    /// The statement, without a FORMAT clause.
    pub(crate) sql: String,
    /// The values of its placeholders, one per name.
    pub(crate) parameters: Vec<SqlParameter>,
}

/// Compiles a metric query into the SQL that reads the same rows, so a monitor can switch from a
/// metric to SQL it then edits.
#[utoipa::path(
    post,
    path = "/api/v0/metrics/compile",
    tag = "monitors",
    request_body = CompileRequest,
    responses(
        (status = 200, description = "The SQL that reads the same rows, and its parameters", body = CompiledSql),
        (status = 404, description = "No metric has this id", body = Problem, content_type = "application/problem+json"),
        (status = 422, description = "The body doesn't parse, the query is SQL, the metric has no such value or dimension, or the groups drop one it requires", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(crate) async fn compile_metric(
    State(app): State<Arc<App>>,
    body: Result<Json<CompileRequest>, JsonRejection>,
) -> Result<Json<CompiledSql>, Problem> {
    let CompileRequest { query, group_by } = parse_body(body)?;
    let MonitorQuery::Metric {
        metric_id,
        value_name,
        filters,
    } = &query
    else {
        return Err(Problem::validation(vec![FieldError {
            field: "/query/source".to_owned(),
            message: "a SQL query has no metric to compile".to_owned(),
        }]));
    };
    let Some(metric) = app.registry.get(metric_id) else {
        return Err(Problem::detailed(
            ProblemKind::NotFound,
            format!("no metric has the id `{metric_id}`"),
        ));
    };
    let source = metric_source(metric, value_name.as_deref(), filters, &group_by)
        .map_err(Problem::validation)?;
    // The statement reads no range, so only a name the metric refuses fails here.
    let compiled = source
        .compiled_sql()
        .map_err(|err| Problem::validation(vec![compile_field_error(&err, |_| "/query")]))?;
    Ok(Json(compiled))
}

/// One run as `core_monitor_run` holds it.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredRun {
    scheduled_at: DateTime<Utc>,
    ran_at: DateTime<Utc>,
    range_start: DateTime<Utc>,
    range_end: DateTime<Utc>,
    status: RunStatusKind,
    groups_returned: u32,
    /// The crossing groups as the API's JSON, which ClickHouse keeps as text.
    crossing: String,
    alert_ids: Vec<Uuid>,
    elapsed_ms: Option<u64>,
    rows_read: Option<u64>,
    bytes_read: Option<u64>,
    error: String,
}

/// Where a page of a monitor's runs starts: before the last run served, since a run is keyed by
/// its monitor and due time. Its token is the due time's hex nanoseconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RunCursor {
    scheduled_at_nanos: i64,
}

impl From<&StoredRun> for RunCursor {
    fn from(run: &StoredRun) -> Self {
        let scheduled_at_nanos = run.scheduled_at.timestamp_nanos_opt();
        Self {
            scheduled_at_nanos: scheduled_at_nanos
                .expect("a stored due time fits Int64 nanoseconds"),
        }
    }
}

impl FromStr for RunCursor {
    type Err = InvalidPageTokenError;

    fn from_str(token: &str) -> Result<Self, Self::Err> {
        let scheduled_at_nanos =
            i64::from_str_radix(token, 16).map_err(|_| InvalidPageTokenError)?;
        Ok(Self { scheduled_at_nanos })
    }
}

impl fmt::Display for RunCursor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:x}", self.scheduled_at_nanos)
    }
}

impl StoredRun {
    /// The run, its crossing groups parsed.
    fn run(self) -> Result<MonitorRun, serde_json::Error> {
        Ok(MonitorRun {
            scheduled_at: self.scheduled_at,
            ran_at: self.ran_at,
            range_start: self.range_start,
            range_end: self.range_end,
            status: RunStatus::from_columns(self.status, self.error),
            groups_returned: self.groups_returned,
            crossing: CrossingGroup::parse_list(&self.crossing)?,
            alert_ids: self.alert_ids,
            // The runner writes the three together, so one set means all are.
            read: match (self.rows_read, self.bytes_read, self.elapsed_ms) {
                (Some(rows_read), Some(bytes_read), Some(elapsed_ms)) => Some(ReadStatsBody {
                    rows_read,
                    bytes_read,
                    elapsed_ms,
                }),
                _ => None,
            },
        })
    }
}

/// Monitor `monitor_id`'s `limit` latest runs due before `before`, nanoseconds since the
/// epoch, newest first.
fn runs_query(monitor_id: Uuid, before: i64, limit: u32) -> CompiledQuery<StoredRun> {
    CompiledQuery::new(
        format!(
            "SELECT scheduled_at, ran_at, range_start, range_end, status, groups_returned, \
             crossing, alert_ids, elapsed_ms, rows_read, bytes_read, error FROM core_monitor_run \
             WHERE {TENANT_SQL} AND monitor_id = {{monitor_id:UUID}} \
             AND scheduled_at < fromUnixTimestamp64Nano({{before:Int64}}, 'UTC') \
             ORDER BY scheduled_at DESC LIMIT {{limit:UInt32}}"
        ),
        vec![
            text("monitor_id", monitor_id.to_string()),
            param("before", ParamValue::Int64(before)),
            param("limit", ParamValue::UInt32(limit)),
        ],
    )
}

/// Monitor `monitor_id`'s schedule, which it has once it has run.
fn schedule_query(monitor_id: Uuid) -> CompiledQuery<runner::Schedule> {
    CompiledQuery::new(
        "SELECT monitor_id, next_at FROM monitor_schedules WHERE monitor_id = $1::uuid",
        vec![text("monitor_id", monitor_id.to_string())],
    )
}

/// One monitor as `monitors` holds it: scry's or the person's definition, and a person's
/// changes to a built-in one, which [`StoredMonitor::applied`] lays over it.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredMonitor {
    monitor: Monitor,
    overrides: Option<Overrides>,
    updated_at: DateTime<Utc>,
}

impl StoredMonitor {
    /// The monitor as it runs: its overrides laid over its definition.
    fn applied(mut self) -> Self {
        if let Some(overrides) = self.overrides.take() {
            overrides.apply(&mut self.monitor);
        }
        self
    }
}

/// A person's changes to a built-in monitor, kept apart from scry's definition so a release
/// can replace the definition, its SQL included. They are the fields a person may change on one.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Overrides {
    /// The values a person set on the SQL's parameters, by name; empty for a metric query. A
    /// parameter a release adds or renames takes its definition's value.
    parameter_values: BTreeMap<String, String>,
    /// The levels a person set on a threshold monitor; null on a match monitor, which has none.
    /// Unused once a release makes the monitor a match monitor.
    thresholds: Option<Thresholds>,
    range_seconds: u32,
    every_seconds: u32,
    delay_seconds: u32,
    trigger_after_runs: u32,
    trigger_from_runs: u32,
    on_no_data: OnNoData,
    is_enabled: bool,
    disabled_until: Option<DateTime<Utc>>,
}

impl Overrides {
    /// Lays these changes over `monitor`, which then reads as edited.
    fn apply(self, monitor: &mut Monitor) {
        let Self {
            mut parameter_values,
            thresholds,
            range_seconds,
            every_seconds,
            delay_seconds,
            trigger_after_runs,
            trigger_from_runs,
            on_no_data,
            is_enabled,
            disabled_until,
        } = self;
        if let MonitorQuery::Sql { parameters, .. } = &mut monitor.query {
            for parameter in parameters {
                if let Some(value) = parameter_values.remove(&parameter.name) {
                    parameter.value = value;
                }
            }
        }
        if let (
            MonitorCondition::Threshold {
                thresholds: set, ..
            },
            Some(thresholds),
        ) = (&mut monitor.condition, thresholds)
        {
            *set = thresholds;
        }
        monitor.range_seconds = range_seconds;
        monitor.every_seconds = every_seconds;
        monitor.delay_seconds = delay_seconds;
        monitor.trigger_after_runs = trigger_after_runs;
        monitor.trigger_from_runs = trigger_from_runs;
        monitor.on_no_data = on_no_data;
        monitor.is_enabled = is_enabled;
        monitor.disabled_until = disabled_until;
        if let MonitorOrigin::Builtin { is_edited, .. } = &mut monitor.origin {
            *is_edited = true;
        }
    }
}

/// A person's edit of a built-in monitor: the overrides it sets, and the fields where it departs
/// from scry's definition, which a person may not change: they duplicate the monitor instead.
struct BuiltinEdit {
    overrides: Overrides,
    departures: Vec<FieldError>,
}

impl BuiltinEdit {
    /// `new` as an edit of built-in monitor `stored`: each field is either a definition field,
    /// which must keep `stored`'s value, or one the overrides take.
    fn of(new: NewMonitor, stored: &Monitor) -> Self {
        let NewMonitor {
            name,
            condition,
            query,
            group_by,
            range_seconds,
            every_seconds,
            delay_seconds,
            trigger_after_runs,
            trigger_from_runs,
            on_no_data,
            is_per_group,
            disabled_until,
            category,
            setting_key,
            description,
            is_enabled,
        } = new;
        let kept = [
            ("/name", name == stored.name),
            ("/query", definition(&query) == definition(&stored.query)),
            ("/group_by", group_by == stored.group_by),
            ("/is_per_group", is_per_group == stored.is_per_group),
            ("/category", category == stored.category),
            ("/setting_key", setting_key == stored.setting_key),
            ("/description", description == stored.description),
        ];
        let departures = kept
            .into_iter()
            .chain(kept_condition(condition, stored.condition))
            .filter(|&(_, is_kept)| !is_kept)
            .map(|(field, _)| FieldError {
                field: field.to_owned(),
                message: "a built-in monitor keeps scry's definition: duplicate it to change this"
                    .to_owned(),
            })
            .collect();
        let parameter_values = match query {
            MonitorQuery::Sql { parameters, .. } => parameters
                .into_iter()
                .map(|parameter| (parameter.name, parameter.value))
                .collect(),
            MonitorQuery::Metric { .. } => BTreeMap::new(),
        };
        let thresholds = match condition {
            MonitorCondition::Threshold { thresholds, .. } => Some(thresholds),
            MonitorCondition::Match { .. } => None,
        };
        let overrides = Overrides {
            parameter_values,
            thresholds,
            range_seconds,
            every_seconds,
            delay_seconds,
            trigger_after_runs,
            trigger_from_runs,
            on_no_data,
            is_enabled,
            disabled_until,
        };
        Self {
            overrides,
            departures,
        }
    }
}

/// Whether each definition field of condition `new` keeps built-in condition `stored`'s value,
/// by its JSON pointer: all of it but the thresholds, which the overrides take.
fn kept_condition(new: MonitorCondition, stored: MonitorCondition) -> Vec<(&'static str, bool)> {
    match (new, stored) {
        (
            MonitorCondition::Threshold {
                comparison,
                min_count,
                ..
            },
            MonitorCondition::Threshold {
                comparison: stored_comparison,
                min_count: stored_min_count,
                ..
            },
        ) => vec![
            ("/condition/comparison", comparison == stored_comparison),
            ("/condition/min_count", min_count == stored_min_count),
        ],
        (
            MonitorCondition::Match { severity },
            MonitorCondition::Match {
                severity: stored_severity,
            },
        ) => vec![("/condition/severity", severity == stored_severity)],
        (MonitorCondition::Threshold { .. }, MonitorCondition::Match { .. })
        | (MonitorCondition::Match { .. }, MonitorCondition::Threshold { .. }) => {
            vec![("/condition/kind", false)]
        }
    }
}

/// `query` as its definition, which a built-in monitor keeps: a SQL query's parameters without
/// the values a person sets.
fn definition(query: &MonitorQuery) -> MonitorQuery {
    let mut definition = query.clone();
    if let MonitorQuery::Sql { parameters, .. } = &mut definition {
        for parameter in parameters {
            parameter.value.clear();
        }
    }
    definition
}

/// An open alert, or a monitor's latest resolved one.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredAlert {
    alert_id: Uuid,
    monitor_id: Uuid,
    target: AlertTarget,
    severity: Severity,
    pending_since: DateTime<Utc>,
    /// Null while the alert is pending.
    fired_at: Option<DateTime<Utc>>,
    /// Null while the alert is open; a resolved alert has fired.
    resolved_at: Option<DateTime<Utc>>,
    value: Option<f64>,
}

impl StoredAlert {
    /// The state this row stands for, with what its monitor's query counts.
    fn state(self, unit: Option<MetricUnit>) -> AlertState {
        let Self {
            alert_id,
            target,
            severity,
            pending_since,
            fired_at,
            resolved_at,
            value,
            ..
        } = self;
        let alert = OpenedAlert {
            alert_id,
            target,
            severity,
            unit,
        };
        match (fired_at, resolved_at) {
            (None, None) => AlertState::Pending {
                alert,
                pending_since,
                value,
            },
            (Some(fired_at), None) => AlertState::Firing {
                alert,
                fired_at,
                value,
            },
            (Some(fired_at), Some(resolved_at)) => AlertState::Resolved {
                alert,
                fired_at,
                resolved_at,
                value,
            },
            (None, Some(_)) => {
                unreachable!("the `alerts` table's check keeps a resolved alert fired")
            }
        }
    }
}

/// The states of `monitors` at `now`: the open alerts of a monitor that runs, else its latest
/// resolved alert, else its own state. A disabled, snoozed or waiting monitor shows that state
/// alone, since the runner resolves its alerts.
fn alerts(
    monitors: &[StoredMonitor],
    stored: Vec<StoredAlert>,
    registry: &Registry,
    now: DateTime<Utc>,
) -> Vec<Alert> {
    let mut by_monitor = by_monitor(stored);
    let mut alerts = Vec::new();
    for StoredMonitor {
        monitor,
        updated_at,
        ..
    } in monitors
    {
        let alert = |state| Alert::of(monitor, state);
        let since = *updated_at;
        let mut stored = by_monitor.remove(&monitor.id).unwrap_or_default();
        let Some(source) = running_source(monitor, registry, now) else {
            alerts.push(alert(match monitor.disabled_until {
                _ if !monitor.is_enabled => AlertState::Disabled { since },
                Some(until) if until > now => AlertState::Snoozed { since, until },
                _ => AlertState::Waiting { since },
            }));
            continue;
        };
        // The latest resolution shows only while no alert of the monitor is open.
        if stored.iter().any(|alert| alert.resolved_at.is_none()) {
            stored.retain(|alert| alert.resolved_at.is_none());
        }
        if stored.is_empty() {
            alerts.push(alert(AlertState::Ok { since }));
        }
        let unit = source.unit();
        alerts.extend(stored.into_iter().map(|row| alert(row.state(unit))));
    }
    alerts.sort_by(|a, b| {
        (a.state.rank(), &a.name, a.state.target()).cmp(&(
            b.state.rank(),
            &b.name,
            b.state.target(),
        ))
    });
    alerts
}

/// `alerts` by their monitor's id, each monitor's in the order given.
fn by_monitor(alerts: Vec<StoredAlert>) -> BTreeMap<Uuid, Vec<StoredAlert>> {
    let mut by_monitor: BTreeMap<Uuid, Vec<StoredAlert>> = BTreeMap::new();
    for alert in alerts {
        by_monitor.entry(alert.monitor_id).or_default().push(alert);
    }
    by_monitor
}

/// What a monitor reads when it runs.
#[derive(Debug)]
enum Source<'a> {
    /// A registered metric's value, at the monitor's grain.
    Metric(MetricSource<'a>),
    /// SQL of its own, with its parameters.
    Sql {
        sql: &'a str,
        parameters: &'a [SqlParameter],
    },
}

impl Source<'_> {
    fn usage(&self) -> Option<UsageRead> {
        match self {
            Self::Metric(metric) => metric.usage.get().copied(),
            Self::Sql { .. } => None,
        }
    }

    /// What its values count; `None` for SQL, whose unit scry doesn't know.
    fn unit(&self) -> Option<MetricUnit> {
        match self {
            Self::Metric(source) => Some(MetricUnit::from(source.value.unit)),
            Self::Sql { .. } => None,
        }
    }
}

/// A monitor's metric query, its names found in its registered metric.
#[derive(Debug)]
struct MetricSource<'a> {
    /// All windows of a backtest use the same count, including the initial probe.
    usage: OnceLock<UsageRead>,
    metric: &'a MetricDef,
    /// The value it reads.
    value: &'a MetricValue,
    filters: Box<[DimensionFilter]>,
    /// The dimensions it keeps: the monitor's groups.
    group_by: Box<[ColumnName]>,
}

impl MetricSource<'_> {
    /// Its question over `range`: one row per group of the monitor's, on one page of the most
    /// groups a page holds.
    fn query(&self, range: TimeRange) -> MetricQuery {
        MetricQuery {
            range,
            shape: QueryShape::Totals,
            filters: self.filters.clone(),
            group_by: Some(self.group_by.clone()),
            page: Page {
                offset: 0,
                size: PageSize::new(PAGE_SIZE_MAX).expect("the most a page holds is a page size"),
            },
        }
    }
}

impl MetricSource<'_> {
    /// The SQL that reads the rows this metric query reads: a column per kept dimension, then
    /// `samples` and `value`, with each filter value a parameter seeded with that value.
    fn compiled_sql(&self) -> Result<CompiledSql, CompileError> {
        let statement = self.metric.compile_monitor_statement(
            &self.value.name,
            &self.filters,
            &self.group_by,
        )?;
        Ok(CompiledSql {
            sql: statement.sql,
            parameters: statement
                .parameters
                .into_iter()
                .map(|parameter| SqlParameter {
                    name: parameter.name.into(),
                    r#type: parameter.r#type.to_owned(),
                    default: parameter.value.clone(),
                    value: parameter.value,
                })
                .collect(),
        })
    }
}

/// The value of `metric` that `value_name` names, or its only value when it names none.
fn value_of<'m>(metric: &'m MetricDef, value_name: Option<&str>) -> Option<&'m MetricValue> {
    match (value_name, &*metric.values) {
        (Some(name), values) => values.iter().find(|value| value.name.as_str() == name),
        (None, [only]) => Some(only),
        (None, _) => None,
    }
}

/// What `query`, grouped by `group_by`, reads: SQL as written, and a metric query with its names
/// found in its registered metric. A metric query whose metric refuses its names, so that it
/// waits, gives each field at fault instead.
fn source<'a>(
    query: &'a MonitorQuery,
    group_by: &[String],
    registry: &'a Registry,
) -> Result<Source<'a>, Vec<FieldError>> {
    match query {
        MonitorQuery::Metric {
            metric_id,
            value_name,
            filters,
        } => {
            let Some(metric) = registry.get(metric_id) else {
                return Err(vec![FieldError {
                    field: "/query/metric_id".to_owned(),
                    message: format!("no metric has the id `{metric_id}`"),
                }]);
            };
            metric_source(metric, value_name.as_deref(), filters, group_by).map(Source::Metric)
        }
        MonitorQuery::Sql { sql, parameters } => Ok(Source::Sql { sql, parameters }),
    }
}

/// `metric`, read as `value_name`, `filters` and `group_by` name it; else each field the metric
/// refuses by name: an unknown value, or a filter or group on a dimension the metric lacks.
fn metric_source<'r>(
    metric: &'r MetricDef,
    value_name: Option<&str>,
    filters: &[DimensionValue],
    group_by: &[String],
) -> Result<MetricSource<'r>, Vec<FieldError>> {
    let error = |field: String, message: String| FieldError { field, message };
    let metric_id = &metric.id;
    let Some(value) = value_of(metric, value_name) else {
        let message = match value_name {
            Some(value_name) => format!("metric `{metric_id}` has no value `{value_name}`"),
            None => format!("metric `{metric_id}` computes several values: name one"),
        };
        return Err(vec![error("/query/value_name".to_owned(), message)]);
    };

    // Every filter and group on a dimension the metric lacks is named, not only the first.
    let dimension = |name: &str| {
        metric
            .dimensions
            .iter()
            .find(|d| d.name.as_str() == name)
            .map(|d| d.name.clone())
    };
    let missing = |name: &str| format!("metric `{metric_id}` has no dimension `{name}`");
    let mut errors = Vec::new();
    let mut found_filters = Vec::with_capacity(filters.len());
    for (i, filter) in filters.iter().enumerate() {
        match dimension(&filter.dimension) {
            Some(dimension) => found_filters.push(DimensionFilter {
                dimension,
                value: filter.value.clone(),
            }),
            None => errors.push(error(
                format!("/query/filters/{i}/dimension"),
                missing(&filter.dimension),
            )),
        }
    }
    let mut groups = Vec::with_capacity(group_by.len());
    for (i, name) in group_by.iter().enumerate() {
        match dimension(name) {
            Some(dimension) => groups.push(dimension),
            None => errors.push(error(format!("/group_by/{i}"), missing(name))),
        }
    }
    if !errors.is_empty() {
        return Err(errors);
    }
    Ok(MetricSource {
        usage: OnceLock::new(),
        metric,
        value,
        filters: found_filters.into(),
        group_by: groups.into(),
    })
}

/// What `monitor` reads at `now`; `None` while it is disabled, snoozed or waits.
fn running_source<'a>(
    monitor: &'a Monitor,
    registry: &'a Registry,
    now: DateTime<Utc>,
) -> Option<Source<'a>> {
    let is_snoozed = monitor.disabled_until.is_some_and(|until| until > now);
    source(&monitor.query, &monitor.group_by, registry)
        .ok()
        .filter(|_| monitor.is_enabled && !is_snoozed)
}

fn filter_dimensions(filters: &[DimensionValue]) -> impl Iterator<Item = &str> {
    filters.iter().map(|filter| filter.dimension.as_str())
}

/// Whether `edited` reads the metric, value, filter dimensions and groups `stored` reads.
fn has_same_metric_reference(edited: &Monitor, stored: &Monitor) -> bool {
    let (
        MonitorQuery::Metric {
            metric_id: edited_id,
            value_name: edited_value,
            filters: edited_filters,
        },
        MonitorQuery::Metric {
            metric_id,
            value_name,
            filters,
        },
    ) = (&edited.query, &stored.query)
    else {
        return false;
    };
    edited_id == metric_id
        && edited_value == value_name
        && filter_dimensions(edited_filters).eq(filter_dimensions(filters))
        && edited.group_by == stored.group_by
}

/// The changes from `before` to `after` at `now`: turning on or off, a snooze or its end, and
/// an edit per other field that differs.
fn changes(before: &Monitor, after: &Monitor, now: DateTime<Utc>) -> Vec<ChangeAction> {
    let mut changes = Vec::new();
    if after.disabled_until != before.disabled_until {
        changes.push(match after.disabled_until {
            Some(until) if until > now => ChangeAction::Snoozed { until },
            Some(_) | None => ChangeAction::Woken,
        });
    }
    let (old, new) = (edited_fields(before), edited_fields(after));
    for (field, value) in new {
        let was = &old[&field];
        if *was != value {
            changes.push(ChangeAction::Edited {
                field,
                before: was.clone(),
                after: value,
            });
        }
    }
    if after.is_enabled != before.is_enabled {
        changes.push(if after.is_enabled {
            ChangeAction::TurnedOn
        } else {
            ChangeAction::TurnedOff
        });
    }
    changes
}

/// `monitor`'s fields as its JSON names them, with those a person doesn't edit field by field
/// set alike, so two monitors' fields differ only where a person edited one: on/off and a
/// snooze have change kinds of their own, and the rest aren't a person's to change.
fn edited_fields(monitor: &Monitor) -> serde_json::Map<String, serde_json::Value> {
    let comparable = Monitor {
        id: Uuid::nil(),
        is_enabled: false,
        disabled_until: None,
        origin: MonitorOrigin::Custom,
        ..monitor.clone()
    };
    match serde_json::to_value(comparable) {
        Ok(serde_json::Value::Object(fields)) => fields,
        _ => unreachable!("a monitor serializes to an object"),
    }
}

/// `write`, a statement that writes one monitor, made one with recording `changes` to it as
/// `actor`'s, each given its id and time by Postgres, and dropping its schedule, so an edit
/// takes effect on a run due at once. It changes one row when it wrote the monitor, and records
/// nothing when it didn't.
fn recorded(
    write: &Statement,
    tenant: TenantId,
    actor: &str,
    changes: &[ChangeAction],
) -> Statement {
    let next = write.params().len() + 1;
    let (tenant_at, actor_at, changes_at) = (next, next + 1, next + 2);
    // Only an edit has `after`, and only a snooze `until`, which the `after` column keeps.
    let sql = format!(
        "WITH written AS ({write} RETURNING monitor_id), \
         rescheduled AS (DELETE FROM monitor_schedules \
          WHERE monitor_id IN (SELECT monitor_id FROM written)), \
         changed AS (INSERT INTO monitor_changes (tenant_id, change_id, monitor_id, actor, kind, \
          field, before, after) \
          SELECT ${tenant_at}, gen_random_uuid(), written.monitor_id, ${actor_at}, change.kind, \
          change.field, change.before, COALESCE(change.after, change.until) \
          FROM written, jsonb_to_recordset(${changes_at}::jsonb) \
          AS change (kind text, field text, before jsonb, after jsonb, until jsonb)) \
         SELECT monitor_id FROM written",
        write = write.sql(),
    );
    let mut params = write.params().to_vec();
    params.extend([
        param("tenant_id", ParamValue::Tenant(tenant)),
        text("actor", actor.to_owned()),
        text("changes", json_text(changes)),
    ]);
    Statement::new(sql, params)
}

/// Whether Postgres text can hold `text`: it has no NUL character.
fn is_storable(text: &str) -> bool {
    !text.contains('\0')
}

/// The fields of a body's `query` that break a query whatever the registry holds, each named by
/// its JSON pointer.
fn query_errors(query: &MonitorQuery) -> Vec<FieldError> {
    let error = |field: String, message: &str| FieldError {
        field,
        message: message.to_owned(),
    };
    match query {
        MonitorQuery::Metric {
            value_name,
            filters,
            ..
        } => {
            let value_name = value_name
                .as_ref()
                .filter(|name| name.is_empty() || !is_storable(name))
                .map(|_| {
                    error(
                        "/query/value_name".to_owned(),
                        "a value name is text without a NUL character",
                    )
                });
            let filters = filters
                .iter()
                .enumerate()
                .filter(|(_, filter)| !is_storable(&filter.value))
                .map(|(i, _)| {
                    error(
                        format!("/query/filters/{i}/value"),
                        "a value can't hold a NUL character",
                    )
                });
            value_name.into_iter().chain(filters).collect()
        }
        MonitorQuery::Sql { sql, .. } if sql.trim().is_empty() || !is_storable(sql) => vec![error(
            "/query/sql".to_owned(),
            "a query is one SELECT statement, without a NUL character",
        )],
        MonitorQuery::Sql { sql, parameters } => parameter_errors(sql, parameters),
    }
}

/// The placeholders `sql` names, as (name, type), in order: each `{name:Type}` whose name is an
/// identifier, outside the quoted strings and identifiers, heredocs and comments in which
/// ClickHouse substitutes none.
fn placeholders(sql: &str) -> Vec<(&str, &str)> {
    let mut found = Vec::new();
    let mut rest = sql;
    while let Some(start) = rest.find(['{', '\'', '"', '`', '-', '#', '/', '$']) {
        let (first, after) = rest[start..].split_at(1);
        rest = match first {
            "{" => {
                let Some(close) = after.find('}') else {
                    break;
                };
                if let Some((name, kind)) = after[..close].split_once(':')
                    && is_identifier(name.trim())
                {
                    found.push((name.trim(), kind.trim()));
                }
                &after[close + 1..]
            }
            "'" | "\"" | "`" => after_quoted(after, first),
            "#" => after_line(after),
            "-" if after.starts_with('-') => after_line(after),
            "/" if after.starts_with('*') => after_block_comment(&after[1..]),
            "$" => after_heredoc(after),
            _ => after,
        };
    }
    found
}

/// Whether `name` is an identifier: a letter or `_`, then letters, digits and `_`.
fn is_identifier(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// What follows the string or identifier quoted by `quote` whose text starts `body`: it ends at
/// a lone `quote`, since a backslash escapes the next character and a doubled quote is one.
fn after_quoted<'a>(body: &'a str, quote: &str) -> &'a str {
    let mut rest = body;
    while let Some(at) = rest.find(|c: char| c == '\\' || quote.starts_with(c)) {
        let (marker, after) = rest[at..].split_at(1);
        rest = if marker == "\\" {
            // Past the escaped character, whatever its width.
            after
                .char_indices()
                .nth(1)
                .map_or("", |(next, _)| &after[next..])
        } else if let Some(doubled) = after.strip_prefix(quote) {
            doubled
        } else {
            return after;
        };
    }
    ""
}

/// What follows the comment that runs to the end of the line `body` starts.
fn after_line(body: &str) -> &str {
    body.find('\n').map_or("", |end| &body[end + 1..])
}

/// What follows the block comment whose text starts `body`; block comments nest.
fn after_block_comment(body: &str) -> &str {
    let mut depth = 1_u32;
    let mut rest = body;
    while let Some(at) = rest.find(['/', '*']) {
        let marker = &rest[at..];
        rest = if let Some(inner) = marker.strip_prefix("/*") {
            depth += 1;
            inner
        } else if let Some(after) = marker.strip_prefix("*/") {
            depth -= 1;
            if depth == 0 {
                return after;
            }
            after
        } else {
            &marker[1..]
        };
    }
    ""
}

/// What follows the heredoc `$tag$...$tag$` whose opening `$` comes just before `body`, or
/// `body` itself when it opens none.
fn after_heredoc(body: &str) -> &str {
    let Some(close) = body.find('$') else {
        return body;
    };
    let tag = &body[..close];
    if !tag.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return body;
    }
    let delimiter = format!("${tag}$");
    let text = &body[close + 1..];
    text.find(&delimiter)
        .map_or("", |end| &text[end + delimiter.len()..])
}

/// What breaks the parameters of a body's `/query/sql`, each named by its JSON pointer: a
/// placeholder with no parameter; a parameter whose name is taken, whose type isn't its
/// placeholder's, or whose text can't be stored.
fn parameter_errors(sql: &str, parameters: &[SqlParameter]) -> Vec<FieldError> {
    let mut errors = Vec::new();
    let mut error = |field: String, message: String| errors.push(FieldError { field, message });
    let used = placeholders(sql);
    for &(name, kind) in &used {
        if !parameters.iter().any(|parameter| parameter.name == name) {
            error(
                "/query/sql".to_owned(),
                format!("the placeholder `{{{name}:{kind}}}` has no parameter"),
            );
        }
    }
    let mut seen = BTreeSet::new();
    for (i, parameter) in parameters.iter().enumerate() {
        let name = parameter.name.as_str();
        if !seen.insert(name) {
            error(
                format!("/query/parameters/{i}/name"),
                format!("another parameter is named `{name}`"),
            );
        }
        if let Some((_, kind)) = used
            .iter()
            .find(|(placeholder, kind)| *placeholder == name && *kind != parameter.r#type)
        {
            error(
                format!("/query/parameters/{i}/type"),
                format!("the SQL's `{{{name}}}` is a {kind}"),
            );
        }
        let texts = [
            ("name", &parameter.name),
            ("type", &parameter.r#type),
            ("value", &parameter.value),
            ("default", &parameter.default),
        ];
        for (field, text) in texts {
            if !is_storable(text) {
                error(
                    format!("/query/parameters/{i}/{field}"),
                    "a value can't hold a NUL character".to_owned(),
                );
            }
        }
    }
    errors
}

/// The fields of `monitor` that break a monitor whatever its metric, each named by its JSON
/// pointer.
fn field_errors(monitor: &NewMonitor) -> Vec<FieldError> {
    let mut errors = query_errors(&monitor.query);
    let error = |field: &str, message: &str| FieldError {
        field: field.to_owned(),
        message: message.to_owned(),
    };

    if monitor.name.trim().is_empty()
        || monitor.name.chars().count() > NAME_LENGTH_MAX
        || !is_storable(&monitor.name)
    {
        errors.push(error(
            "/name",
            &format!("a name is 1 to {NAME_LENGTH_MAX} characters, one of them visible"),
        ));
    }
    if !is_storable(&monitor.description) {
        errors.push(error(
            "/description",
            "a description can't hold a NUL character",
        ));
    }
    errors.extend(schedule_errors(monitor));
    if let MonitorCondition::Threshold {
        comparison,
        thresholds,
        min_count,
    } = monitor.condition
    {
        for (field, message) in threshold_errors(thresholds, comparison) {
            errors.push(error(field, message));
        }
        if min_count > MIN_COUNT_MAX {
            errors.push(error(
                "/condition/min_count",
                &format!("a minimum count is at most {MIN_COUNT_MAX}"),
            ));
        }
    }
    let is_setup = monitor.category == MonitorCategory::Setup;
    match &monitor.setting_key {
        Some(key) if !is_setup || key.is_empty() || !is_storable(key) => errors.push(error(
            "/setting_key",
            "only a setup monitor names a setting, as non-empty text",
        )),
        None if is_setup => errors.push(error(
            "/setting_key",
            "a setup monitor names the harness setting it is about",
        )),
        Some(_) | None => {}
    }
    errors.extend(group_by_errors(&monitor.group_by));
    errors
}

/// What breaks `monitor`'s range, run period, delay and trigger, each against what Postgres and
/// the run log keep.
fn schedule_errors(monitor: &NewMonitor) -> Vec<FieldError> {
    let mut errors = Vec::new();
    let mut error = |field: &str, message: String| {
        errors.push(FieldError {
            field: field.to_owned(),
            message,
        });
    };
    let days_kept = runner::RUNS_KEPT_SECONDS / (24 * 60 * 60);
    if monitor.range_seconds == 0 || monitor.range_seconds > SECONDS_MAX {
        error(
            "/range_seconds",
            format!("a range is 1 to {SECONDS_MAX} seconds"),
        );
    }
    if !(EVERY_SECONDS_MIN..=SECONDS_MAX).contains(&monitor.every_seconds) {
        error(
            "/every_seconds",
            format!("a monitor runs every {EVERY_SECONDS_MIN} to {SECONDS_MAX} seconds"),
        );
    }
    if monitor.delay_seconds > SECONDS_MAX {
        error(
            "/delay_seconds",
            format!("a delay is at most {SECONDS_MAX} seconds"),
        );
    }
    if !(1..=TRIGGER_RUNS_MAX).contains(&monitor.trigger_from_runs) {
        error(
            "/trigger_from_runs",
            format!("a trigger counts 1 to {TRIGGER_RUNS_MAX} runs"),
        );
    } else if u64::from(monitor.every_seconds) * u64::from(monitor.trigger_from_runs - 1)
        > runner::RUNS_KEPT_SECONDS
    {
        error(
            "/trigger_from_runs",
            format!("a trigger's runs fall within the {days_kept} days of runs scry keeps"),
        );
    }
    if !(1..=monitor.trigger_from_runs).contains(&monitor.trigger_after_runs) {
        error(
            "/trigger_after_runs",
            "a trigger needs 1 to `trigger_from_runs` crossing runs".to_owned(),
        );
    }
    errors
}

/// What breaks `group_by`: a dimension named twice, or a name that is empty or can't be stored.
fn group_by_errors(group_by: &[String]) -> Vec<FieldError> {
    let mut errors = Vec::new();
    let mut seen = BTreeSet::new();
    for (i, dimension) in group_by.iter().enumerate() {
        let message = if dimension.is_empty() || !is_storable(dimension) {
            "a dimension's name is text without a NUL character"
        } else if !seen.insert(dimension) {
            "a dimension is named once"
        } else {
            continue;
        };
        errors.push(FieldError {
            field: format!("/group_by/{i}"),
            message: message.to_owned(),
        });
    }
    errors
}

/// What breaks `thresholds` read by `comparison`: a level that resolves on its firing side, or a
/// warning level that isn't on the quiet side of the critical one.
fn threshold_errors(
    thresholds: Thresholds,
    comparison: Comparison,
) -> Vec<(&'static str, &'static str)> {
    let mut errors: Vec<_> = thresholds
        .levels()
        .filter(|(_, level)| comparison.is_past(level.value, level.resolves_at()))
        .map(|(severity, _)| {
            let field = match severity {
                Severity::Critical => "/condition/thresholds/critical/resolve_at",
                Severity::Warning => "/condition/thresholds/warning/resolve_at",
            };
            (
                field,
                "a level resolves at its value or past it, on the quiet side",
            )
        })
        .collect();
    if let Thresholds::Both { critical, warning } = thresholds
        && comparison.is_met(warning.value, critical.value)
    {
        errors.push((
            "/condition/thresholds/warning/value",
            "a warning level is on the quiet side of the critical one",
        ));
    }
    errors
}

/// What compiling `source` over `range` refuses beyond its names, such as a dropped required
/// dimension, as the field at fault; a range the metric's calendar refuses names the field
/// `range_field` picks for that refusal.
fn compile_error(
    source: &MetricSource<'_>,
    range: TimeRange,
    range_field: impl FnOnce(&CompileError) -> &'static str,
) -> Option<FieldError> {
    let err = source.metric.series_limit(&source.query(range)).err()?;
    Some(compile_field_error(&err, range_field))
}

/// The field a compile refusal `err` is at fault in.
fn compile_field_error(
    err: &CompileError,
    range_field: impl FnOnce(&CompileError) -> &'static str,
) -> FieldError {
    let field = match err {
        CompileError::RangeOutsideCalendar { .. }
        | CompileError::BucketWiderThanCalendar
        | CompileError::TooManyBuckets => range_field(err),
        CompileError::UnknownFilterDimension { .. } => "/query/filters",
        CompileError::UnknownGroupByDimension { .. }
        | CompileError::RequiredDimensionDropped { .. } => "/group_by",
        CompileError::UnknownValue { .. } => "/query/value_name",
        CompileError::NoSql => "/query/metric_id",
    };
    FieldError {
        field: field.to_owned(),
        message: err.to_string(),
    }
}

/// The fields of new `monitor`'s metric query that its metric refuses, by name or for the run
/// due at `now`.
fn new_metric_errors(
    monitor: &Monitor,
    registry: &Registry,
    now: DateTime<Utc>,
) -> Vec<FieldError> {
    match source(&monitor.query, &monitor.group_by, registry) {
        Ok(Source::Metric(source)) => run_compile_error(monitor, &source, now)
            .into_iter()
            .collect(),
        Ok(Source::Sql { .. }) => Vec::new(),
        Err(errors) => errors,
    }
}

/// The fields of the edit of `before` into `after` that its metric refuses for the run due at
/// `now`: those of a new monitor when the edit changes the metric reference, and what compiling
/// refuses when it changes only the range or the delay. A monitor that keeps its reference may
/// keep one the registry can't answer yet.
fn edited_metric_errors(
    before: &Monitor,
    after: &Monitor,
    registry: &Registry,
    now: DateTime<Utc>,
) -> Vec<FieldError> {
    if !has_same_metric_reference(after, before) {
        return new_metric_errors(after, registry, now);
    }
    let is_same_range =
        (after.range_seconds, after.delay_seconds) == (before.range_seconds, before.delay_seconds);
    if is_same_range {
        return Vec::new();
    }
    match source(&after.query, &after.group_by, registry) {
        Ok(Source::Metric(source)) => run_compile_error(after, &source, now).into_iter().collect(),
        Ok(Source::Sql { .. }) | Err(_) => Vec::new(),
    }
}

/// What compiling `monitor`'s metric `source` refuses for the run due at `now`, as the field at
/// fault; `None` for a range of 0 seconds, which is `schedule_errors`' to refuse.
fn run_compile_error(
    monitor: &Monitor,
    source: &MetricSource<'_>,
    now: DateTime<Utc>,
) -> Option<FieldError> {
    let range = runner::run_range(monitor.range_seconds, monitor.delay_seconds, now).ok()?;
    // A range that starts in the calendar until the delay moves it out is the delay's fault.
    let undelayed_start = now - TimeDelta::seconds(i64::from(monitor.range_seconds));
    compile_error(source, range, |err| {
        let is_delay_at_fault = matches!(
            err,
            CompileError::RangeOutsideCalendar { earliest, .. } if undelayed_start >= *earliest
        );
        if is_delay_at_fault {
            "/delay_seconds"
        } else {
            "/range_seconds"
        }
    })
}

/// The monitor a person creates from `body` under `id`, or a validation problem naming each
/// field it breaks, its metric's for the run due at `now` included: the one parser of a save and
/// a backtest.
fn parsed_new_monitor(
    id: Uuid,
    body: Result<Json<NewMonitor>, JsonRejection>,
    registry: &Registry,
    now: DateTime<Utc>,
) -> Result<Monitor, Problem> {
    let new = parse_body(body)?;
    let mut errors = field_errors(&new);
    let monitor = Monitor::created(id, new);
    errors.extend(new_metric_errors(&monitor, registry, now));
    refuse_errors(errors)?;
    Ok(monitor)
}

/// Refuses a monitor with any field error.
fn refuse_errors(errors: Vec<FieldError>) -> Result<(), Problem> {
    if errors.is_empty() {
        Ok(())
    } else {
        Err(Problem::validation(errors))
    }
}

/// The body, or a validation problem saying why it doesn't parse.
fn parse_body<T>(body: Result<Json<T>, JsonRejection>) -> Result<T, Problem> {
    body.map(|Json(body)| body).map_err(|rejection| {
        Problem::validation(vec![FieldError {
            field: String::new(),
            message: rejection.body_text(),
        }])
    })
}

fn name_taken(name: &str) -> Problem {
    Problem::detailed(
        ProblemKind::Conflict,
        format!("another monitor is named `{name}`"),
    )
}

impl From<Monitor> for NewMonitor {
    /// The body that saves `monitor` as it is.
    fn from(monitor: Monitor) -> Self {
        let Monitor {
            id: _,
            requires_state: _,
            name,
            condition,
            query,
            group_by,
            range_seconds,
            every_seconds,
            delay_seconds,
            trigger_after_runs,
            trigger_from_runs,
            on_no_data,
            is_per_group,
            disabled_until,
            category,
            setting_key,
            description,
            is_enabled,
            origin: _,
        } = monitor;
        Self {
            name,
            condition,
            query,
            group_by,
            range_seconds,
            every_seconds,
            delay_seconds,
            trigger_after_runs,
            trigger_from_runs,
            on_no_data,
            is_per_group,
            disabled_until,
            category,
            setting_key,
            description,
            is_enabled,
        }
    }
}

impl Monitor {
    /// The monitor a person creates from `new`, under `id`: the tenant's own.
    fn created(id: Uuid, new: NewMonitor) -> Self {
        let NewMonitor {
            name,
            condition,
            query,
            group_by,
            range_seconds,
            every_seconds,
            delay_seconds,
            trigger_after_runs,
            trigger_from_runs,
            on_no_data,
            is_per_group,
            disabled_until,
            category,
            setting_key,
            description,
            is_enabled,
        } = new;
        Self {
            id,
            requires_state: None,
            name,
            condition,
            query,
            group_by,
            range_seconds,
            every_seconds,
            delay_seconds,
            trigger_after_runs,
            trigger_from_runs,
            on_no_data,
            is_per_group,
            disabled_until,
            category,
            setting_key,
            description,
            is_enabled,
            origin: MonitorOrigin::Custom,
        }
    }
}

/// The `monitor_id` path parameter, parsed where it enters; text that isn't a UUID names no
/// monitor.
pub(crate) struct MonitorPath(pub(crate) Uuid);

impl<S: Send + Sync> FromRequestParts<S> for MonitorPath {
    type Rejection = Problem;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Problem> {
        let Path(monitor_id) = Path::<String>::from_request_parts(parts, state)
            .await
            .map_err(|rejection| {
                Problem::detailed(ProblemKind::InvalidRequest, rejection.body_text())
            })?;
        monitor_id
            .parse()
            .map(Self)
            .map_err(|_| monitor_not_found(&monitor_id))
    }
}

/// The problem of an id that names no monitor.
fn monitor_not_found(monitor_id: &str) -> Problem {
    Problem::detailed(
        ProblemKind::NotFound,
        format!("no monitor has the id `{monitor_id}`"),
    )
}

/// The tenant's monitors, by name.
async fn fetch_monitors(app: &App, tenant: TenantId) -> Result<Vec<StoredMonitor>, Problem> {
    let stored: Vec<StoredMonitor> = app
        .stores
        .postgres
        .fetch(tenant, &monitors_query())
        .await
        .map_err(Problem::internal)?;
    Ok(stored.into_iter().map(StoredMonitor::applied).collect())
}

/// The most resolved alerts the inbox lists, the most recently resolved.
pub(crate) const INBOX_RESOLVED_ALERTS_MAX: u32 = 200;

/// Which fired alerts reach both the inbox and external destinations.
pub(crate) const INBOX_ALERT: &str =
    "monitor_id NOT IN (SELECT monitor_id FROM monitors WHERE category = 'resource')";

/// `tenant`'s alerts that belong in Attention's inbox, by firing time: each that fired and is
/// still open, and the [`INBOX_RESOLVED_ALERTS_MAX`] most recently resolved of those that fired
/// before `range` ends and resolved in it or later. A pending alert hasn't fired yet, and a
/// `resource` monitor's alerts badge pipeline health instead, so neither is one.
pub(crate) async fn fetch_inbox_alerts(
    app: &App,
    tenant: TenantId,
    range: TimeRange,
) -> Result<Vec<Alert>, Problem> {
    let monitors = fetch_monitors(app, tenant).await?;
    // A `resource` monitor's alert is no item, so it takes no place under the cap.
    let is_item_sql = INBOX_ALERT;
    let query = CompiledQuery::new(
        format!(
            "SELECT {ALERT_COLUMNS} FROM (\
                (SELECT * FROM alerts WHERE fired_at IS NOT NULL AND resolved_at IS NULL \
                    AND {is_item_sql}) \
                UNION ALL \
                (SELECT * FROM alerts WHERE fired_at < $2 AND resolved_at >= $1 AND {is_item_sql} \
                 ORDER BY resolved_at DESC, alert_id LIMIT $3)) AS alerts \
             ORDER BY fired_at, alert_id"
        ),
        vec![
            param("range_start", ParamValue::Instant(range.start())),
            param("range_end", ParamValue::Instant(range.end())),
            param(
                "resolved_max",
                ParamValue::UInt32(INBOX_RESOLVED_ALERTS_MAX),
            ),
        ],
    );
    let stored: Vec<StoredAlert> = app
        .stores
        .postgres
        .fetch(tenant, &query)
        .await
        .map_err(Problem::internal)?;
    let mut by_monitor = by_monitor(stored);
    let mut alerts = Vec::new();
    for StoredMonitor { monitor, .. } in &monitors {
        let stored = by_monitor.remove(&monitor.id).unwrap_or_default();
        let unit = source(&monitor.query, &monitor.group_by, &app.registry)
            .ok()
            .and_then(|source| source.unit());
        alerts.extend(
            stored
                .into_iter()
                .map(|row| Alert::of(monitor, row.state(unit))),
        );
    }
    Ok(alerts)
}

/// The monitor whose id is `monitor_id`; a not-found problem when it isn't a monitor's id.
async fn fetch_monitor(
    app: &App,
    tenant: TenantId,
    monitor_id: Uuid,
) -> Result<StoredMonitor, Problem> {
    let query = CompiledQuery::new(
        format!("{MONITORS_SQL} WHERE monitor_id = $1::uuid"),
        vec![text("monitor_id", monitor_id.to_string())],
    );
    let mut monitors: Vec<StoredMonitor> = app
        .stores
        .postgres
        .fetch(tenant, &query)
        .await
        .map_err(Problem::internal)?;
    monitors
        .pop()
        .map(StoredMonitor::applied)
        .ok_or_else(|| monitor_not_found(&monitor_id.to_string()))
}

/// Each monitor as a [`Monitor`] beside its last change.
const MONITORS_SQL: &str = "SELECT jsonb_build_object('id', monitor_id, 'name', name, 'requires_state', requires_state, \
    'condition', CASE kind WHEN 'threshold' \
    THEN jsonb_build_object('kind', kind, 'comparison', comparison, 'thresholds', thresholds, \
    'min_count', min_count) \
    ELSE jsonb_build_object('kind', kind, 'severity', severity) END, \
    'query', CASE WHEN sql IS NULL \
    THEN jsonb_build_object('source', 'metric', 'metric_id', metric, 'value_name', value_name, \
    'filters', filters) \
    ELSE jsonb_build_object('source', 'sql', 'sql', sql, 'parameters', sql_parameters) END, \
    'group_by', group_by, 'range_seconds', range_seconds, 'every_seconds', every_seconds, \
    'delay_seconds', delay_seconds, 'trigger_after_runs', trigger_after_runs, \
    'trigger_from_runs', trigger_from_runs, 'on_no_data', on_no_data, \
    'is_per_group', is_per_group, 'disabled_until', disabled_until, \
    'category', category, 'setting_key', setting_key, 'description', description, \
    'is_enabled', is_enabled, 'origin', CASE WHEN is_builtin \
    THEN jsonb_build_object('kind', 'builtin', 'is_edited', overrides IS NOT NULL, 'scope', scope) \
    ELSE jsonb_build_object('kind', 'custom') END) AS monitor, overrides, updated_at FROM monitors";

/// The transaction's tenant's monitors, by name.
fn monitors_query() -> CompiledQuery<StoredMonitor> {
    CompiledQuery::new(format!("{MONITORS_SQL} ORDER BY name, monitor_id"), vec![])
}

/// An alert's columns as [`StoredAlert`] reads them, its `group_values` and `is_no_data` read as
/// one `target`, as the API writes it.
const ALERT_COLUMNS: &str = "alert_id, monitor_id, \
    CASE WHEN is_no_data THEN jsonb_build_object('kind', 'no_data') \
    ELSE jsonb_build_object('kind', 'group', 'group', group_values) END AS target, \
    severity, pending_since, fired_at, resolved_at, value";

/// Every open alert, and each monitor's latest resolved alert.
fn latest_alerts_query() -> CompiledQuery<StoredAlert> {
    CompiledQuery::new(
        format!(
            "SELECT {ALERT_COLUMNS} FROM alerts WHERE resolved_at IS NULL \
             UNION ALL \
             (SELECT DISTINCT ON (monitor_id) {ALERT_COLUMNS} FROM alerts \
              WHERE resolved_at IS NOT NULL \
              ORDER BY monitor_id, resolved_at DESC, alert_id)"
        ),
        vec![],
    )
}

/// The insert of `monitor` as `tenant`'s, which writes nothing when its name is taken.
fn insert_monitor_statement(tenant: TenantId, monitor: &Monitor) -> Statement {
    let mut params = vec![
        param("tenant_id", ParamValue::Tenant(tenant)),
        text("monitor_id", monitor.id.to_string()),
    ];
    params.extend(monitor_params(monitor));
    Statement::new(
        "INSERT INTO monitors (tenant_id, monitor_id, name, kind, metric, value_name, filters, \
         sql, sql_parameters, group_by, range_seconds, every_seconds, delay_seconds, \
         trigger_after_runs, trigger_from_runs, on_no_data, is_per_group, disabled_until, \
         comparison, thresholds, severity, min_count, category, setting_key, description, \
         is_enabled) \
         VALUES ($1, $2::uuid, $3, $4, NULLIF($5, ''), NULLIF($6, ''), $7::jsonb, NULLIF($8, ''), \
         $9::jsonb, $10::jsonb, $11, $12, $13, $14, $15, $16, $17, \
         NULLIF($18, '')::timestamptz, NULLIF($19, ''), NULLIF($20, '')::jsonb, NULLIF($21, ''), \
         $22, $23, NULLIF($24, ''), $25, $26) ON CONFLICT DO NOTHING",
        params,
    )
}

/// The update of built-in monitor `monitor_id`'s overrides to `overrides`.
fn overrides_statement(monitor_id: Uuid, overrides: &Overrides) -> Statement {
    Statement::new(
        "UPDATE monitors SET overrides = $2::jsonb, updated_at = now() \
         WHERE monitor_id = $1::uuid AND is_builtin",
        vec![
            text("monitor_id", monitor_id.to_string()),
            text(
                "overrides",
                serde_json::to_string(overrides).expect("overrides serialize"),
            ),
        ],
    )
}

/// The drop of built-in monitor `monitor_id`'s overrides, back to scry's definition.
fn reset_overrides_statement(monitor_id: Uuid) -> Statement {
    Statement::new(
        "UPDATE monitors SET overrides = NULL, updated_at = now() \
         WHERE monitor_id = $1::uuid AND is_builtin",
        vec![text("monitor_id", monitor_id.to_string())],
    )
}

/// The update of the stored monitor of `monitor`'s id to `monitor`, which writes nothing when
/// another monitor has its name.
fn update_monitor_statement(monitor: &Monitor) -> Statement {
    let mut params = vec![text("monitor_id", monitor.id.to_string())];
    params.extend(monitor_params(monitor));
    Statement::new(
        "UPDATE monitors SET name = $2, kind = $3, metric = NULLIF($4, ''), \
         value_name = NULLIF($5, ''), filters = $6::jsonb, sql = NULLIF($7, ''), \
         sql_parameters = $8::jsonb, group_by = $9::jsonb, range_seconds = $10, \
         every_seconds = $11, delay_seconds = $12, trigger_after_runs = $13, \
         trigger_from_runs = $14, on_no_data = $15, is_per_group = $16, \
         disabled_until = NULLIF($17, '')::timestamptz, comparison = NULLIF($18, ''), \
         thresholds = NULLIF($19, '')::jsonb, severity = NULLIF($20, ''), min_count = $21, \
         category = $22, setting_key = NULLIF($23, ''), description = $24, is_enabled = $25, \
         updated_at = now() \
         WHERE monitor_id = $1::uuid \
         AND NOT EXISTS (SELECT 1 FROM monitors other WHERE other.name = $2 AND other.monitor_id <> $1::uuid)",
        params,
    )
}

/// `monitor`'s editable fields, in the column order both writes bind them. Each optional text
/// is never empty when present, so the empty text binds null.
fn monitor_params(monitor: &Monitor) -> [Param; 24] {
    let (metric, value_name, filters, sql, parameters) = match &monitor.query {
        MonitorQuery::Metric {
            metric_id,
            value_name,
            filters,
        } => (
            metric_id.to_string(),
            value_name.clone().unwrap_or_default(),
            json_text(filters),
            String::new(),
            "[]".to_owned(),
        ),
        MonitorQuery::Sql { sql, parameters } => (
            String::new(),
            String::new(),
            "[]".to_owned(),
            sql.clone(),
            json_text(parameters),
        ),
    };
    let (comparison, thresholds, severity, min_count) = match monitor.condition {
        MonitorCondition::Threshold {
            comparison,
            thresholds,
            min_count,
        } => (
            comparison.as_str(),
            serde_json::to_string(&thresholds).expect("thresholds serialize"),
            "",
            min_count,
        ),
        MonitorCondition::Match { severity } => ("", String::new(), severity.as_str(), 0),
    };
    [
        text("name", monitor.name.clone()),
        text("kind", monitor.condition.kind().to_owned()),
        text("metric", metric),
        text("value_name", value_name),
        text("filters", filters),
        text("sql", sql),
        text("sql_parameters", parameters),
        text("group_by", json_text(&monitor.group_by)),
        param("range_seconds", ParamValue::UInt32(monitor.range_seconds)),
        param("every_seconds", ParamValue::UInt32(monitor.every_seconds)),
        param("delay_seconds", ParamValue::UInt32(monitor.delay_seconds)),
        param(
            "trigger_after_runs",
            ParamValue::UInt32(monitor.trigger_after_runs),
        ),
        param(
            "trigger_from_runs",
            ParamValue::UInt32(monitor.trigger_from_runs),
        ),
        text("on_no_data", monitor.on_no_data.as_str().to_owned()),
        param("is_per_group", ParamValue::Bool(monitor.is_per_group)),
        // Postgres reads RFC 3339 text exactly.
        text(
            "disabled_until",
            monitor
                .disabled_until
                .map_or_default(|until| until.to_rfc3339()),
        ),
        text("comparison", comparison.to_owned()),
        text("thresholds", thresholds),
        text("severity", severity.to_owned()),
        param("min_count", ParamValue::UInt64(min_count)),
        text("category", monitor.category.as_str().to_owned()),
        text(
            "setting_key",
            monitor.setting_key.clone().unwrap_or_default(),
        ),
        text("description", monitor.description.clone()),
        param("is_enabled", ParamValue::Bool(monitor.is_enabled)),
    ]
}

/// A monitor's filters or groups, or an alert's group, as JSON text for a `jsonb` column.
fn json_text<T: Serialize>(list: &[T]) -> String {
    serde_json::to_string(list).expect("a list of strings or dimension values serializes")
}

/// A finite double, or null, as text for a `double precision` parameter, which has no binding
/// of its own: Postgres reads Rust's shortest round-trip text exactly, and the empty text binds
/// null through `NULLIF`.
fn optional_float_text(value: Option<f64>) -> String {
    value.map_or_default(|value| value.to_string())
}

fn param(name: &str, value: ParamValue) -> Param {
    Param {
        name: name.into(),
        value,
    }
}

fn text(name: &str, value: String) -> Param {
    param(name, ParamValue::Text(value))
}

#[cfg(test)]
pub(crate) mod tests {
    use scry_query::{Dimension, EmptyBucket, MetricSource, MetricValue};
    use scry_schema::DataClass;

    use super::*;

    /// A metric `id` with `dimensions` and one count, whose records are never read.
    pub(crate) fn metric(id: &str, dimensions: &[&str]) -> MetricDef {
        MetricDef {
            id: id.parse().expect("a valid metric id"),
            description: "A test metric.".into(),
            class: DataClass::Meta,
            dimensions: dimensions
                .iter()
                .map(|&name| Dimension {
                    name: name.parse().expect("an identifier"),
                    description: "A test dimension.".into(),
                    class: DataClass::Meta,
                    is_required: false,
                })
                .collect(),
            source: MetricSource::Sql(
                "SELECT tenant_id, ts, event_id AS sample FROM core_llm_call".into(),
            ),
            values: Box::new([MetricValue {
                name: "count".parse().expect("an identifier"),
                description: "A test value.".into(),
                unit: scry_query::MetricUnit::Count,
                sql: "toFloat64(count())".into(),
                is_additive: true,
                empty_bucket: EmptyBucket::Zero,
            }]),
        }
    }

    /// A critical level at `value`, resolving there.
    pub(crate) const fn critical(value: f64) -> Thresholds {
        Thresholds::Critical(Level {
            value,
            resolve_at: None,
        })
    }

    /// A threshold condition firing at or above `thresholds`, from `min_count` samples.
    pub(crate) const fn at_least(thresholds: Thresholds, min_count: u64) -> MonitorCondition {
        MonitorCondition::Threshold {
            comparison: Comparison::AtLeast,
            thresholds,
            min_count,
        }
    }

    /// A threshold monitor on `metric_id`, firing at 5 or more per `group_by`.
    pub(crate) fn monitor(metric_id: &str, group_by: &[&str]) -> NewMonitor {
        NewMonitor {
            name: "Errors".to_owned(),
            condition: at_least(critical(5.0), 0),
            query: MonitorQuery::Metric {
                metric_id: metric_id.parse().expect("a valid metric id"),
                value_name: None,
                filters: Vec::new(),
            },
            group_by: group_by.iter().map(|&d| d.to_owned()).collect(),
            range_seconds: 600,
            every_seconds: 60,
            delay_seconds: 0,
            trigger_after_runs: 1,
            trigger_from_runs: 1,
            on_no_data: OnNoData::Resolve,
            is_per_group: true,
            disabled_until: None,
            category: MonitorCategory::Behaviour,
            setting_key: None,
            description: String::new(),
            is_enabled: true,
        }
    }

    /// `new` with `filter` among its metric query's filters.
    fn filtered(mut new: NewMonitor, dimension: &str, value: &str) -> NewMonitor {
        if let MonitorQuery::Metric { filters, .. } = &mut new.query {
            filters.push(DimensionValue {
                dimension: dimension.to_owned(),
                value: value.to_owned(),
            });
        }
        new
    }

    fn registry() -> Registry {
        Registry::new([metric("test.errors", &["harness", "class"])]).expect("unique ids")
    }

    fn fields(errors: &[FieldError]) -> Vec<&str> {
        errors.iter().map(|error| error.field.as_str()).collect()
    }

    /// When the tests' monitors are saved, in January 2027.
    fn saved_at() -> DateTime<Utc> {
        DateTime::from_timestamp(1_800_000_000, 0).expect("a valid instant")
    }

    /// What `registry` refuses of `new`, saved at [`saved_at`].
    fn metric_errors_of(new: &NewMonitor, registry: &Registry) -> Vec<FieldError> {
        let monitor = Monitor::created(Uuid::nil(), new.clone());
        new_metric_errors(&monitor, registry, saved_at())
    }

    /// What [`registry`] refuses of the edit of `before` into `after`, saved at [`saved_at`].
    fn edit_errors_of(before: &Monitor, after: &Monitor) -> Vec<FieldError> {
        edited_metric_errors(before, after, &registry(), saved_at())
    }

    #[test]
    fn a_threshold_fires_at_and_beyond_it_and_never_on_a_value_that_isnt_finite() {
        assert!(Comparison::AtLeast.is_met(5.0, 5.0));
        assert!(!Comparison::AtLeast.is_met(4.9, 5.0));
        assert!(Comparison::AtMost.is_met(5.0, 5.0));
        assert!(!Comparison::AtMost.is_met(5.1, 5.0));
        for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert!(!Comparison::AtLeast.is_met(value, 5.0));
            assert!(!Comparison::AtMost.is_met(value, 5.0));
        }
    }

    #[test]
    fn a_patch_leaves_a_snooze_when_absent_ends_it_when_null_and_sets_it_when_a_time() {
        let until = |body: serde_json::Value| {
            serde_json::from_value::<MonitorPatch>(body)
                .expect("parses")
                .disabled_until
        };
        assert_eq!(until(serde_json::json!({})), None);
        assert_eq!(
            until(serde_json::json!({ "disabled_until": null })),
            Some(None)
        );
        let time = saved_at();
        assert_eq!(
            until(serde_json::json!({ "disabled_until": time })),
            Some(Some(time))
        );
    }

    #[test]
    fn a_query_answer_carries_what_clickhouse_read_as_one_object_or_null() {
        let read = |read| {
            let answer = QueryAnswerBody::from(runner::QueryAnswer {
                columns: Vec::new(),
                column_types: Box::new([]),
                rows: Vec::new(),
                is_truncated: false,
                read,
            });
            serde_json::to_value(answer).expect("serializes")["read"].clone()
        };
        assert_eq!(read(None), serde_json::Value::Null);
        let stats = ReadStats {
            rows_read: 3,
            bytes_read: 40,
            elapsed: std::time::Duration::from_micros(5_900),
        };
        assert_eq!(
            read(Some(stats)),
            serde_json::json!({ "rows_read": 3, "bytes_read": 40, "elapsed_ms": 5 })
        );
    }

    #[test]
    fn a_metric_query_compiles_to_a_sql_query_with_its_columns_and_filter_values_as_parameters() {
        let registry = registry();
        let compiled = |new: &NewMonitor| {
            let Ok(Source::Metric(source)) = source(&new.query, &new.group_by, &registry) else {
                panic!("the monitor reads its metric");
            };
            let CompiledSql { sql, parameters } = source.compiled_sql().expect("compiles");
            (sql, parameters)
        };
        let grouped = filtered(monitor("test.errors", &["harness"]), "class", "crash");
        let (sql, parameters) = compiled(&grouped);
        // The columns a metric read answers with: the kept dimensions, `samples` and `value`.
        assert!(
            sql.starts_with(
                "SELECT\n    ifNull(tupleElement(`metric.dimensions`, 1), '') AS `harness`,\n    \
                 `metric.samples` AS samples,\n    `value.count` AS value\nFROM (\n"
            ),
            "{sql}"
        );
        // No page: the run reads every group, up to its own row limit.
        assert!(!sql.contains("LIMIT") && !sql.contains("OFFSET"), "{sql}");
        let parameter = |name: &str, r#type: &str, value: &str| SqlParameter {
            name: name.to_owned(),
            r#type: r#type.to_owned(),
            value: value.to_owned(),
            default: value.to_owned(),
        };
        assert_eq!(parameters, [parameter("filter_0", "String", "crash")]);
        // Saved as a SQL monitor's query, it names a parameter for each placeholder.
        assert_eq!(parameter_errors(&sql, &parameters), []);

        // A metric that keeps no dimension has one row, and no filter binds no value.
        let (merged, merged_parameters) = compiled(&monitor("test.errors", &[]));
        assert!(
            merged.starts_with(
                "SELECT\n    `metric.samples` AS samples,\n    `value.count` AS value\nFROM ("
            ),
            "{merged}"
        );
        assert_eq!(merged_parameters, []);
    }

    #[test]
    fn a_runs_status_carries_its_error_and_is_stored_as_its_kind_and_error_columns() {
        let failed = RunStatus::QueryFailed {
            error: "boom".to_owned(),
        };
        assert_eq!(
            serde_json::to_value(&failed).expect("serializes"),
            serde_json::json!({ "kind": "query_failed", "error": "boom" })
        );
        assert_eq!(
            serde_json::to_value(RunStatus::Ok).expect("serializes"),
            serde_json::json!({ "kind": "ok" })
        );
        for status in [
            RunStatus::Ok,
            failed,
            RunStatus::RowsUnfit {
                error: "two rows".to_owned(),
            },
            RunStatus::WriteFailed,
        ] {
            let kind = status.kind();
            let stored = RunStatus::from_columns(kind, status.clone().into_error());
            assert_eq!(stored, status);
        }
    }

    #[test]
    fn a_monitors_origin_says_whether_scry_seeded_it_with_its_scope_and_edit() {
        let origin =
            |monitor: Monitor| serde_json::to_value(monitor).expect("serializes")["origin"].clone();
        let custom = Monitor::created(Uuid::nil(), monitor("test.errors", &[]));
        assert_eq!(
            origin(custom.clone()),
            serde_json::json!({ "kind": "custom" })
        );
        let shipped = Monitor {
            origin: builtin(true),
            ..custom
        };
        assert_eq!(
            origin(shipped),
            serde_json::json!({ "kind": "builtin", "is_edited": true, "scope": "tenant" })
        );
    }

    #[test]
    fn a_page_token_parses_back_to_the_cursor_it_was_written_from() {
        let change = ChangeCursor {
            changed_at_nanos: 1_800_000_000_000_000_000,
            change_id: Uuid::max(),
        };
        assert_eq!(
            change.to_string().parse::<ChangeCursor>().ok(),
            Some(change)
        );
        let run = RunCursor {
            scheduled_at_nanos: 1_800_000_000_000_000_000,
        };
        assert_eq!(run.to_string().parse::<RunCursor>().ok(), Some(run));
        assert!("18fb.not-a-uuid".parse::<ChangeCursor>().is_err());
        assert!("not hex".parse::<RunCursor>().is_err());
    }

    #[test]
    fn each_enum_spells_itself_as_serde_does_and_the_tables_check() {
        fn spelled<T: Serialize>(value: T) -> String {
            let serialized = serde_json::to_value(value).expect("serializes");
            serialized.as_str().expect("a name").to_owned()
        }
        for comparison in [Comparison::AtLeast, Comparison::AtMost] {
            assert_eq!(spelled(comparison), comparison.as_str());
        }
        let categories = [
            MonitorCategory::Behaviour,
            MonitorCategory::DataLoss,
            MonitorCategory::Setup,
            MonitorCategory::Resource,
        ];
        for category in categories {
            assert_eq!(spelled(category), category.as_str());
        }
        assert_eq!(
            categories.map(MonitorCategory::as_str),
            ["behaviour", "data_loss", "setup", "resource"]
        );
        let conditions = [
            at_least(critical(1.0), 0),
            MonitorCondition::Match {
                severity: Severity::Warning,
            },
        ];
        for condition in conditions {
            let serialized = serde_json::to_value(condition).expect("serializes");
            assert_eq!(serialized["kind"], condition.kind());
        }
        for on_no_data in [OnNoData::Keep, OnNoData::Resolve, OnNoData::Alert] {
            assert_eq!(spelled(on_no_data), on_no_data.as_str());
        }
        for severity in [Severity::Warning, Severity::Critical] {
            assert_eq!(spelled(severity), severity.as_str());
        }
        let statuses = [
            RunStatus::Ok,
            RunStatus::QueryFailed {
                error: "e".to_owned(),
            },
            RunStatus::RowsUnfit {
                error: "e".to_owned(),
            },
            RunStatus::WriteFailed,
        ];
        for status in statuses {
            let kind = status.kind();
            assert_eq!(spelled(kind), kind.as_str());
            let serialized = serde_json::to_value(&status).expect("serializes");
            assert_eq!(serialized["kind"], kind.as_str());
        }
    }

    #[test]
    fn a_monitor_on_its_metrics_own_dimensions_is_accepted() {
        let new = filtered(monitor("test.errors", &["harness"]), "class", "rate_limit");
        assert_eq!(fields(&field_errors(&new)), [] as [&str; 0]);
        assert_eq!(
            fields(&metric_errors_of(&new, &registry())),
            [] as [&str; 0]
        );
    }

    #[test]
    fn a_monitor_names_each_field_that_breaks_its_rules() {
        let mut new = filtered(
            monitor("test.errors", &["harness", "model", "harness"]),
            "project",
            "x\0",
        );
        new.name = " ".to_owned();
        new.description = "a\0b".to_owned();
        new.range_seconds = 0;
        new.every_seconds = 9;
        new.trigger_after_runs = 2;
        new.condition = at_least(critical(5.0), u64::MAX);
        assert_eq!(
            fields(&field_errors(&new)),
            [
                "/query/filters/0/value",
                "/name",
                "/description",
                "/range_seconds",
                "/every_seconds",
                "/trigger_after_runs",
                "/condition/min_count",
                "/group_by/2"
            ]
        );
        assert_eq!(
            fields(&metric_errors_of(&new, &registry())),
            ["/query/filters/0/dimension", "/group_by/1"]
        );
    }

    /// A built-in monitor's origin: tenant-scoped, edited when `is_edited`.
    fn builtin(is_edited: bool) -> MonitorOrigin {
        MonitorOrigin::Builtin {
            is_edited,
            scope: MonitorScope::Tenant,
        }
    }

    /// A new monitor's JSON, with `condition` as its condition.
    fn with_condition(condition: serde_json::Value) -> serde_json::Value {
        let mut json =
            serde_json::to_value(Monitor::created(Uuid::nil(), monitor("test.errors", &[])))
                .expect("serializes");
        let fields = json.as_object_mut().expect("an object");
        for field in ["id", "origin"] {
            fields.remove(field);
        }
        json["condition"] = condition;
        json
    }

    /// Why `json` doesn't parse as a new monitor.
    fn refusal(json: serde_json::Value) -> String {
        serde_json::from_value::<NewMonitor>(json)
            .expect_err("refused")
            .to_string()
    }

    #[test]
    fn a_condition_carries_its_kinds_settings_and_refuses_another_kinds() {
        let threshold = serde_json::json!({
            "kind": "threshold",
            "comparison": "at_least",
            "thresholds": {
                "critical": { "value": 5.0, "resolve_at": 4.0 },
                "warning": { "value": 3.0, "resolve_at": null },
            },
            "min_count": 20,
        });
        let matching = serde_json::json!({ "kind": "match", "severity": "warning" });
        for (json, condition) in [
            (
                threshold.clone(),
                MonitorCondition::Threshold {
                    comparison: Comparison::AtLeast,
                    thresholds: Thresholds::Both {
                        critical: Level {
                            value: 5.0,
                            resolve_at: Some(4.0),
                        },
                        warning: Level {
                            value: 3.0,
                            resolve_at: None,
                        },
                    },
                    min_count: 20,
                },
            ),
            (
                matching.clone(),
                MonitorCondition::Match {
                    severity: Severity::Warning,
                },
            ),
        ] {
            let parsed: NewMonitor =
                serde_json::from_value(with_condition(json.clone())).expect("parses");
            assert_eq!(parsed.condition, condition);
            assert_eq!(serde_json::to_value(condition).expect("serializes"), json);
        }

        // Another kind's setting, or a missing one, is refused as the body parses.
        let mut match_with_thresholds = matching;
        match_with_thresholds["thresholds"] = threshold["thresholds"].clone();
        let mut threshold_with_severity = threshold.clone();
        threshold_with_severity["severity"] = serde_json::json!("critical");
        let mut threshold_without_thresholds = threshold;
        threshold_without_thresholds
            .as_object_mut()
            .expect("an object")
            .remove("thresholds");
        for (json, message) in [
            (match_with_thresholds, "unknown field `thresholds`"),
            (threshold_with_severity, "unknown field `severity`"),
            (threshold_without_thresholds, "missing field `thresholds`"),
        ] {
            let refusal = refusal(with_condition(json));
            assert!(refusal.contains(message), "{refusal}");
        }
    }

    #[test]
    fn thresholds_set_a_level_and_keep_their_json() {
        let none = serde_json::json!({ "critical": null, "warning": null });
        let refusal = refusal(with_condition(serde_json::json!({
            "kind": "threshold",
            "comparison": "at_least",
            "thresholds": none,
            "min_count": 0,
        })));
        assert!(
            refusal.contains("`thresholds` sets a critical or a warning level"),
            "{refusal}"
        );
        let level = Level {
            value: 2.0,
            resolve_at: Some(1.0),
        };
        let level_json = serde_json::json!({ "value": 2.0, "resolve_at": 1.0 });
        for (thresholds, json) in [
            (
                Thresholds::Critical(level),
                serde_json::json!({ "critical": level_json, "warning": null }),
            ),
            (
                Thresholds::Warning(level),
                serde_json::json!({ "critical": null, "warning": level_json }),
            ),
        ] {
            assert_eq!(serde_json::to_value(thresholds).expect("serializes"), json);
            assert_eq!(
                serde_json::from_value::<Thresholds>(json).expect("parses"),
                thresholds
            );
        }
    }

    #[test]
    fn a_sql_query_is_text() {
        let mut new = monitor("test.errors", &[]);
        new.condition = MonitorCondition::Match {
            severity: Severity::Warning,
        };
        new.query = MonitorQuery::Sql {
            sql: " ".to_owned(),
            parameters: Vec::new(),
        };
        assert_eq!(fields(&field_errors(&new)), ["/query/sql"]);
        new.query = MonitorQuery::Sql {
            sql: "SELECT 1".to_owned(),
            parameters: Vec::new(),
        };
        assert_eq!(fields(&field_errors(&new)), [] as [&str; 0]);
        // SQL names no metric, so the registry has nothing to refuse.
        assert_eq!(
            fields(&metric_errors_of(&new, &registry())),
            [] as [&str; 0]
        );
    }

    /// A SQL query of `sql` with `parameters`, as (name, type).
    fn sql_query(sql: &str, parameters: &[(&str, &str)]) -> MonitorQuery {
        MonitorQuery::Sql {
            sql: sql.to_owned(),
            parameters: parameters
                .iter()
                .map(|&(name, r#type)| SqlParameter {
                    name: name.to_owned(),
                    r#type: r#type.to_owned(),
                    value: "5".to_owned(),
                    default: "5".to_owned(),
                })
                .collect(),
        }
    }

    #[test]
    #[expect(
        clippy::literal_string_with_formatting_args,
        reason = "ClickHouse placeholders, not format arguments"
    )]
    fn each_placeholder_has_a_parameter_of_its_type() {
        let sql = "SELECT turn_id FROM core_tool_call WHERE note = '{\"a\":1}' \
                   GROUP BY turn_id HAVING count() >= {repeats: UInt32}";
        assert_eq!(placeholders(sql), [("repeats", "UInt32")]);
        let errors = |query: MonitorQuery| fields(&query_errors(&query)).join(" ");
        assert_eq!(errors(sql_query(sql, &[("repeats", "UInt32")])), "");
        assert_eq!(errors(sql_query(sql, &[])), "/query/sql");
        assert_eq!(
            errors(sql_query(sql, &[("repeats", "UInt64")])),
            "/query/parameters/0/type"
        );
        let repeated = query_errors(&sql_query(
            sql,
            &[("repeats", "UInt32"), ("repeats", "UInt32")],
        ));
        assert_eq!(
            repeated,
            [FieldError {
                field: "/query/parameters/1/name".to_owned(),
                message: "another parameter is named `repeats`".to_owned(),
            }]
        );
        // scry binds no placeholder of its own, so `from` is a monitor's name like any other.
        assert_eq!(
            errors(sql_query("SELECT {from:Int64}", &[("from", "Int64")])),
            ""
        );
        assert_eq!(errors(sql_query("SELECT {from:Int64}", &[])), "/query/sql");
    }

    /// The cases the web editor's `placeholdersOf` is tested with too
    /// (`web/apps/app/src/routes/monitors/-components/monitor-draft.test.ts`).
    #[derive(Deserialize)]
    struct PlaceholderCase {
        sql: String,
        placeholders: Vec<(String, String)>,
        /// The ClickHouse a case ran on, with no parameters: it answered a query that names no
        /// placeholder, and refused one that names `example` as `UNKNOWN_QUERY_PARAMETER`.
        #[serde(default)]
        checked_on: Option<String>,
    }

    #[test]
    fn a_placeholder_counts_only_where_clickhouse_substitutes_one() {
        let cases: Vec<PlaceholderCase> =
            serde_json::from_str(include_str!("../tests/fixtures/sql-placeholders.json"))
                .expect("the cases parse");
        assert!(
            cases.iter().any(|case| case.checked_on.is_some()),
            "no case ran on ClickHouse"
        );
        for PlaceholderCase {
            sql,
            placeholders: expected,
            ..
        } in &cases
        {
            let found: Vec<(String, String)> = placeholders(sql)
                .into_iter()
                .map(|(name, kind)| (name.to_owned(), kind.to_owned()))
                .collect();
            assert_eq!(&found, expected, "{sql}");
        }
    }

    proptest::proptest! {
        // The placeholder scan reads whatever SQL a request sends and answers a list.
        #[test]
        fn the_placeholder_scan_never_panics(sql in ".*") {
            let _ = placeholders(&sql);
            let _ = parameter_errors(&sql, &[]);
        }

        // Quotes, comments and heredocs, unbalanced or not, are where a scan could slip.
        #[test]
        fn the_placeholder_scan_never_panics_on_sql_punctuation(
            sql in r#"[{}:'"`\\#/*$\-a-z\n ]{0,40}"#,
        ) {
            let _ = placeholders(&sql);
        }
    }

    #[test]
    fn a_dimension_and_a_parameters_name_and_type_hold_no_nul_character() {
        let mut new = monitor("test.errors", &["", "a\0"]);
        new.query = MonitorQuery::Sql {
            sql: "SELECT 1 AS value".to_owned(),
            parameters: vec![SqlParameter {
                name: "n\0".to_owned(),
                r#type: "UInt\0".to_owned(),
                value: "1".to_owned(),
                default: "1".to_owned(),
            }],
        };
        assert_eq!(
            fields(&field_errors(&new)),
            [
                "/query/parameters/0/name",
                "/query/parameters/0/type",
                "/group_by/0",
                "/group_by/1"
            ]
        );
    }

    #[test]
    fn the_api_schemas_bounds_are_the_checks_bounds() {
        let schema = |schema: utoipa::openapi::RefOr<utoipa::openapi::schema::Schema>| {
            serde_json::to_value(schema).expect("serializes")
        };
        let condition = schema(<MonitorCondition as utoipa::PartialSchema>::schema());
        let threshold = condition["oneOf"]
            .as_array()
            .expect("a schema per kind")
            .iter()
            .find(|variant| variant["properties"]["kind"]["enum"][0] == "threshold")
            .expect("the threshold kind");
        assert_eq!(
            threshold["properties"]["min_count"]["maximum"].as_u64(),
            Some(MIN_COUNT_MAX)
        );
        for schema in [
            schema(<Monitor as utoipa::PartialSchema>::schema()),
            schema(<NewMonitor as utoipa::PartialSchema>::schema()),
        ] {
            let bound = |field: &str, bound: &str| schema["properties"][field][bound].as_u64();
            assert_eq!(bound("range_seconds", "minimum"), Some(1));
            for field in ["range_seconds", "every_seconds", "delay_seconds"] {
                assert_eq!(bound(field, "maximum"), Some(SECONDS_MAX.into()), "{field}");
            }
            assert_eq!(
                bound("every_seconds", "minimum"),
                Some(EVERY_SECONDS_MIN.into())
            );
            for field in ["trigger_after_runs", "trigger_from_runs"] {
                assert_eq!(bound(field, "minimum"), Some(1), "{field}");
                assert_eq!(
                    bound(field, "maximum"),
                    Some(TRIGGER_RUNS_MAX.into()),
                    "{field}"
                );
            }
        }
    }

    #[test]
    fn a_name_a_range_a_trigger_and_a_minimum_count_fit_their_columns() {
        let mut new = monitor("test.errors", &[]);
        new.name = "n".repeat(NAME_LENGTH_MAX);
        new.range_seconds = SECONDS_MAX;
        new.every_seconds = 3600;
        new.trigger_after_runs = TRIGGER_RUNS_MAX;
        new.trigger_from_runs = TRIGGER_RUNS_MAX;
        new.condition = at_least(critical(5.0), MIN_COUNT_MAX);
        assert_eq!(fields(&field_errors(&new)), [] as [&str; 0]);
        new.name.push('n');
        new.range_seconds = SECONDS_MAX + 1;
        new.every_seconds = SECONDS_MAX + 1;
        new.trigger_from_runs = TRIGGER_RUNS_MAX + 1;
        new.condition = at_least(critical(5.0), MIN_COUNT_MAX + 1);
        assert_eq!(
            fields(&field_errors(&new)),
            [
                "/name",
                "/range_seconds",
                "/every_seconds",
                "/trigger_from_runs",
                "/condition/min_count"
            ]
        );
    }

    #[test]
    fn a_triggers_runs_fall_within_the_week_of_runs_kept() {
        let mut new = monitor("test.errors", &[]);
        new.every_seconds = 86_400;
        new.trigger_from_runs = 8;
        assert_eq!(fields(&field_errors(&new)), [] as [&str; 0]);
        new.trigger_from_runs = 9;
        assert_eq!(fields(&field_errors(&new)), ["/trigger_from_runs"]);
    }

    #[test]
    fn a_setup_monitor_and_only_a_setup_monitor_names_a_setting() {
        let mut new = monitor("test.errors", &[]);
        new.category = MonitorCategory::Setup;
        assert_eq!(fields(&field_errors(&new)), ["/setting_key"]);
        new.setting_key = Some("OTEL_LOG_TOOL_DETAILS".to_owned());
        assert_eq!(fields(&field_errors(&new)), [] as [&str; 0]);
        new.category = MonitorCategory::Behaviour;
        assert_eq!(fields(&field_errors(&new)), ["/setting_key"]);
    }

    #[test]
    fn an_unknown_metric_is_refused_unless_the_monitor_keeps_its_reference() {
        let new = monitor("tools.failure_rate", &["tool"]);
        assert_eq!(
            fields(&metric_errors_of(&new, &registry())),
            ["/query/metric_id"]
        );

        let stored = Monitor::created(Uuid::nil(), new.clone());
        let edited = |new: NewMonitor| Monitor::created(stored.id, new);
        assert!(has_same_metric_reference(&edited(new.clone()), &stored));
        // Kept, it waits, though its range would compile only once the metric is registered.
        let mut longer = new.clone();
        longer.range_seconds = SECONDS_MAX;
        assert_eq!(
            fields(&edit_errors_of(&stored, &edited(longer))),
            [] as [&str; 0]
        );
        let mut regrouped = new.clone();
        regrouped.group_by = vec!["harness".to_owned()];
        let regrouped = edited(regrouped);
        assert!(!has_same_metric_reference(&regrouped, &stored));
        assert_eq!(
            fields(&edit_errors_of(&stored, &regrouped)),
            ["/query/metric_id"]
        );
        let refiltered = filtered(new.clone(), "harness", "codex");
        assert!(!has_same_metric_reference(&edited(refiltered), &stored));
        let mut sql = new;
        sql.query = MonitorQuery::Sql {
            sql: "SELECT 1".to_owned(),
            parameters: Vec::new(),
        };
        assert!(!has_same_metric_reference(&edited(sql), &stored));
    }

    #[test]
    fn an_edit_of_a_registered_monitors_range_or_delay_is_compiled_though_it_keeps_its_reference() {
        let stored = Monitor::created(Uuid::nil(), monitor("test.errors", &["harness"]));
        let edited = |edit: fn(&mut Monitor)| {
            let mut after = stored.clone();
            edit(&mut after);
            edit_errors_of(&stored, &after)
        };
        assert_eq!(
            fields(&edited(|after| after.is_enabled = false)),
            [] as [&str; 0]
        );
        assert_eq!(
            fields(&edited(|after| after.range_seconds = 1200)),
            [] as [&str; 0]
        );
        assert_eq!(
            fields(&edited(|after| after.range_seconds = SECONDS_MAX)),
            ["/range_seconds"]
        );
        assert_eq!(
            fields(&edited(|after| after.delay_seconds = SECONDS_MAX)),
            ["/delay_seconds"]
        );

        // A built-in monitor's range and delay are overrides, compiled the same way.
        let shipped = Monitor {
            origin: builtin(false),
            ..stored.clone()
        };
        let mut new = monitor("test.errors", &["harness"]);
        new.range_seconds = SECONDS_MAX;
        let BuiltinEdit {
            overrides,
            departures,
        } = BuiltinEdit::of(new, &shipped);
        assert_eq!(fields(&departures), [] as [&str; 0]);
        let mut applied = shipped.clone();
        overrides.apply(&mut applied);
        assert_eq!(
            fields(&edit_errors_of(&shipped, &applied)),
            ["/range_seconds"]
        );
    }

    fn at(minute: u32) -> DateTime<Utc> {
        DateTime::from_timestamp(i64::from(minute) * 60, 0).expect("a valid instant")
    }

    #[test]
    fn a_monitors_activity_draws_each_run_by_what_it_found_and_counts_firings_per_day() {
        let (alpha, beta) = (stored("a", "test.m", true), stored("b", "test.m", true));
        let run = |minute: u32, status: RunStatusKind, groups_returned: u32, crossing: &str| {
            StoredRecentRun {
                monitor_id: alpha.monitor.id,
                scheduled_at: at(minute),
                status,
                groups_returned,
                crossing: crossing.to_owned(),
            }
        };
        let warning_and_critical = r#"[
            {"group":[{"dimension":"harness","value":"codex"}],"severity":"warning","value":2.0},
            {"group":[{"dimension":"harness","value":"claude-code"}],"severity":"critical","value":9.0}
        ]"#;
        let runs = vec![
            run(5, RunStatusKind::Ok, 2, warning_and_critical),
            run(4, RunStatusKind::Ok, 2, "[]"),
            run(3, RunStatusKind::Ok, 0, "[]"),
            run(2, RunStatusKind::RowsUnfit, 3, "[]"),
            run(1, RunStatusKind::QueryFailed, 0, "[]"),
        ];
        let firings = vec![
            StoredDailyFiringCount {
                monitor_id: alpha.monitor.id,
                days_ago: 0,
                firing_count: 3,
            },
            StoredDailyFiringCount {
                monitor_id: alpha.monitor.id,
                days_ago: 6,
                firing_count: 1,
            },
        ];

        let activity = activity(&[beta.clone(), alpha.clone()], runs, firings).expect("parses");
        let outcomes: Vec<RunOutcome> = activity[0]
            .recent_runs
            .iter()
            .map(|run| run.outcome)
            .collect();
        assert_eq!(activity[0].monitor_id, alpha.monitor.id);
        assert_eq!(
            outcomes,
            [
                RunOutcome::Crossing {
                    severity: Severity::Critical
                },
                RunOutcome::Ok,
                RunOutcome::NoData,
                RunOutcome::Failed,
                RunOutcome::Failed,
            ]
        );
        // Oldest day first; the 24 hours that end now are last.
        assert_eq!(activity[0].daily_firing_counts, [1, 0, 0, 0, 0, 0, 3]);
        // A monitor that never ran or fired has an empty strip and seven zero days.
        assert_eq!(activity[1].monitor_id, beta.monitor.id);
        assert_eq!(activity[1].recent_runs, []);
        assert_eq!(activity[1].daily_firing_counts, [0; 7]);
    }

    #[test]
    fn the_activity_schemas_list_lengths_are_the_reads_lengths() {
        let schema = serde_json::to_value(<MonitorActivity as utoipa::PartialSchema>::schema())
            .expect("serializes");
        let bound = |field: &str, bound: &str| schema["properties"][field][bound].as_u64();
        assert_eq!(
            bound("recent_runs", "maxItems"),
            Some(RECENT_RUNS_MAX.into())
        );
        let firing_days = u64::try_from(FIRING_DAYS).expect("a week of days fits in u64");
        assert_eq!(bound("daily_firing_counts", "minItems"), Some(firing_days));
        assert_eq!(bound("daily_firing_counts", "maxItems"), Some(firing_days));
    }

    fn stored(name: &str, metric_id: &str, is_enabled: bool) -> StoredMonitor {
        let mut new = monitor(metric_id, &["harness"]);
        new.name = name.to_owned();
        new.is_enabled = is_enabled;
        // A snooze that ended doesn't hold.
        new.disabled_until = Some(at(1));
        let id = Uuid::from_u128(u128::from(name.as_bytes()[0]));
        StoredMonitor {
            monitor: Monitor::created(id, new),
            overrides: None,
            updated_at: at(1),
        }
    }

    pub(crate) fn harness(value: &str) -> Group {
        vec![DimensionValue {
            dimension: "harness".to_owned(),
            value: value.to_owned(),
        }]
    }

    fn alert(
        monitor: &StoredMonitor,
        group: &str,
        fired_at: u32,
        resolved_at: Option<u32>,
        value: f64,
    ) -> StoredAlert {
        StoredAlert {
            alert_id: Uuid::from_u128(u128::from(fired_at)),
            monitor_id: monitor.monitor.id,
            target: AlertTarget::Group {
                group: harness(group),
            },
            severity: Severity::Critical,
            pending_since: at(fired_at),
            fired_at: Some(at(fired_at)),
            resolved_at: resolved_at.map(at),
            value: Some(value),
        }
    }

    #[test]
    fn alerts_list_open_alerts_first_then_each_monitors_own_state() {
        let monitors = [
            stored("a quiet", "test.errors", true),
            stored("b resolved", "test.errors", true),
            stored("c firing", "test.errors", true),
            stored("d waiting", "tools.failure_rate", true),
            stored("e off", "test.errors", false),
            StoredMonitor {
                monitor: Monitor {
                    disabled_until: Some(at(10)),
                    ..stored("f snoozed", "test.errors", true).monitor
                },
                overrides: None,
                updated_at: at(1),
            },
        ];
        let stored_alerts = vec![
            alert(&monitors[1], "codex", 2, Some(3), 4.0),
            // A monitor that fires again shows its open alert alone.
            alert(&monitors[2], "codex", 1, Some(2), 9.0),
            alert(&monitors[2], "codex", 4, None, 7.0),
            alert(&monitors[2], "claude-code", 5, None, 6.0),
            // The runner resolves a disabled or snoozed monitor's alert on its next pass.
            alert(&monitors[4], "codex", 4, None, 9.0),
            alert(&monitors[5], "codex", 4, None, 9.0),
        ];
        let got: Vec<_> = alerts(&monitors, stored_alerts, &registry(), at(6))
            .into_iter()
            .map(|alert| (alert.name, alert.state))
            .collect();
        let name = |n: &str| n.to_owned();
        let open = |group, fired_at, value| AlertState::Firing {
            alert: OpenedAlert {
                alert_id: Uuid::from_u128(u128::from(fired_at)),
                target: AlertTarget::Group {
                    group: harness(group),
                },
                severity: Severity::Critical,
                unit: Some(MetricUnit::Count),
            },
            fired_at: at(fired_at),
            value: Some(value),
        };
        assert_eq!(
            got,
            [
                (name("c firing"), open("claude-code", 5, 6.0)),
                (name("c firing"), open("codex", 4, 7.0)),
                (
                    name("b resolved"),
                    AlertState::Resolved {
                        alert: OpenedAlert {
                            alert_id: Uuid::from_u128(2),
                            target: AlertTarget::Group {
                                group: harness("codex"),
                            },
                            severity: Severity::Critical,
                            unit: Some(MetricUnit::Count),
                        },
                        fired_at: at(2),
                        resolved_at: at(3),
                        value: Some(4.0),
                    }
                ),
                (name("a quiet"), AlertState::Ok { since: at(1) }),
                (name("d waiting"), AlertState::Waiting { since: at(1) }),
                (
                    name("f snoozed"),
                    AlertState::Snoozed {
                        since: at(1),
                        until: at(10),
                    }
                ),
                (name("e off"), AlertState::Disabled { since: at(1) }),
            ]
        );
    }

    #[test]
    fn a_sql_monitor_never_waits_and_its_alerts_have_no_unit() {
        let mut new = monitor("test.errors", &["harness"]);
        new.query = MonitorQuery::Sql {
            sql: "SELECT 1".to_owned(),
            parameters: Vec::new(),
        };
        let monitors = [StoredMonitor {
            monitor: Monitor::created(Uuid::from_u128(1), new),
            overrides: None,
            updated_at: at(1),
        }];
        let firing = alert(&monitors[0], "codex", 2, None, 4.0);
        let got = alerts(&monitors, vec![firing], &Registry::default(), at(3));
        assert!(matches!(
            got[0].state,
            AlertState::Firing {
                alert: OpenedAlert { unit: None, .. },
                ..
            }
        ));
    }

    #[test]
    fn an_alert_is_about_its_monitor_and_fingerprinted_by_its_group_or_no_data() {
        let monitor = stored("a", "test.errors", true).monitor;
        let firing = |target| AlertState::Firing {
            alert: OpenedAlert {
                alert_id: Uuid::nil(),
                target,
                severity: Severity::Warning,
                unit: None,
            },
            fired_at: at(1),
            value: None,
        };
        let alert = Alert::of(
            &monitor,
            firing(AlertTarget::Group {
                group: harness("codex"),
            }),
        );
        let id = monitor.id;
        assert_eq!(alert.subject.to_string(), format!("monitor:{id}"));
        assert_eq!(
            alert.fingerprint.map(|fingerprint| fingerprint.to_string()),
            Some(format!(
                r#"monitors:{id}:[{{"dimension":"harness","value":"codex"}}]"#
            ))
        );
        let no_data = Alert::of(&monitor, firing(AlertTarget::NoData));
        assert_eq!(
            no_data
                .fingerprint
                .map(|fingerprint| fingerprint.to_string()),
            Some(format!("monitors:{id}:no_data"))
        );
        let ok = Alert::of(&monitor, AlertState::Ok { since: at(1) });
        assert_eq!(ok.fingerprint, None);
    }

    // `scry status` reads the list with these types, so every state reads back as it was written.
    #[test]
    fn an_alert_list_reads_back_as_written_in_every_state() {
        let monitor = stored("a", "test.errors", true).monitor;
        let alert = OpenedAlert {
            alert_id: Uuid::from_u128(7),
            target: AlertTarget::Group {
                group: harness("codex"),
            },
            severity: Severity::Critical,
            unit: Some(MetricUnit::Count),
        };
        let no_data = OpenedAlert {
            target: AlertTarget::NoData,
            severity: Severity::Warning,
            unit: None,
            ..alert
        };
        let states = [
            AlertState::Pending {
                alert: alert.clone(),
                pending_since: at(1),
                value: Some(4.0),
            },
            AlertState::Firing {
                alert: alert.clone(),
                fired_at: at(2),
                value: Some(5.0),
            },
            AlertState::Firing {
                alert: no_data,
                fired_at: at(2),
                value: None,
            },
            AlertState::Resolved {
                alert,
                fired_at: at(2),
                resolved_at: at(3),
                value: Some(1.0),
            },
            AlertState::Ok { since: at(1) },
            AlertState::Waiting { since: at(1) },
            AlertState::Snoozed {
                since: at(1),
                until: at(4),
            },
            AlertState::Disabled { since: at(1) },
        ];
        let list = AlertList {
            waits: vec![],
            wait_coverage: None,
            alerts: states
                .into_iter()
                .map(|state| Alert::of(&monitor, state))
                .collect(),
        };
        let text = serde_json::to_string(&list).expect("serializes");
        assert_eq!(
            serde_json::from_str::<AlertList>(&text).expect("parses"),
            list
        );
    }

    #[test]
    fn a_threshold_monitor_sets_a_level_and_its_warning_sits_on_the_quiet_side() {
        let level = |value, resolve_at| Some(Level { value, resolve_at });
        let errors = |critical, warning, comparison| {
            let thresholds =
                Thresholds::try_from(ThresholdLevels { critical, warning }).expect("a level");
            let found = threshold_errors(thresholds, comparison);
            found
                .into_iter()
                .map(|(field, _)| field)
                .collect::<Vec<_>>()
        };
        let at_least = Comparison::AtLeast;
        assert_eq!(
            errors(level(5.0, Some(4.0)), level(3.0, None), at_least),
            [] as [&str; 0]
        );
        // Either level alone will do; neither won't.
        assert_eq!(errors(None, level(3.0, None), at_least), [] as [&str; 0]);
        assert_eq!(
            Thresholds::try_from(ThresholdLevels {
                critical: None,
                warning: None
            }),
            Err(NoLevelError)
        );
        // A warning on the critical level's loud side, or a level resolving on its own.
        assert_eq!(
            errors(level(5.0, Some(6.0)), level(5.0, Some(4.0)), at_least),
            [
                "/condition/thresholds/critical/resolve_at",
                "/condition/thresholds/warning/value"
            ]
        );
        assert_eq!(
            errors(level(5.0, None), level(7.0, None), at_least),
            ["/condition/thresholds/warning/value"]
        );
        // At most, the quiet side is above.
        assert_eq!(
            errors(
                level(1.0, Some(2.0)),
                level(3.0, Some(2.0)),
                Comparison::AtMost
            ),
            ["/condition/thresholds/warning/resolve_at"]
        );
        assert_eq!(
            errors(level(3.0, None), level(1.0, None), Comparison::AtMost),
            ["/condition/thresholds/warning/value"]
        );
    }

    #[test]
    fn a_built_in_monitor_keeps_scrys_definition_and_takes_a_persons_overrides() {
        let mut shipped = Monitor::created(Uuid::nil(), monitor("test.errors", &["harness"]));
        shipped.origin = builtin(false);
        let departures = |edit: NewMonitor| {
            let BuiltinEdit { departures, .. } = BuiltinEdit::of(edit, &shipped);
            fields(&departures)
                .into_iter()
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        let mut edit = monitor("test.errors", &["harness"]);
        edit.every_seconds = 300;
        edit.is_enabled = false;
        assert_eq!(departures(edit.clone()), [] as [&str; 0]);
        // Its thresholds are a person's to change, the rest of its condition scry's.
        edit.condition = MonitorCondition::Threshold {
            comparison: Comparison::AtMost,
            thresholds: critical(9.0),
            min_count: 1,
        };
        assert_eq!(
            departures(edit.clone()),
            ["/condition/comparison", "/condition/min_count"]
        );
        edit.condition = MonitorCondition::Match {
            severity: Severity::Critical,
        };
        assert_eq!(departures(edit.clone()), ["/condition/kind"]);
        edit.condition = at_least(critical(9.0), 0);
        edit.group_by = vec!["class".to_owned()];
        edit.name = "Mine".to_owned();
        assert_eq!(departures(edit), ["/name", "/group_by"]);
    }

    #[test]
    #[expect(
        clippy::literal_string_with_formatting_args,
        reason = "ClickHouse placeholders, not format arguments"
    )]
    fn a_built_in_monitors_overrides_set_each_field_a_person_may_change() {
        let parameter = |name: &str, value: &str| SqlParameter {
            name: name.to_owned(),
            r#type: "UInt32".to_owned(),
            value: value.to_owned(),
            default: "1".to_owned(),
        };
        let sql = |parameters| MonitorQuery::Sql {
            sql: "SELECT {least:UInt32}".to_owned(),
            parameters,
        };
        let mut new = monitor("test.errors", &["harness"]);
        new.query = sql(vec![parameter("least", "1")]);
        let mut shipped = Monitor::created(Uuid::nil(), new.clone());
        shipped.origin = builtin(false);

        // An edit of every field the overrides hold.
        let until = at(30);
        new.query = sql(vec![parameter("least", "7")]);
        new.condition = at_least(
            Thresholds::Warning(Level {
                value: 2.0,
                resolve_at: Some(1.0),
            }),
            0,
        );
        new.range_seconds = 1200;
        new.every_seconds = 300;
        new.delay_seconds = 30;
        new.trigger_after_runs = 2;
        new.trigger_from_runs = 3;
        new.on_no_data = OnNoData::Alert;
        new.is_enabled = false;
        new.disabled_until = Some(until);
        let BuiltinEdit {
            overrides,
            departures,
        } = BuiltinEdit::of(new.clone(), &shipped);
        assert_eq!(fields(&departures), [] as [&str; 0]);
        let mut applied = shipped.clone();
        overrides.clone().apply(&mut applied);
        let edited = Monitor {
            origin: builtin(true),
            ..Monitor::created(Uuid::nil(), new)
        };
        assert_eq!(applied, edited);

        // A release that adds a parameter keeps the person's value and the new one's default.
        let mut released = shipped;
        released.query = sql(vec![parameter("least", "1"), parameter("most", "9")]);
        overrides.clone().apply(&mut released);
        assert_eq!(
            released.query,
            sql(vec![parameter("least", "7"), parameter("most", "9")])
        );

        // A release that makes it a match monitor drops the person's thresholds.
        let matching = MonitorCondition::Match {
            severity: Severity::Warning,
        };
        released.condition = matching;
        overrides.apply(&mut released);
        assert_eq!(released.condition, matching);
    }

    #[test]
    fn a_monitors_changes_name_each_field_and_turn_snooze_and_wake_by_their_own_kinds() {
        let before = Monitor::created(Uuid::nil(), monitor("test.errors", &["harness"]));
        let mut after = before.clone();
        after.every_seconds = 300;
        after.is_enabled = false;
        after.disabled_until = Some(at(10));
        assert_eq!(
            changes(&before, &after, at(5)),
            [
                ChangeAction::Snoozed { until: at(10) },
                ChangeAction::Edited {
                    field: "every_seconds".to_owned(),
                    before: serde_json::json!(60),
                    after: serde_json::json!(300),
                },
                ChangeAction::TurnedOff,
            ]
        );
        let mut woken = after.clone();
        woken.disabled_until = None;
        assert_eq!(changes(&after, &woken, at(5)), [ChangeAction::Woken]);
    }

    #[test]
    fn a_change_carries_its_kinds_fields_alone() {
        let actions = [
            (
                ChangeAction::Created,
                serde_json::json!({ "kind": "created" }),
            ),
            (
                ChangeAction::Edited {
                    field: "setting_key".to_owned(),
                    before: serde_json::Value::Null,
                    after: serde_json::json!("OTEL_LOG_TOOL_DETAILS"),
                },
                serde_json::json!({
                    "kind": "edited",
                    "field": "setting_key",
                    "before": null,
                    "after": "OTEL_LOG_TOOL_DETAILS",
                }),
            ),
            (
                ChangeAction::TurnedOn,
                serde_json::json!({ "kind": "turned_on" }),
            ),
            (
                ChangeAction::TurnedOff,
                serde_json::json!({ "kind": "turned_off" }),
            ),
            (
                ChangeAction::Snoozed { until: at(10) },
                serde_json::json!({ "kind": "snoozed", "until": "1970-01-01T00:10:00Z" }),
            ),
            (ChangeAction::Woken, serde_json::json!({ "kind": "woken" })),
            (ChangeAction::Reset, serde_json::json!({ "kind": "reset" })),
        ];
        for (action, json) in actions {
            assert_eq!(serde_json::to_value(&action).expect("serializes"), json);
            assert_eq!(
                serde_json::from_value::<ChangeAction>(json).expect("parses"),
                action
            );
        }
        // Another kind's field doesn't parse.
        let snoozed_field = serde_json::json!({
            "kind": "snoozed",
            "until": "1970-01-01T00:10:00Z",
            "field": "every_seconds",
        });
        assert!(serde_json::from_value::<ChangeAction>(snoozed_field).is_err());
        let change = MonitorChange {
            change_id: Uuid::nil(),
            changed_at: at(5),
            actor: "local".to_owned(),
            action: ChangeAction::Reset,
        };
        assert_eq!(
            serde_json::to_value(change).expect("serializes"),
            serde_json::json!({
                "change_id": "00000000-0000-0000-0000-000000000000",
                "changed_at": "1970-01-01T00:05:00Z",
                "actor": "local",
                "action": { "kind": "reset" },
            })
        );
    }

    #[test]
    fn a_monitor_waits_while_its_metric_lacks_a_dimension_it_names() {
        let registry = registry();
        let query = |new: &NewMonitor| source(&new.query, &new.group_by, &registry).is_ok();
        assert!(query(&monitor("test.errors", &["harness"])));
        assert!(!query(&monitor("test.errors", &["model"])));
        // A metric id that doesn't parse is refused with the body.
        let malformed = serde_json::json!({
            "source": "metric",
            "metric_id": "not an id",
            "value_name": null,
            "filters": [],
        });
        assert!(serde_json::from_value::<MonitorQuery>(malformed).is_err());
        // A monitor reads the value it names, and waits on one its metric lacks.
        let named = |value: &str| {
            let mut named = monitor("test.errors", &[]);
            if let MonitorQuery::Metric { value_name, .. } = &mut named.query {
                *value_name = Some(value.to_owned());
            }
            named
        };
        assert!(query(&named("count")));
        assert!(!query(&named("p95")));
        assert_eq!(
            fields(&metric_errors_of(&named("p95"), &registry)),
            ["/query/value_name"]
        );
    }

    #[test]
    fn a_monitor_that_names_no_value_of_a_metric_with_several_is_refused() {
        let mut latency = metric("test.latency", &["model"]);
        let p95 = MetricValue {
            name: "p95".parse().expect("an identifier"),
            ..latency.values[0].clone()
        };
        latency.values = [latency.values[0].clone(), p95].into();
        let registry = Registry::new([latency]).expect("unique ids");
        let new = monitor("test.latency", &["model"]);
        assert!(source(&new.query, &new.group_by, &registry).is_err());
        assert_eq!(
            fields(&metric_errors_of(&new, &registry)),
            ["/query/value_name"]
        );
    }

    #[test]
    fn a_monitor_that_drops_a_required_dimension_is_refused_at_its_group_by() {
        let mut spend = metric("test.spend", &["billing_kind", "model"]);
        for dimension in &mut spend.dimensions {
            dimension.is_required = dimension.name.as_str() == "billing_kind";
        }
        let registry = Registry::new([spend]).expect("unique ids");
        let errors = metric_errors_of(&monitor("test.spend", &["model"]), &registry);
        assert_eq!(fields(&errors), ["/group_by"]);
        assert_eq!(
            errors[0].message,
            "metric test.spend must keep its dimension `billing_kind`"
        );
        let kept = monitor("test.spend", &["model", "billing_kind"]);
        assert_eq!(fields(&metric_errors_of(&kept, &registry)), [] as [&str; 0]);
    }

    #[test]
    fn a_monitor_whose_range_reaches_before_1970_is_refused_at_its_range() {
        let mut new = monitor("test.errors", &["harness"]);
        new.range_seconds = SECONDS_MAX;
        assert_eq!(
            fields(&metric_errors_of(&new, &registry())),
            ["/range_seconds"]
        );
        // A range that fits until its delay moves it before 1970 is refused at its delay.
        new.range_seconds = 1;
        new.delay_seconds = SECONDS_MAX;
        assert_eq!(
            fields(&metric_errors_of(&new, &registry())),
            ["/delay_seconds"]
        );
    }

    #[test]
    fn an_alert_row_is_pending_until_it_fires_and_resolved_once_it_ends() {
        let monitors = [stored("a", "test.errors", true)];
        let row = |fired_at: Option<u32>, resolved_at: Option<u32>| StoredAlert {
            fired_at: fired_at.map(at),
            resolved_at: resolved_at.map(at),
            ..alert(&monitors[0], "codex", 2, None, 4.0)
        };
        let state = |row: StoredAlert| row.state(Some(MetricUnit::Count));
        assert!(matches!(state(row(None, None)), AlertState::Pending { .. }));
        assert!(matches!(
            state(row(Some(3), None)),
            AlertState::Firing { .. }
        ));
        assert!(matches!(
            state(row(Some(3), Some(4))),
            AlertState::Resolved { .. }
        ));
    }

    #[test]
    fn a_patch_reads_each_field_as_absent_or_present_and_refuses_a_null_switch() {
        let patch = |body: &str| serde_json::from_str::<MonitorPatch>(body);
        assert_eq!(
            patch("{}").expect("an empty patch"),
            MonitorPatch {
                is_enabled: None,
                disabled_until: None,
            }
        );
        assert_eq!(
            patch(r#"{"is_enabled": false, "disabled_until": null}"#).expect("a patch"),
            MonitorPatch {
                is_enabled: Some(false),
                disabled_until: Some(None),
            }
        );
        // A switch has no cleared state, so null is no `is_enabled`.
        assert!(patch(r#"{"is_enabled": null}"#).is_err());
    }
}

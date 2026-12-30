//! The changes feature: the harness versions and models hosts started using, read from the calls
//! already stored, so the time charts can mark when one changed. Settings, skills and dotfiles
//! changes need capture scry doesn't do yet.

use chrono::{DateTime, Utc};
use scry_query::{
    CompiledQuery, HARNESS_SQL, Param, ParamValue, RANGE_END_SQL, RANGE_START_SQL, TENANT_SQL,
    TenantCondition, TimeRange, host_names_sql,
};
use scry_schema::{HarnessKind, HostId, HostName};
use serde::Deserialize;

/// The most change markers one read lists; a range with more keeps its latest and says so.
pub const CHANGES_MAX: usize = 500;

/// What changed: the harness's version, or a model it called.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    /// The version the harness stamps on its records, such as `0.172.0`.
    HarnessVersion,
    /// The model that served a call, else the one asked for, as the model dimension reads it.
    Model,
}

/// One harness version or model that hosts switched to, at the first host's switch.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChangeMarkerRow {
    /// What changed.
    pub kind: ChangeKind,
    /// The harness whose version or model changed.
    pub harness: HarnessKind,
    /// The version or model switched to.
    pub value: String,
    /// The value the first host started using last before `value`: the one it ran before,
    /// unless it rolled back in between.
    // shortcut: the value a host ran just before a switch would need every call's order, not
    // each value's first use; read it from the calls if a rollback's marker misleads in practice.
    pub previous: String,
    /// The first host's first call with `value`.
    pub at: DateTime<Utc>,
    /// Every host that switched to `value` before the range's end, the earliest first.
    pub hosts: Vec<HostSwitch>,
}

/// One host's first call with a value, after a session of the harness without it.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostSwitch {
    /// The host's id, as its agent generated it.
    pub host: HostId,
    /// The name its agent last reported for it; null when it reported none.
    pub name: Option<HostName>,
    /// Its first call with the value.
    pub at: DateTime<Utc>,
}

/// A range's change markers, the earliest first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangeMarkerList {
    /// At most [`CHANGES_MAX`], the latest when the range holds more.
    pub markers: Vec<ChangeMarkerRow>,
    /// Whether the range holds more markers than the list.
    pub is_truncated: bool,
}

impl ChangeMarkerList {
    /// The list from the rows [`changes`] read, latest first and one past the cap.
    pub fn from_read(mut rows: Vec<ChangeMarkerRow>) -> Self {
        let is_truncated = rows.len() > CHANGES_MAX;
        rows.truncate(CHANGES_MAX);
        rows.reverse();
        Self {
            markers: rows,
            is_truncated,
        }
    }
}

/// The harness versions and models hosts switched to in `range`, of `harness` alone when given,
/// latest first, at most [`CHANGES_MAX`] and one more, for [`ChangeMarkerList::from_read`].
///
/// The values a host used in its first session (its first call's root session, subagents and
/// side requests included, as the settled session facts root them) are where it starts, so a
/// host's first calls, after an install, a backfill or on a new host, mark nothing. A value counts
/// on a host at its first use in a later session, and a value the host used before (a rollback, a
/// return to a model) never counts again. One row stands for each harness, kind and value, at the
/// earliest host's switch. Calls whose host isn't an agent's id have no host history and are left
/// out.
pub fn changes(range: TimeRange, harness: Option<&HarnessKind>) -> CompiledQuery<ChangeMarkerRow> {
    // Every call before the range's end from both call tables, since "first" needs the history:
    // a Codex session that exports only OTel has only facets. A Claude Code facet of a stored
    // call is left out, as `scry_query::calls_sql` leaves it out, since a reroute gives it
    // another model than its call's.
    let harness_condition =
        format!("({{harness:String}} = '' OR {HARNESS_SQL} = {{harness:String}})");
    let table_calls = |table: &str, root: &str, model: &str, condition: &str| {
        format!(
            "SELECT host, toString({HARNESS_SQL}) AS harness, ts, session_id, {root} AS root, \
                toString(harness_version) AS version, toString(ifNull({model}, '')) AS model \
             FROM {table} WHERE {TENANT_SQL} AND ts < {RANGE_END_SQL} \
                AND isNotNull(toUUIDOrNull(host)) AND {harness_condition}{condition}"
        )
    };
    let stored_facets = format!(
        "SELECT event_id FROM core_llm_call WHERE {TENANT_SQL} \
            AND startsWith(stream, 'claude-code.') \
            AND event_id IN (SELECT event_id FROM core_llm_call_otel WHERE {TENANT_SQL})"
    );
    let calls = format!(
        "{} UNION ALL {}",
        table_calls(
            "core_llm_call",
            "coalesce(root_session_id, session_id)",
            "coalesce(served_model, requested_model)",
            "",
        ),
        table_calls(
            "core_llm_call_otel",
            "session_id",
            "requested_model",
            &format!(
                " AND NOT (startsWith(stream, 'claude-code.') AND event_id IN ({stored_facets}))"
            ),
        ),
    );

    // Each call's root session as the settled facts name it, which a Codex subagent thread's call
    // row and a facet don't carry; a session not settled yet keeps its row's own. A missed join
    // reads the fact's session id as zero bytes, which no session id is.
    // shortcut: a Codex conversation that exports only OTel has no rollout to link its subagent
    // threads to their root, so each thread is a session of its own; link them if one marks a
    // model its host's first session used.
    let rooted = format!(
        "SELECT call.host AS host, call.harness AS harness, call.ts AS ts, \
            call.version AS version, call.model AS model, \
            if(fact.session_id = call.session_id, fact.root_session_id, call.root) AS root \
         FROM ({calls}) AS call \
         LEFT JOIN (SELECT session_id, root_session_id FROM core_session_fact FINAL \
            WHERE {TENANT_SQL} AND NOT is_deleted) AS fact ON fact.session_id = call.session_id"
    );

    // Each host's first call with each value, and its session, one scan for both kinds; an
    // unstamped version or an unnamed model is no value.
    let firsts = format!(
        "SELECT kind, host, harness, value, min(ts) AS first_at, argMin(root, ts) AS first_root \
         FROM ({rooted}) \
         ARRAY JOIN ['harness_version', 'model'] AS kind, [version, model] AS value \
         WHERE value != '' GROUP BY kind, host, harness, value"
    );
    let host_order = "PARTITION BY kind, host, harness ORDER BY first_at, value \
        ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW";
    let switches = format!(
        "SELECT *, lagInFrame(value) OVER ({host_order}) AS previous, \
            first_root != first_value(first_root) OVER ({host_order}) AS is_switch \
         FROM ({firsts})"
    );
    let host_names = host_names_sql(TenantCondition::Setting);
    CompiledQuery::over(
        range,
        format!(
            "WITH {host_names} AS host_names \
             SELECT kind, harness, value, argMin(previous, (first_at, host)) AS previous, \
                min(first_at) AS at, \
                CAST(arraySort(switch -> (switch.3, switch.1), \
                        groupArray((host, nullIf(host_names[host], ''), first_at))) \
                    AS Array(Tuple(host String, name Nullable(String), \
                        at DateTime64(9, 'UTC')))) AS hosts \
             FROM ({switches}) WHERE is_switch \
             GROUP BY kind, harness, value \
             HAVING at >= {RANGE_START_SQL} \
             ORDER BY at DESC, kind, harness, value \
             LIMIT {}",
            CHANGES_MAX + 1
        ),
        vec![Param::new(
            "harness",
            ParamValue::Text(harness.map_or_else(String::new, |kind| kind.as_str().to_owned())),
        )],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_read_past_the_cap_keeps_the_latest_markers_earliest_first() {
        let row = |minute: i64| ChangeMarkerRow {
            kind: ChangeKind::HarnessVersion,
            harness: HarnessKind::Codex,
            value: minute.to_string(),
            previous: String::new(),
            at: DateTime::from_timestamp(minute * 60, 0).expect("a time"),
            hosts: Vec::new(),
        };
        let cap = i64::try_from(CHANGES_MAX).expect("a small cap");
        let past_cap: Vec<ChangeMarkerRow> = (0..=cap).rev().map(row).collect();
        let list = ChangeMarkerList::from_read(past_cap);
        assert!(list.is_truncated);
        assert_eq!(list.markers.len(), CHANGES_MAX);
        assert_eq!(list.markers.first(), Some(&row(1)));
        assert_eq!(list.markers.last(), Some(&row(cap)));

        let at_cap = ChangeMarkerList::from_read((1..=cap).rev().map(row).collect());
        assert!(!at_cap.is_truncated);
        assert_eq!(at_cap.markers.len(), CHANGES_MAX);

        let whole = ChangeMarkerList::from_read(vec![row(2), row(1)]);
        assert!(!whole.is_truncated);
        assert_eq!(whole.markers, [row(1), row(2)]);
    }
}

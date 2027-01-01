//! Error groups: the failures of a range grouped by the fingerprint normalize gives each one,
//! its tool and the program a shell call ran, with each harness refusal rule as one group and the
//! documented probe exits left out and counted.

use std::cmp::Reverse;
use std::fmt::Write as _;

use chrono::{DateTime, Utc};
use scry_query::{
    CompiledQuery, HARNESS_SQL, Param, ParamValue, TENANT_SQL, TimeRange, tenant_and_range_sql,
};
use scry_schema::{EventId, HarnessKind, SessionId, ToolCategory, ToolKind};
use serde::Deserialize;

/// The most groups the API lists, the most recently seen.
pub const ERROR_GROUPS_MAX: usize = 200;

/// Programs that only move, show or reshape another program's work, which the stage pick skips.
///
/// In `cd x && cargo test 2>&1 | tail` the failure is about `cargo test`. A line of nothing else
/// takes its last known stage instead.
const PLUMBING_PROGRAMS: &[&str] = &[
    ".", ":", "cat", "cd", "cut", "date", "echo", "export", "head", "jq", "popd", "printf",
    "pushd", "set", "sed", "sleep", "sort", "source", "tail", "tee", "tr", "true", "uniq", "wc",
];

/// The 1-based index of a shell call's lead stage in `stages`, an array of (program, subcommand)
/// tuples: its first stage whose program is known and isn't plumbing (`PLUMBING_PROGRAMS`),
/// else its last known stage; 0, which reads as nulls, when no stage names a program.
pub(crate) fn lead_stage_index_sql(stages: &str) -> String {
    // A metric's records take no parameters, so the crate's own constant list is written in.
    let plumbing = PLUMBING_PROGRAMS
        .iter()
        .map(|program| format!("'{program}'"))
        .collect::<Vec<_>>()
        .join(", ");
    let is_lead =
        format!("stage -> stage.1 IS NOT NULL AND NOT has([{plumbing}], assumeNotNull(stage.1))");
    format!(
        "if(arrayExists({is_lead}, {stages}), arrayFirstIndex({is_lead}, {stages}), \
            arrayLastIndex(stage -> stage.1 IS NOT NULL, {stages}))"
    )
}

/// The probes: programs, or programs and subcommands, whose exit code 1 is an answer.
///
/// Each exits 1 for "no match", "differ", "false" or "not found" rather than for an error, with
/// no flag needed to make it so. `command` is a stage's program only when it runs no command
/// (`command -v jq`).
pub const PROBE_COMMANDS: &[&str] = &[
    "[",
    "cmp",
    "command",
    "diff",
    "egrep",
    "expr",
    "fgrep",
    "git check-ignore",
    "git grep",
    "git show-ref",
    "grep",
    "pgrep",
    "rg",
    "test",
    "type",
    "which",
];

/// The exit code a probe answers with.
const PROBE_EXIT_CODE: i32 = 1;

/// A group needs this many failures in one session, or failures in [`ACTIONABLE_SESSIONS_MIN`]
/// sessions, to be actionable as a tool call's group.
pub const ACTIONABLE_IN_SESSION_MIN: u64 = 3;

/// See [`ACTIONABLE_IN_SESSION_MIN`].
pub const ACTIONABLE_SESSIONS_MIN: u64 = 5;

/// What a group's failures are, by the row they come from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureKind {
    /// A model request or turn that failed for good (`core_error`).
    Request,
    /// A tool call that ended in error (`core_tool_call_end`, or a Codex call's item).
    ToolCall,
    /// A hook run that failed (`core_hook_run`).
    HookRun,
}

/// A harness's refusal of a tool call for a policy reason, recognized by its message template,
/// whose failures form one group whatever command they refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
pub enum RefusalRule {
    /// Claude Code refused a `sleep` the agent should wait on with Monitor instead.
    #[serde(rename = "claude_code.sleep_blocker")]
    SleepBlocker,
    /// Claude Code refused a command that could leave the session's or agent's worktree.
    #[serde(rename = "claude_code.worktree_isolation")]
    WorktreeIsolation,
    /// Claude Code's Read refused a file over its token or size limit.
    #[serde(rename = "claude_code.read_size_limit")]
    ReadSizeLimit,
}

impl RefusalRule {
    /// Every rule, in the order the read tries them.
    pub const ALL: [Self; 3] = [
        Self::SleepBlocker,
        Self::WorktreeIsolation,
        Self::ReadSizeLimit,
    ];

    /// Its stable id, as the API spells it.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SleepBlocker => "claude_code.sleep_blocker",
            Self::WorktreeIsolation => "claude_code.worktree_isolation",
            Self::ReadSizeLimit => "claude_code.read_size_limit",
        }
    }

    /// The harness that writes it.
    pub const fn harness(self) -> HarnessKind {
        match self {
            Self::SleepBlocker | Self::WorktreeIsolation | Self::ReadSizeLimit => {
                HarnessKind::ClaudeCode
            }
        }
    }

    /// The RE2 pattern a failure's message template matches, from the text Claude Code 2.1.312
    /// prints: `Blocked: sleep <n> followed by: …` or `Blocked: standalone sleep …`, the PowerShell
    /// `Start-Sleep` alike; `This session is isolated in the worktree <path>, …`, `This agent`
    /// alike; and Read's `File content (<n> tokens) exceeds maximum allowed tokens (<max>). …` and
    /// `File content (<size>) exceeds maximum allowed size (<max>). …`.
    pub const fn template_pattern(self) -> &'static str {
        match self {
            Self::SleepBlocker => r"^Blocked: (standalone )?(sleep|Start-Sleep) ",
            Self::WorktreeIsolation => r"^This (session|agent) is isolated in the worktree ",
            Self::ReadSizeLimit => r"^File content \(.*\) exceeds maximum allowed (tokens|size) \(",
        }
    }

    /// Its group's title.
    pub const fn title(self) -> &'static str {
        match self {
            Self::SleepBlocker => "Claude Code blocked sleep polling",
            Self::WorktreeIsolation => "Claude Code kept a command inside its worktree",
            Self::ReadSizeLimit => "Claude Code's Read refused a file over its limit",
        }
    }
}

/// One row of [`error_groups`]: an error group over the range, or, when `is_probe`, the probes of
/// one program left out of the groups.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ErrorGroupRow {
    /// A stable id of the group's key, unique in the read.
    pub id: String,
    /// Whether the row counts probes instead of grouping failures.
    pub is_probe: bool,
    /// The fingerprint of its latest failure: its whole key, but for a refusal's group or the
    /// tool and program that split a fingerprint. The first 53 bits of a hash over the failure's
    /// facts and message template.
    pub fingerprint: u64,
    /// What its failures are.
    pub kind: FailureKind,
    /// The harness that wrote them.
    pub harness: HarnessKind,
    /// A failed request's error class; null for other kinds.
    pub class: Option<String>,
    /// A failed request's HTTP status; null when none.
    pub http_status: Option<u16>,
    /// A failed request's API error code, finer than its class; null when none.
    pub api_error_code: Option<String>,
    /// A tool call's or hook's exit code; null when none.
    pub exit_code: Option<i32>,
    /// The failing tool, by the name tool semantics gives it: the group's, or a refusal group's
    /// latest; null for other kinds.
    pub tool: Option<String>,
    /// The program of a shell call's first stage that isn't plumbing (`PLUMBING_PROGRAMS`),
    /// else of its last known stage; null for other calls and for a refusal's group.
    pub program: Option<String>,
    /// That stage's subcommand, when it has one.
    pub subcommand: Option<String>,
    /// The harness rule that refused the calls, when the group is one.
    pub refusal_rule: Option<RefusalRule>,
    /// The representative call's kind and category, from the same stored call row.
    pub tool_kind: Option<ToolKind>,
    /// The same representative call's recorded category, when available.
    pub tool_category: Option<ToolCategory>,
    /// A failed hook's event; null for other kinds.
    pub hook_event: Option<String>,
    /// The template of the failures' message (content); null when they carry none.
    pub message_template: Option<String>,
    /// How many failures it holds in the range.
    pub failure_count: u64,
    /// How many sessions they happened in.
    pub session_count: u64,
    /// The most of them in one session.
    pub max_in_session: u64,
    /// The first failure's time in the range.
    pub first_seen_at: DateTime<Utc>,
    /// The latest failure's time in the range.
    pub last_seen_at: DateTime<Utc>,
    /// The session of the latest failure.
    pub representative_session_id: SessionId,
    /// The selected failure's event.
    pub representative_event_id: EventId,
}

impl ErrorGroupRow {
    /// A short title for the group: its refusal rule's, `rg exited 1` by its program, its request
    /// class with its status and the provider's error code, or its tool or hook with its exit
    /// code or message.
    pub fn title(&self) -> String {
        if let Some(rule) = self.refusal_rule {
            return rule.title().to_owned();
        }
        let subject = match self.kind {
            FailureKind::Request => {
                let mut title = self.class.as_deref().unwrap_or("request").to_owned();
                if let Some(status) = self.http_status {
                    write!(title, " {status}").expect("writing to a String cannot fail");
                }
                // The provider's code tells apart two failures with one status.
                if let Some(code) = &self.api_error_code {
                    write!(title, " {code}").expect("writing to a String cannot fail");
                }
                return title;
            }
            FailureKind::ToolCall => match (&self.program, &self.subcommand) {
                (Some(program), Some(subcommand)) => format!("{program} {subcommand}"),
                (Some(program), None) => program.clone(),
                _ => self.tool.clone().unwrap_or_else(|| "tool call".to_owned()),
            },
            FailureKind::HookRun => format!("{} hook", self.hook_event.as_deref().unwrap_or("A")),
        };
        match (self.exit_code, &self.message_template) {
            (Some(code), _) => format!("{subject} exited {code}"),
            (None, Some(template)) => format!("{subject}: {}", clipped(template)),
            (None, None) => format!("{subject} failed"),
        }
    }
}

/// `text` cut to a title's length at a character boundary, with an ellipsis when cut.
fn clipped(text: &str) -> String {
    const TITLE_MESSAGE_CHARS_MAX: usize = 80;
    match text.char_indices().nth(TITLE_MESSAGE_CHARS_MAX) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_owned(),
    }
}

/// How many failures of one probe the read left out of the groups.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProbeCount {
    /// The probe's program.
    pub program: String,
    /// Its subcommand, for a `git` probe.
    pub subcommand: Option<String>,
    /// The exit code that answered, `PROBE_EXIT_CODE`.
    pub exit_code: i32,
    /// How many calls answered with it in the range.
    pub failure_count: u64,
}

/// The groups the API lists of a range, whether the range holds more, and the probes left out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ErrorGroupList {
    /// The most recently seen first, at most [`ERROR_GROUPS_MAX`].
    pub groups: Vec<ErrorGroupRow>,
    /// Whether the range holds more groups than `groups`.
    pub is_truncated: bool,
    /// The probes left out, one per program and subcommand, the most frequent first.
    pub probe_counts: Vec<ProbeCount>,
}

impl ErrorGroupList {
    /// The list a read of [`error_groups`] gives.
    pub fn from_read(rows: Vec<ErrorGroupRow>) -> Self {
        let (probes, mut groups): (Vec<_>, Vec<_>) = rows.into_iter().partition(|row| row.is_probe);
        // The read fetches one group past the list, whose presence says the list was cut.
        let is_truncated = groups.len() > ERROR_GROUPS_MAX;
        groups.truncate(ERROR_GROUPS_MAX);
        let mut probe_counts: Vec<_> = probes
            .into_iter()
            .filter_map(|probe| {
                Some(ProbeCount {
                    program: probe.program?,
                    subcommand: probe.subcommand,
                    exit_code: probe.exit_code?,
                    failure_count: probe.failure_count,
                })
            })
            .collect();
        probe_counts.sort_by_key(|probe| Reverse(probe.failure_count));
        Self {
            groups,
            is_truncated,
            probe_counts,
        }
    }
}

/// The range's failures, one row each, with their call's facts, message template and shell
/// stages, the refusal rule that matched them and whether they are probes, as a subquery.
fn classified_failures_sql() -> String {
    let in_range = format!(
        "{} AND (NOT {{has_sessions:Bool}} OR session_id IN \
            (SELECT toFixedString(unhex(arrayJoin({{session_ids:Array(String)}})), 16)))",
        tenant_and_range_sql()
    );
    let no_text = "CAST(NULL AS Nullable(String))";
    // Only a failure for good carries a fingerprint (a try, or an interrupted turn's error,
    // carries none), so the fingerprint alone picks the failures.
    let failures = format!(
        "SELECT error_fingerprint AS fingerprint, 'request' AS kind, 'core_error' AS source, event_id, session_id, ts, \
            {HARNESS_SQL} AS harness, CAST(class AS Nullable(String)) AS class, http_status, \
            CAST(api_error_code AS Nullable(String)) AS api_error_code, {no_exit_code} AS exit_code, \
            {no_text} AS hook_event \
         FROM core_error WHERE {in_range} AND error_fingerprint IS NOT NULL \
         UNION ALL SELECT error_fingerprint, 'tool_call', 'core_tool_call_end', event_id, session_id, ts, {HARNESS_SQL}, \
            {no_text}, {no_http_status}, {no_text}, exit_code, {no_text} \
         FROM core_tool_call_end WHERE {in_range} AND error_fingerprint IS NOT NULL \
         UNION ALL SELECT error_fingerprint, 'tool_call', 'core_codex_tool_call_item', event_id, session_id, ts, {HARNESS_SQL}, \
            {no_text}, {no_http_status}, {no_text}, exit_code, {no_text} \
         FROM core_codex_tool_call_item WHERE {in_range} AND error_fingerprint IS NOT NULL \
         UNION ALL SELECT error_fingerprint, 'hook_run', 'core_hook_run', event_id, session_id, ts, {HARNESS_SQL}, \
            {no_text}, {no_http_status}, {no_text}, exit_code, CAST(event AS Nullable(String)) \
         FROM core_hook_run WHERE {in_range} AND error_fingerprint IS NOT NULL",
        no_exit_code = "CAST(NULL AS Nullable(Int32))",
        no_http_status = "CAST(NULL AS Nullable(UInt16))",
    );
    // A failed call's end or item shares its call's `event_id`, which the call's name and shell
    // stages are read by: through the session sort key, then the event id's skip index.
    let failed_calls = format!(
        "SELECT session_id, event_id FROM core_tool_call_end \
            WHERE {in_range} AND error_fingerprint IS NOT NULL \
         UNION ALL SELECT session_id, event_id FROM core_codex_tool_call_item \
            WHERE {in_range} AND error_fingerprint IS NOT NULL"
    );
    let of_failed_calls = format!(
        "{TENANT_SQL} AND session_id IN (SELECT session_id FROM ({failed_calls})) \
            AND event_id IN (SELECT event_id FROM ({failed_calls}))"
    );

    // Each failure with its call's facts, its template, its shell call's stages, the rule that
    // refused it, and whether its last stage is a probe that answered.
    let refusal_rule = (0..RefusalRule::ALL.len())
        .map(|index| {
            format!(
                "failure.kind = 'tool_call' AND failure.harness = {{refusal_harness_{index}:String}} \
                    AND match(ifNull(template.message_template, ''), {{refusal_{index}:String}}), \
                 {{refusal_id_{index}:String}}"
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "SELECT failure.fingerprint AS fingerprint, failure.kind AS kind, failure.source AS source, \
            failure.event_id AS event_id, failure.session_id AS session_id, failure.ts AS ts, \
            failure.harness AS harness, failure.class AS class, failure.http_status AS http_status, \
            failure.api_error_code AS api_error_code, failure.exit_code AS exit_code, \
            failure.hook_event AS hook_event, call.facts AS facts, \
            template.message_template AS message_template, shell.stages AS stages, \
            CAST(multiIf({refusal_rule}, NULL) AS Nullable(String)) AS refusal_rule, \
            toBool(refusal_rule IS NULL AND kind = 'tool_call' \
                AND ifNull(exit_code = {PROBE_EXIT_CODE}, false) \
                AND (has({{probes:Array(String)}}, ifNull(stages[-1].1, '')) \
                    OR has({{probes:Array(String)}}, \
                        ifNull(concat(stages[-1].1, ' ', stages[-1].2), '')))) AS is_probe \
         FROM ({failures}) AS failure \
         LEFT JOIN (SELECT session_id, event_id, \
                argMax((name, kind, category), (normalizer_version, name, kind, category)) AS facts \
            FROM core_tool_call WHERE {of_failed_calls} GROUP BY session_id, event_id) AS call \
            ON call.session_id = failure.session_id AND call.event_id = failure.event_id \
         LEFT JOIN (SELECT session_id, event_id, argMax(stages, normalizer_version) AS stages \
            FROM core_tool_call_shell WHERE {of_failed_calls} GROUP BY session_id, event_id) AS shell \
            ON shell.session_id = failure.session_id AND shell.event_id = failure.event_id \
         LEFT JOIN (SELECT session_id, event_id, any(message_template) AS message_template \
            FROM core_content_errors WHERE {in_range} GROUP BY session_id, event_id) AS template \
            ON template.session_id = failure.session_id AND template.event_id = failure.event_id"
    )
}

/// The reading tenant's error groups over `range`, the most recently seen first.
///
/// A row per probe left out of them comes first, which [`ErrorGroupList::from_read`] splits off
/// before it cuts the groups to the list. With `is_actionable_only`, it keeps only the groups a
/// person would act on: every request's and hook's, and a tool call's (not a refusal's) with
/// [`ACTIONABLE_IN_SESSION_MIN`] failures in one session or failures in
/// [`ACTIONABLE_SESSIONS_MIN`] sessions; with `sessions`, only those sessions' failures.
pub fn error_groups(
    range: TimeRange,
    is_actionable_only: bool,
    sessions: Option<&[SessionId]>,
) -> CompiledQuery<ErrorGroupRow> {
    let classified = classified_failures_sql();

    // The group key: a probe's last stage and exit code; a refusal's rule; else the fingerprint,
    // the tool and the shell call's lead stage (0, which reads as nulls, for no stage). A
    // failure's template is written from its record beside its row, at its time, so the range
    // that picks the failures picks their templates.
    let keyed = format!(
        "SELECT *, \
            multiIf(is_probe, length(stages), refusal_rule IS NOT NULL OR kind != 'tool_call', 0, \
                {lead_stage}) AS stage_index, \
            CAST(stages[stage_index].1 AS Nullable(String)) AS program, \
            stages[stage_index].2 AS subcommand, \
            if(is_probe OR refusal_rule IS NOT NULL, 0, fingerprint) AS key_fingerprint, \
            if(is_probe OR refusal_rule IS NOT NULL, NULL, nullIf(facts.1, '')) AS key_tool, \
            if(is_probe, exit_code, NULL) AS key_exit_code \
         FROM ({classified})",
        lead_stage = lead_stage_index_sql("stages"),
    );
    let key =
        "is_probe, key_fingerprint, refusal_rule, key_tool, program, subcommand, key_exit_code";
    let in_session = format!(
        "SELECT {key}, \
            argMax((fingerprint, kind, harness, class, http_status, api_error_code, exit_code, \
                nullIf(facts.1, ''), hook_event, if(facts.1 = '', NULL, toNullable(facts.2)), facts.3, \
                lower(hex(session_id)), lower(hex(event_id))), \
                (ts, event_id, session_id, source)) AS sample, \
            max((ts, event_id, session_id, source)) AS sample_order, \
            any(message_template) AS session_template, \
            count() AS session_failures, min(ts) AS first_ts, max(ts) AS last_ts \
         FROM ({keyed}) GROUP BY {key}, session_id"
    );
    let sql = format!(
        "SELECT toString(cityHash64(is_probe, key_fingerprint, ifNull(refusal_rule, ''), \
                ifNull(key_tool, ''), ifNull(program, ''), ifNull(subcommand, ''), \
                ifNull(key_exit_code, 0))) AS id, \
            is_probe, sample.1 AS fingerprint, sample.2 AS kind, sample.3 AS harness, \
            sample.4 AS class, sample.5 AS http_status, sample.6 AS api_error_code, \
            sample.7 AS exit_code, sample.8 AS tool, program, subcommand, refusal_rule, \
            sample.9 AS hook_event, sample.10 AS tool_kind, sample.11 AS tool_category, \
            message_template, failure_count, session_count, max_in_session, first_seen_at, \
            last_seen_at, sample.12 AS representative_session_id, \
            sample.13 AS representative_event_id \
         FROM (SELECT {key}, argMax(sample, sample_order) AS sample, \
                nullIf(any(session_template), '') AS message_template, \
                sum(session_failures) AS failure_count, count() AS session_count, \
                max(session_failures) AS max_in_session, \
                min(first_ts) AS first_seen_at, max(last_ts) AS last_seen_at \
            FROM ({in_session}) GROUP BY {key}) \
         WHERE is_probe OR NOT {{actionable_only:Bool}} OR sample.2 IN ('request', 'hook_run') \
            OR (refusal_rule IS NULL AND (max_in_session >= {ACTIONABLE_IN_SESSION_MIN} \
                OR session_count >= {ACTIONABLE_SESSIONS_MIN})) \
         ORDER BY is_probe DESC, last_seen_at DESC, fingerprint, id LIMIT {limit}",
        // Every probe row comes first, then one group past the list.
        limit = PROBE_COMMANDS.len() + ERROR_GROUPS_MAX + 1,
    );
    let text_list = |values: &[&str]| {
        ParamValue::TextList(values.iter().map(|&value| value.to_owned()).collect())
    };
    let mut params = vec![
        Param::new("probes", text_list(PROBE_COMMANDS)),
        Param::new("actionable_only", ParamValue::Bool(is_actionable_only)),
        Param::new("has_sessions", ParamValue::Bool(sessions.is_some())),
        Param::new(
            "session_ids",
            ParamValue::TextList(
                sessions
                    .unwrap_or_default()
                    .iter()
                    .map(ToString::to_string)
                    .collect(),
            ),
        ),
    ];
    params.extend(
        RefusalRule::ALL
            .iter()
            .enumerate()
            .flat_map(|(index, rule)| {
                [
                    (format!("refusal_{index}"), rule.template_pattern()),
                    (format!("refusal_harness_{index}"), rule.harness().as_str()),
                    (format!("refusal_id_{index}"), rule.as_str()),
                ]
                .map(|(name, text)| Param::new(&name, ParamValue::Text(text.to_owned())))
            }),
    );
    CompiledQuery::over(range, sql, params)
}

#[cfg(test)]
mod tests {
    use chrono::DateTime;
    use regex::Regex;

    use super::*;

    /// A tool call's group, fingerprinted `fingerprint`, with no program, rule or template.
    fn group(fingerprint: u64) -> ErrorGroupRow {
        ErrorGroupRow {
            id: fingerprint.to_string(),
            is_probe: false,
            fingerprint,
            kind: FailureKind::ToolCall,
            harness: "claude-code".parse().expect("a harness"),
            class: None,
            http_status: None,
            api_error_code: None,
            exit_code: Some(1),
            tool: Some("Bash".to_owned()),
            program: None,
            subcommand: None,
            refusal_rule: None,
            tool_kind: None,
            tool_category: None,
            hook_event: None,
            message_template: None,
            failure_count: 1,
            session_count: 1,
            max_in_session: 1,
            first_seen_at: DateTime::UNIX_EPOCH,
            last_seen_at: DateTime::UNIX_EPOCH,
            representative_session_id: "0123456789abcdef0123456789abcdef"
                .parse()
                .expect("a session id"),
            representative_event_id: "0123456789abcdef0123456789abcdef"
                .parse()
                .expect("an event id"),
        }
    }

    #[test]
    fn each_plumbing_program_is_a_plain_name_the_sql_text_can_hold() {
        for program in PLUMBING_PROGRAMS {
            assert!(
                !program.is_empty() && !program.contains(['\'', '\\']),
                "{program}"
            );
        }
    }

    #[test]
    fn a_read_past_the_cap_is_cut_to_it_and_says_so() {
        for (read, listed, is_truncated) in [(0, 0, false), (200, 200, false), (201, 200, true)] {
            let list = ErrorGroupList::from_read((0..read).map(group).collect());
            assert_eq!(
                (list.groups.len(), list.is_truncated),
                (listed, is_truncated),
                "{read} read"
            );
        }
    }

    #[test]
    fn probe_rows_become_counts_and_never_take_a_groups_place() {
        let probe = |program: &str, subcommand: Option<&str>, count| ErrorGroupRow {
            is_probe: true,
            program: Some(program.to_owned()),
            subcommand: subcommand.map(str::to_owned),
            failure_count: count,
            ..group(0)
        };
        let mut rows = vec![probe("rg", None, 3), probe("git", Some("grep"), 9)];
        rows.extend((1..=200).map(group));
        let list = ErrorGroupList::from_read(rows);
        assert_eq!((list.groups.len(), list.is_truncated), (200, false));
        assert_eq!(
            list.probe_counts,
            [
                ProbeCount {
                    program: "git".to_owned(),
                    subcommand: Some("grep".to_owned()),
                    exit_code: 1,
                    failure_count: 9,
                },
                ProbeCount {
                    program: "rg".to_owned(),
                    subcommand: None,
                    exit_code: 1,
                    failure_count: 3,
                },
            ]
        );
    }

    /// Message templates as harnesses recorded them, each beside the rule it must match, or none.
    const TEMPLATES: &[(&str, Option<RefusalRule>)] = &[
        (
            "Blocked: sleep <num> followed by: tail <num> <path> To wait for a condition, use Monitor",
            Some(RefusalRule::SleepBlocker),
        ),
        (
            "Blocked: standalone sleep <num>. To wait for a condition, use Monitor with an until-loop",
            Some(RefusalRule::SleepBlocker),
        ),
        (
            "Blocked: Start-Sleep <num> followed by: Get-Content <path>",
            Some(RefusalRule::SleepBlocker),
        ),
        (
            "This session is isolated in the worktree <path>, but this command runs sed with a value computed at runtime",
            Some(RefusalRule::WorktreeIsolation),
        ),
        (
            "This agent is isolated in the worktree <path>, but this command is too complex to verify",
            Some(RefusalRule::WorktreeIsolation),
        ),
        (
            "This session is isolated in the worktree <path> Edit the worktree copy of this file instead",
            Some(RefusalRule::WorktreeIsolation),
        ),
        (
            "File content (<num> tokens) exceeds maximum allowed tokens (<num>). Use offset and limit parameters",
            Some(RefusalRule::ReadSizeLimit),
        ),
        (
            "File content (<num>) exceeds maximum allowed size (<num>). Use offset and limit parameters",
            Some(RefusalRule::ReadSizeLimit),
        ),
        // Near misses: other hosts' blocks, other tools' size limits and other failures.
        ("Blocked: Host header does not match the dev server", None),
        ("Blocked: sleeping is not allowed", None),
        ("PDF file exceeds maximum allowed size of <num>", None),
        ("maxContentLength size of <num> exceeded", None),
        (
            "File does not exist. Note: your current working directory is <path>",
            None,
        ),
        ("String to replace not found in file.", None),
        ("The worktree <path> is isolated", None),
    ];

    #[test]
    fn each_refusal_rule_matches_its_harness_text_and_no_other() {
        let patterns: Vec<_> = RefusalRule::ALL
            .iter()
            .map(|rule| {
                (
                    *rule,
                    Regex::new(rule.template_pattern()).expect("a valid pattern"),
                )
            })
            .collect();
        for &(template, expected) in TEMPLATES {
            let matched: Vec<_> = patterns
                .iter()
                .filter(|(_, pattern)| pattern.is_match(template))
                .map(|(rule, _)| *rule)
                .collect();
            assert_eq!(matched, Vec::from_iter(expected), "{template}");
        }
    }

    #[test]
    fn a_title_names_the_rule_program_or_tool_and_what_failed() {
        let cases = [
            (group(1), "Bash exited 1"),
            (
                ErrorGroupRow {
                    program: Some("rg".to_owned()),
                    ..group(1)
                },
                "rg exited 1",
            ),
            (
                ErrorGroupRow {
                    program: Some("git".to_owned()),
                    subcommand: Some("push".to_owned()),
                    exit_code: Some(128),
                    ..group(1)
                },
                "git push exited 128",
            ),
            (
                ErrorGroupRow {
                    exit_code: None,
                    refusal_rule: Some(RefusalRule::SleepBlocker),
                    message_template: Some("Blocked: sleep <num>".to_owned()),
                    ..group(1)
                },
                "Claude Code blocked sleep polling",
            ),
            (
                ErrorGroupRow {
                    exit_code: None,
                    tool: Some("Edit".to_owned()),
                    message_template: Some("String to replace not found in file.".to_owned()),
                    ..group(1)
                },
                "Edit: String to replace not found in file.",
            ),
            (
                ErrorGroupRow {
                    exit_code: None,
                    tool: Some("preview_evaluate".to_owned()),
                    ..group(1)
                },
                "preview_evaluate failed",
            ),
            (
                ErrorGroupRow {
                    kind: FailureKind::Request,
                    exit_code: None,
                    tool: None,
                    class: Some("rate_limit".to_owned()),
                    http_status: Some(429),
                    ..group(1)
                },
                "rate_limit 429",
            ),
            (
                ErrorGroupRow {
                    kind: FailureKind::Request,
                    exit_code: None,
                    tool: None,
                    class: Some("server".to_owned()),
                    http_status: Some(529),
                    api_error_code: Some("overloaded_error".to_owned()),
                    ..group(1)
                },
                "server 529 overloaded_error",
            ),
            (
                ErrorGroupRow {
                    kind: FailureKind::HookRun,
                    tool: None,
                    hook_event: Some("PreToolUse".to_owned()),
                    exit_code: None,
                    message_template: Some("x".repeat(100)),
                    ..group(1)
                },
                &format!("PreToolUse hook: {}…", "x".repeat(80)),
            ),
        ];
        for (row, title) in cases {
            assert_eq!(row.title(), title);
        }
    }
}

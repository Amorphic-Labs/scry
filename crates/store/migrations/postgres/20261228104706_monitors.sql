-- Monitors, their alerts, runs and history, and what a person did to the inbox that shows them.

-- A monitor is a query scry runs on a schedule, over a registry metric or SQL of its own, of kind
-- `threshold` (each group whose value crosses fires) or `match` (each row the query returns fires,
-- keyed by its `group_by` columns). An open firing is an alert, one per (monitor, group).
--
-- A monitor's query is a registry metric (`metric`, `value_name`, null for the metric's only
-- value, and `filters`, a list of {dimension, value} objects) or `sql`, one ClickHouse SELECT,
-- with `sql_parameters`, the values of its typed placeholders as {name, type, value, default}
-- objects.
-- A threshold monitor has a `comparison`, `thresholds` (a critical level, a warning one or both,
-- each a `value` and an optional `resolve_at`, as the API's JSON) and the fewest samples a
-- group needs before it may fire (`min_count`); a match monitor has a `severity` instead. `group_by`
-- names the dimensions, or a SQL query's columns, it fires per. It runs every `every_seconds` (at
-- least 10, how often the runner looks for due monitors) over `range_seconds` ending
-- `delay_seconds` before the run; the delay defaults to 60, the slowest export interval of the
-- harnesses' sources: both export metrics every 60 s, logs and traces every 5 s. A group fires
-- once `trigger_after_runs` of the monitor's last `trigger_from_runs` runs cross; at most 12.
-- `on_no_data` says what an open alert does on a run with no row for it: `keep` leaves it as it
-- is, `resolve` ends it, and `alert` ends it and opens the monitor's no-data alert while the
-- query returns no row at all. `is_per_group` off holds one alert for the monitor, keyed by the
-- monitor alone and open while any group crosses. A monitor is snoozed until `disabled_until`. Its
-- `scope` is `tenant`, over the tenant's own data, or `install`, over the install's own (its
-- cursors, agents, collector, disks and ClickHouse), whose monitors the install's operator alone
-- holds: the install's first tenant. Its `category` says where its alerts show: `resource` ones on
-- pipeline health alone, the others in the inbox. `setting_key` is the harness setting a `setup`
-- monitor is about, its `SettingCheck.key` (`OTEL_LOG_TOOL_DETAILS`, `otel.log_user_prompt`),
-- whose description the harness module gives. A built-in monitor's columns are scry's
-- definition, which a release may replace; a person's changes to it, its parameters' values,
-- thresholds, schedule, no-data setting, on/off and snooze, sit in `overrides` as the API's JSON,
-- and a reset clears them.
CREATE TABLE monitors (
    tenant_id          uuid             NOT NULL,
    monitor_id         uuid             NOT NULL,
    name               text             NOT NULL,
    kind               text             NOT NULL CHECK (kind IN ('threshold', 'match')),
    metric             text,
    value_name         text,
    filters            jsonb            NOT NULL DEFAULT '[]' CHECK (jsonb_typeof(filters) = 'array'),
    sql                text,
    sql_parameters     jsonb            NOT NULL DEFAULT '[]'
        CHECK (jsonb_typeof(sql_parameters) = 'array'),
    group_by           jsonb            NOT NULL DEFAULT '[]' CHECK (jsonb_typeof(group_by) = 'array'),
    range_seconds      integer          NOT NULL CHECK (range_seconds > 0),
    every_seconds      integer          NOT NULL DEFAULT 60 CHECK (every_seconds >= 10),
    delay_seconds      integer          NOT NULL DEFAULT 60 CHECK (delay_seconds >= 0),
    trigger_after_runs integer          NOT NULL DEFAULT 1,
    trigger_from_runs  integer          NOT NULL DEFAULT 1,
    on_no_data         text             NOT NULL DEFAULT 'keep'
        CHECK (on_no_data IN ('keep', 'resolve', 'alert')),
    is_per_group       boolean          NOT NULL DEFAULT true,
    disabled_until     timestamptz,
    comparison         text             CHECK (comparison IN ('at_least', 'at_most')),
    thresholds         jsonb            CHECK (jsonb_typeof(thresholds) = 'object'),
    severity           text             CHECK (severity IN ('warning', 'critical')),
    min_count          bigint           NOT NULL DEFAULT 0 CHECK (min_count >= 0),
    category           text             NOT NULL
        CHECK (category IN ('behaviour', 'data_loss', 'setup', 'resource')),
    scope              text             NOT NULL DEFAULT 'tenant' CHECK (scope IN ('tenant', 'install')),
    setting_key        text,
    description        text             NOT NULL DEFAULT '',
    is_enabled         boolean          NOT NULL DEFAULT true,
    is_builtin         boolean          NOT NULL DEFAULT false,
    overrides          jsonb            CHECK (jsonb_typeof(overrides) = 'object'),
    created_at         timestamptz      NOT NULL DEFAULT now(),
    updated_at         timestamptz      NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, monitor_id),
    CHECK ((metric IS NULL) <> (sql IS NULL)),
    CHECK (metric IS NOT NULL OR (value_name IS NULL AND filters = '[]')),
    CHECK (sql IS NOT NULL OR sql_parameters = '[]'),
    CHECK ((kind = 'threshold') = (comparison IS NOT NULL)),
    CHECK ((kind = 'threshold') = (thresholds IS NOT NULL)),
    CHECK ((kind = 'match') = (severity IS NOT NULL)),
    CHECK (is_builtin OR overrides IS NULL),
    CHECK (kind = 'threshold' OR min_count = 0),
    CHECK (1 <= trigger_after_runs AND trigger_after_runs <= trigger_from_runs
           AND trigger_from_runs <= 12),
    CHECK ((category = 'setup') = (setting_key IS NOT NULL))
);

CREATE UNIQUE INDEX monitors_name ON monitors (tenant_id, name);

-- One row per alert, a firing of one of a monitor's groups (or a match monitor's rows by key):
-- the group as a list of {dimension, value} objects in group_by's order, empty for a monitor
-- with no group_by or that isn't per group. (`group` is the API's word; SQL reserves
-- it.) An alert is pending from the first run its group crosses (`pending_since`) and fires once
-- enough of the monitor's last runs cross (`fired_at`); a pending one that crosses on none of
-- them is deleted, since it never fired. Its value is the one the latest crossing run saw, null
-- for a match monitor. A no-data alert (`is_no_data`) has no group and no value. Its `severity`
-- is the level its group crosses, which may rise and fall while it stays open, so an
-- acknowledgement of it holds through an escalation; a match monitor's is the monitor's.
CREATE TABLE alerts (
    tenant_id     uuid             NOT NULL,
    alert_id      uuid             NOT NULL,
    monitor_id    uuid             NOT NULL,
    group_values  jsonb            NOT NULL CHECK (jsonb_typeof(group_values) = 'array'),
    is_no_data    boolean          NOT NULL DEFAULT false,
    severity      text             NOT NULL CHECK (severity IN ('warning', 'critical')),
    pending_since timestamptz      NOT NULL,
    fired_at      timestamptz,
    resolved_at   timestamptz,
    value         double precision,
    PRIMARY KEY (tenant_id, alert_id),
    FOREIGN KEY (tenant_id, monitor_id) REFERENCES monitors ON DELETE CASCADE,
    CHECK (fired_at IS NULL OR fired_at >= pending_since),
    CHECK (resolved_at IS NULL OR resolved_at >= fired_at),
    CHECK (resolved_at IS NULL OR fired_at IS NOT NULL),
    CHECK (NOT is_no_data OR (group_values = '[]' AND value IS NULL))
);

-- One open alert per group, and one no-data alert, keyed on a hash of the group's canonical jsonb
-- text, so a long dimension value can't pass the index's entry size.
CREATE UNIQUE INDEX alerts_one_open
    ON alerts (tenant_id, monitor_id, is_no_data, md5(group_values::text))
    WHERE resolved_at IS NULL;

-- When each monitor's next run is due. A runner claims a run by moving `next_at` on from the
-- value it read, so a second runner that read the same one writes nothing and skips the run.
-- What each run found is in ClickHouse's `core_monitor_run`.
CREATE TABLE monitor_schedules (
    tenant_id  uuid        NOT NULL,
    monitor_id uuid        NOT NULL,
    next_at    timestamptz NOT NULL,
    PRIMARY KEY (tenant_id, monitor_id),
    FOREIGN KEY (tenant_id, monitor_id) REFERENCES monitors ON DELETE CASCADE
);

-- Each change a person makes to a monitor, with who and when: `created`, `edited` (one row per
-- field, its JSON value before and after), `turned_on`, `turned_off`, `snoozed` (`after` the
-- snooze's end), `woken` and `reset`.
CREATE TABLE monitor_changes (
    tenant_id  uuid        NOT NULL,
    change_id  uuid        NOT NULL,
    monitor_id uuid        NOT NULL,
    changed_at timestamptz NOT NULL DEFAULT now(),
    actor      text        NOT NULL,
    kind       text        NOT NULL CHECK (kind IN ('created', 'edited', 'turned_on', 'turned_off',
                                                    'snoozed', 'woken', 'reset')),
    field      text,
    before     jsonb,
    after      jsonb,
    PRIMARY KEY (tenant_id, change_id),
    FOREIGN KEY (tenant_id, monitor_id) REFERENCES monitors ON DELETE CASCADE,
    CHECK ((kind = 'edited') = (field IS NOT NULL))
);

CREATE INDEX monitor_changes_latest ON monitor_changes (tenant_id, monitor_id, changed_at DESC);

-- The rows each run of a certified built-in match monitor returned, kept for seven days so its
-- overview shows what matched. A run's logical identity is its monitor and due time, as
-- core_monitor_run's insert token names it. A run kept while a purge of its tenant ran is
-- `withheld`, with no rows, from `withheld_since`, that purge's start.
CREATE TABLE monitor_match_runs (
    tenant_id      uuid        NOT NULL,
    monitor_id     uuid        NOT NULL,
    scheduled_at   timestamptz NOT NULL,
    ran_at         timestamptz NOT NULL,
    sql_sha256     text        NOT NULL CHECK (sql_sha256 ~ '^[0-9a-f]{64}$'),
    columns        jsonb       NOT NULL CHECK (jsonb_typeof(columns) = 'array'),
    row_count      integer     NOT NULL CHECK (row_count >= 0),
    rows_kept      integer     NOT NULL CHECK (rows_kept BETWEEN 0 AND row_count),
    withheld_since timestamptz,
    PRIMARY KEY (tenant_id, monitor_id, scheduled_at),
    FOREIGN KEY (tenant_id, monitor_id) REFERENCES monitors ON DELETE CASCADE,
    CHECK (withheld_since IS NULL OR rows_kept = 0)
);

-- One returned row: its place in the answer, the session that owns it, the alert its key held
-- after the run (null when the run knows of no open one: opening it failed, or another runner
-- ended or fired it first), and its cells in the answer's column order.
CREATE TABLE monitor_match_rows (
    tenant_id    uuid        NOT NULL,
    monitor_id   uuid        NOT NULL,
    scheduled_at timestamptz NOT NULL,
    ordinal      integer     NOT NULL CHECK (ordinal >= 0),
    session_id   bytea       NOT NULL CHECK (octet_length(session_id) = 16),
    alert_id     uuid,
    cells        jsonb       NOT NULL CHECK (jsonb_typeof(cells) = 'array'),
    PRIMARY KEY (tenant_id, monitor_id, scheduled_at, ordinal),
    FOREIGN KEY (tenant_id, monitor_id, scheduled_at) REFERENCES monitor_match_runs ON DELETE CASCADE
);

-- A purge deletes its sessions' rows, and each pass deletes the runs that ran seven days ago, as
-- the run log keeps a run seven days from when it ran, however late it was due.
CREATE INDEX monitor_match_rows_session ON monitor_match_rows (tenant_id, session_id);

CREATE INDEX monitor_match_runs_ran ON monitor_match_runs (tenant_id, ran_at);

-- Orders each run's start against each purge's end with no clock: a run takes a generation before
-- its query and a purge's end takes one, so a purge whose end's is larger ended after the run's
-- query began, however the database's clock moved.
CREATE SEQUENCE monitor_match_fence;

-- What a person did to Attention's inbox: the producer owns an item's open and resolved, and
-- attention owns its acknowledgement, by fingerprint, and its mutes, by subject.

-- A person's acknowledgement of an inbox item, by its fingerprint (`monitors:<id>:<group>`),
-- which holds no window or version. It covers the episode open when it was made: an alert that
-- fires after `acknowledged_at` shows again.
CREATE TABLE inbox_acknowledgements (
    tenant_id       uuid        NOT NULL,
    fingerprint     text        NOT NULL,
    acknowledged_at timestamptz NOT NULL DEFAULT now(),
    actor           text        NOT NULL,
    PRIMARY KEY (tenant_id, fingerprint)
);

-- A mute of every inbox item about one subject (`kind:id`, such as `monitor:<id>` or
-- `session:<hex>`), until `muted_until`, or for good when it is null.
CREATE TABLE inbox_mutes (
    tenant_id   uuid        NOT NULL,
    subject     text        NOT NULL,
    muted_at    timestamptz NOT NULL DEFAULT now(),
    muted_until timestamptz,
    actor       text        NOT NULL,
    PRIMARY KEY (tenant_id, subject),
    CHECK (muted_until IS NULL OR muted_until > muted_at)
);

-- Each table shows and accepts only the transaction's tenant.
ALTER TABLE monitors ENABLE ROW LEVEL SECURITY;
CREATE POLICY tenant ON monitors USING (tenant_id = current_setting('scry.tenant')::uuid);
ALTER TABLE alerts ENABLE ROW LEVEL SECURITY;
CREATE POLICY tenant ON alerts USING (tenant_id = current_setting('scry.tenant')::uuid);
ALTER TABLE monitor_schedules ENABLE ROW LEVEL SECURITY;
CREATE POLICY tenant ON monitor_schedules USING (tenant_id = current_setting('scry.tenant')::uuid);
ALTER TABLE monitor_changes ENABLE ROW LEVEL SECURITY;
CREATE POLICY tenant ON monitor_changes USING (tenant_id = current_setting('scry.tenant')::uuid);
ALTER TABLE monitor_match_runs ENABLE ROW LEVEL SECURITY;
CREATE POLICY tenant ON monitor_match_runs USING (tenant_id = current_setting('scry.tenant')::uuid);
ALTER TABLE monitor_match_rows ENABLE ROW LEVEL SECURITY;
CREATE POLICY tenant ON monitor_match_rows USING (tenant_id = current_setting('scry.tenant')::uuid);
ALTER TABLE inbox_acknowledgements ENABLE ROW LEVEL SECURITY;
CREATE POLICY tenant ON inbox_acknowledgements
    USING (tenant_id = current_setting('scry.tenant')::uuid);
ALTER TABLE inbox_mutes ENABLE ROW LEVEL SECURITY;
CREATE POLICY tenant ON inbox_mutes USING (tenant_id = current_setting('scry.tenant')::uuid);

-- Features edit these tables, but only read the match rows and drop expired runs: the runner writes
-- those as the store's own user, since the write reads the purges.
DO $$
DECLARE
    feature text := current_setting('scry.feature_role');
BEGIN
    EXECUTE format('GRANT SELECT, INSERT, UPDATE, DELETE ON monitors, alerts, monitor_schedules, '
                   'monitor_changes, inbox_acknowledgements, inbox_mutes TO %I', feature);
    EXECUTE format('GRANT SELECT, DELETE ON monitor_match_runs, monitor_match_rows TO %I', feature);
END
$$;

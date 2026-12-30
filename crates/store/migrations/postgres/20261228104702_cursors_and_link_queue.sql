-- What the server's loops have read and what waits to be linked: read positions, the link queue and
-- the versions the harnesses' scans map with. They span tenants, so none has row-level security and
-- only the store's own user reads them.

-- Read positions over ClickHouse tables: a scan's per raw table, a linker's per core table. A
-- cursor's saved plan is the blocks from `done_hi + 1` to `plan_hi`, saved before they are read; a
-- cursor with no plan has `plan_hi` null. A linker version has two cursors per table: `live` from
-- the table's maximum when the version started, and `backfill` replaying blocks up to that maximum,
-- its `stop_hi`. A scan's cursor is always `live`. Startup deletes the rows of older versions and of
-- consumers no longer run.
CREATE TABLE cursors (
    consumer          text    NOT NULL,
    version           integer NOT NULL,
    source_table      text    NOT NULL,
    source_table_uuid uuid    NOT NULL,
    done_hi           bigint  NOT NULL DEFAULT 0,
    plan_hi           bigint,
    pass              text    NOT NULL DEFAULT 'live' CHECK (pass IN ('live', 'backfill')),
    stop_hi           bigint,
    PRIMARY KEY (consumer, version, source_table, pass),
    CHECK ((pass = 'backfill') = (stop_hi IS NOT NULL)),
    CHECK (plan_hi > done_hi)
);

-- The link queue: one entry per (tenant, linker, linker version, unit kind, unit) whose unit gained
-- rows since that linker last linked it. Every enqueue, the first insert included, sets
-- generation = nextval('link_queue_generation'); on a conflict the value is drawn in
-- DO UPDATE SET, under the row lock, never taken from EXCLUDED. A linked entry is dequeued only
-- while generation is the value read, so an enqueue during linking keeps it queued, and each
-- batch stores the generation it settles, which orders a unit's batches.
-- The sequence stays CACHE 1: only then does Postgres hand out nextval values in time order
-- across sessions. It never repeats a value, so an entry dequeued and enqueued again can't match
-- a generation a slower settle pass read. The insert path's DEFAULT is drawn before the conflict
-- check, which with CACHE 1 only skips a value. The server raises the sequence at startup to
-- core_link's highest generation, so a restored or recreated database can't go back; a restore
-- happens only while the server is stopped.
CREATE SEQUENCE link_queue_generation CACHE 1;

-- A unit is a turn, a session or a UTC day: the core.slow_thresholds consumer queues the days whose
-- thresholds it stores. A day's `unit` and `session` both hold the day's ISO 8601 text
-- (`2026-11-11`) padded with zero bytes to 16, as its header's `unit` in ClickHouse's core_link
-- does, so no replay's mark of a session matches it.
--
-- `first_seen_at` is when an entry was first queued since its unit was last linked: a consumer with
-- a longest wait settles a unit whose rows keep arriving once its entry is that old, so a running
-- session's call lines are stored at least that often. A conflict keeps the stored value; a dequeue
-- and a new insert start it again, and a settle an enqueue superseded moves it up to the newest row
-- that settle read.
CREATE TABLE link_queue (
    tenant_id      uuid        NOT NULL,
    linker         text        NOT NULL,
    linker_version integer     NOT NULL,
    unit_kind      text        NOT NULL CHECK (unit_kind IN ('turn', 'session', 'day')),
    unit           bytea       NOT NULL CHECK (octet_length(unit) = 16),
    session        bytea       NOT NULL CHECK (octet_length(session) = 16), -- the unit itself for a session
    last_seen_at   timestamptz NOT NULL,
    ended          boolean     NOT NULL DEFAULT false,
    pass           text        NOT NULL CHECK (pass IN ('live', 'backfill')), -- live once any enqueue was live
    generation     bigint      NOT NULL DEFAULT nextval('link_queue_generation'),
    first_seen_at  timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, linker, linker_version, unit_kind, unit)
);

-- A session consumer's entry waits while its session has an input's entry queued, which each due
-- read looks up by tenant and session.
CREATE INDEX link_queue_session ON link_queue (tenant_id, session);

-- The normalizer versions each harness's or connector's (`owner`'s) scans map with. A scan's cursor
-- names no normalizer and no version, so the server compares its owners' normalizers with these rows
-- at start, and any difference starts a version-bump run that replays the owner's history; the rows
-- are replaced in the same transaction. A version bump replays the streams its normalizers read,
-- before it or now, so each version keeps the streams it reads: each stream's raw table and its
-- name, in matching order.
CREATE TABLE normalizer_versions (
    -- The constraint says `harness` for either kind of owner, here and in the replay tables.
    owner      text    CONSTRAINT normalizer_versions_harness_not_null NOT NULL,
    normalizer text    NOT NULL,
    version    integer NOT NULL CHECK (version >= 0),
    raw_tables text[]  NOT NULL,
    streams    text[]  NOT NULL,
    PRIMARY KEY (owner, normalizer),
    CHECK (cardinality(raw_tables) = cardinality(streams))
);

-- Each stream's recorded index version: the session index version at which every raw record of the
-- stream up to its harness's scan has its row. A scan indexes only what it reads, so the replay
-- runner rebuilds each running stream with no row at the running version from raw, then records it
-- here; a start deletes the rows of the streams it doesn't read, whose records its scans skip.
CREATE TABLE session_index_versions (
    harness   text    NOT NULL,
    raw_table text    NOT NULL,
    stream    text    NOT NULL,
    version   integer NOT NULL CHECK (version >= 0),
    PRIMARY KEY (harness, raw_table, stream)
);

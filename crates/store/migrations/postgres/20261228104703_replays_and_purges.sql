-- Replay runs, their queues, and the purges that run as replays. A run spans tenants, as the cursors
-- do, so these tables have no row-level security and only the store's own user reads them.

-- One row per run: a harness or a connector (`owner`) whose normalizers changed version at a start
-- (each bumped normalizer with its old and new version, in matching order), one session on demand,
-- one owner's records, every session, or a purge. A run lists its steps once its harnesses' session
-- indexes have caught up with their normalizers, so `listed_at` is null until then; `ended_at` is
-- set when its last step is done, and a purge's once its partitions are rewritten too. A session
-- purge's run has the session's harness as its owner; a secret purge's matches may belong to several
-- owners, so its run, like a run of every session, names none.
CREATE TABLE replays (
    replay_id     bigint      GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    -- Random per run and named by its insert tokens, so a run started after Postgres was restored
    -- or recreated never spells an earlier run's tokens, which ClickHouse would drop.
    run_key       uuid        NOT NULL UNIQUE DEFAULT gen_random_uuid(),
    trigger       text        NOT NULL CHECK (trigger IN ('version_bump', 'session', 'owner', 'all',
                                                          'purge_session', 'purge_secret')),
    owner         text,
    normalizers   text[],
    from_versions integer[],
    to_versions   integer[],
    started_at    timestamptz NOT NULL DEFAULT now(),
    ended_at      timestamptz,
    -- Why a run stopped advancing, from its first failed try or held step until a step is done:
    -- `failing` while its latest try failed, `waiting` while a step waits for a normalizer, and
    -- `low_disk` while the runner pauses it because ClickHouse's free disk past its reserve is under
    -- the runner's disk headroom, with the error or what the step waits for as its reason.
    stalled_since timestamptz,
    stall_reason  text,
    stall_kind    text        CHECK (stall_kind IN ('failing', 'waiting', 'low_disk')),
    listed_at     timestamptz,
    -- A replay's deletes leave dead rows in their parts, behind patch parts and deleted masks, until
    -- their partitions are rewritten. This is when the runner rewrote them, after the run ended and
    -- once no run was left unfinished. A purge rewrites its own partitions before it ends, so a
    -- purge's run stays null.
    compacted_at  timestamptz,
    -- The streams whose records a version-bump run replays, as normalizer_versions spells them; null
    -- for every stream.
    raw_tables    text[],
    streams       text[],
    CHECK (streams IS NULL OR trigger = 'version_bump'),
    CHECK ((trigger = 'version_bump') = (normalizers IS NOT NULL)),
    CHECK ((normalizers IS NULL) = (from_versions IS NULL AND to_versions IS NULL)),
    CHECK (cardinality(normalizers) = cardinality(from_versions)
           AND cardinality(normalizers) = cardinality(to_versions)),
    CHECK ((raw_tables IS NULL) = (streams IS NULL)),
    CHECK (cardinality(raw_tables) = cardinality(streams)),
    CHECK ((stalled_since IS NULL) = (stall_reason IS NULL)),
    CHECK ((stall_kind IS NULL) = (stalled_since IS NULL)),
    CONSTRAINT replays_owner_check
        CHECK ((trigger IN ('all', 'purge_secret')) = (owner IS NULL))
);

-- A run's queue in replay order, newest first: one session of a harness, or the records of an owner
-- in some blocks of one raw table: a harness's that name no session, or a connector's, whether their
-- rows name sessions or not. `attempt` rises before each try deletes the step's rows, and names that
-- try in its insert tokens. A step `replaying` is the mark live normalize passes read, leaving its
-- session's rows to the replay. `held_at` is when a step last went back to wait for a normalizer:
-- the runner takes held steps only once no other step is left, the longest held first, so each held
-- step gets its turn.
CREATE TABLE replay_steps (
    replay_id  bigint  NOT NULL REFERENCES replays ON DELETE CASCADE,
    ordinal    integer NOT NULL CHECK (ordinal >= 0),
    tenant_id  uuid    NOT NULL,
    owner      text    CONSTRAINT replay_steps_harness_not_null NOT NULL,
    session_id bytea   CHECK (octet_length(session_id) = 16),
    raw_table  text,
    blocks     bigint[],
    attempt    integer NOT NULL DEFAULT 0 CHECK (attempt >= 0),
    state      text    NOT NULL DEFAULT 'pending' CHECK (state IN ('pending', 'replaying', 'done')),
    held_at    timestamptz,
    -- The turns of a session step's session its harness's turn linkers link, saved before a try
    -- deletes the session's rows and added to by each later try, so a retry relinks a turn whose
    -- rows an earlier try took: `linked_turns[i]` is a turn the linker `turn_linkers[i]` links.
    turn_linkers text[]  NOT NULL DEFAULT '{}',
    linked_turns bytea[] NOT NULL DEFAULT '{}',
    -- A connector replay saves every affected session and its old turns before swapping rows, so a
    -- retry can refresh sessions whose last row an earlier try removed. Unfinished steps keep their
    -- saved sessions out of settling until relink and derived work is queued.
    block_sessions jsonb NOT NULL DEFAULT '{}',
    -- The raw table a block step reads, pinned before its first raw read. An already-attempted step
    -- with none can't safely identify any staging or partial swap it may have left behind.
    source_table_uuid uuid,
    -- Only a newly listed block step proves its raw source has not been read, and a failed claim or
    -- pin write preserves that proof.
    source_is_unread boolean NOT NULL DEFAULT false,
    -- The tables a swap's rows left or joined: a retry still owes refreshes for tables whose last row
    -- the first swap removed. Null with saved sessions means the swap did not record its tables.
    block_tables text[],
    PRIMARY KEY (replay_id, ordinal),
    CHECK ((session_id IS NULL) = (raw_table IS NOT NULL AND blocks IS NOT NULL)),
    CHECK (cardinality(turn_linkers) = cardinality(linked_turns)),
    CHECK (source_table_uuid IS NULL OR raw_table IS NOT NULL),
    CHECK (NOT source_is_unread OR (raw_table IS NOT NULL AND source_table_uuid IS NULL))
);

CREATE INDEX replay_steps_replaying ON replay_steps (owner) WHERE state = 'replaying';

-- Whether a session waits in a run that hasn't ended: a lookup by tenant and session among the
-- steps not done, instead of a scan of every step of every run.
CREATE INDEX replay_steps_unfinished_session ON replay_steps (tenant_id, session_id)
    WHERE state <> 'done';

-- Only steps a try has begun can hold settlement. A block step can hold many sessions, so checking
-- the session id alone can't rule it out. This keeps the untouched backlog out of the tenant scan.
CREATE INDEX replay_steps_started_unfinished ON replay_steps (tenant_id)
    WHERE state <> 'done' AND attempt > 0;

-- One row per purge, beside its run: who asked, and what. A session purge stores the rows it
-- deletes per table (`row_counts[i]` rows of `counted_tables[i]`) when a try first counts them,
-- before any delete, so a retry keeps them. None of the purge tables holds content or a secret's
-- value.
CREATE TABLE purges (
    replay_id      bigint PRIMARY KEY REFERENCES replays,
    tenant_id      uuid   NOT NULL,
    requested_by   text   NOT NULL,
    session_id     bytea  CHECK (octet_length(session_id) = 16),
    rule           text,
    counted_tables text[],
    row_counts     bigint[],
    -- A session purge's reach in each raw table (`head_blocks[i]` of `head_tables[i]`): the head it
    -- read under the cursor locks before its deletes, stored with the end of its step. A connector's
    -- step leaves out a purged session's rows of records at or before it, and stages the rows of
    -- records past it; a purge whose step hasn't ended has none. A block bound belongs to the raw
    -- table's incarnation captured with it, `head_uuids[i]`; a purge with none has an unknown reach.
    head_tables    text[],
    head_blocks    bigint[],
    head_uuids     uuid[],
    -- The generation of `monitor_match_fence` its end took.
    ended_fence_generation bigint,
    CHECK ((session_id IS NULL) <> (rule IS NULL)),
    CHECK (rule IS NULL OR counted_tables IS NULL),
    CHECK ((counted_tables IS NULL) = (row_counts IS NULL)),
    CHECK (cardinality(counted_tables) = cardinality(row_counts)),
    CHECK (session_id IS NOT NULL OR head_tables IS NULL),
    CHECK ((head_tables IS NULL) = (head_blocks IS NULL)),
    CHECK (cardinality(head_tables) = cardinality(head_blocks)),
    CHECK (head_uuids IS NULL OR head_tables IS NOT NULL),
    CHECK (cardinality(head_uuids) = cardinality(head_tables)),
    CHECK (array_position(head_uuids, NULL) IS NULL)
);

-- Each kept monitor run's write looks for its tenant's purges that haven't ended.
CREATE INDEX purges_tenant ON purges (tenant_id);

-- The partitions a purge's writes touched, which the runner rewrites once its last step is done.
-- Every try and every step adds to them, so a retry that finds more covers them too.
CREATE TABLE purge_partitions (
    replay_id    bigint NOT NULL REFERENCES purges ON DELETE CASCADE,
    table_name   text   NOT NULL,
    partition_id text   NOT NULL,
    PRIMARY KEY (replay_id, table_name, partition_id)
);

-- The copies of the secret a secret purge masks, each once, by its place: a byte range of a log's
-- body (`place` 'log_body'), or of the attribute `attribute_key` of a log ('log_attribute'), a
-- span ('span_attribute') or the span's event `event_index` ('event_attribute'), of one raw
-- record of `raw_table`, the table the place's kind belongs to.
CREATE TABLE purge_matches (
    replay_id     bigint  NOT NULL REFERENCES purges ON DELETE CASCADE,
    raw_table     text    NOT NULL,
    block         bigint  NOT NULL CHECK (block >= 0),
    block_offset  bigint  NOT NULL CHECK (block_offset >= 0),
    place         text    NOT NULL
        CHECK (place IN ('log_body', 'log_attribute', 'span_attribute', 'event_attribute')),
    attribute_key text,
    event_index   integer CHECK (event_index >= 0),
    match_start   integer NOT NULL CHECK (match_start >= 0),
    match_end     integer NOT NULL,
    CHECK (match_start < match_end),
    CHECK (raw_table = CASE WHEN place IN ('log_body', 'log_attribute') THEN 'raw_otel_logs'
                            ELSE 'raw_otel_traces' END),
    CHECK ((place = 'log_body') = (attribute_key IS NULL)),
    CHECK ((place = 'event_attribute') = (event_index IS NOT NULL))
);

CREATE INDEX purge_matches_replay ON purge_matches (replay_id);

-- The harnesses and connectors whose normalizers read a record a secret purge masks, each with the
-- session the record's ids name, null when it names none or the reader is a connector, so the run
-- re-derives its rows from the masked record. A record nobody reads has no row.
CREATE TABLE purge_readers (
    replay_id    bigint NOT NULL REFERENCES purges ON DELETE CASCADE,
    raw_table    text   NOT NULL CHECK (raw_table IN ('raw_otel_logs', 'raw_otel_traces')),
    block        bigint NOT NULL CHECK (block >= 0),
    block_offset bigint NOT NULL CHECK (block_offset >= 0),
    owner        text   CONSTRAINT purge_readers_harness_not_null NOT NULL,
    session_id   bytea  CHECK (octet_length(session_id) = 16),
    PRIMARY KEY (replay_id, raw_table, block, block_offset, owner)
);

-- The sessions whose kept monitor match rows a purge deletes in the transaction that ends it: each
-- session it purges or re-derives, and each session sharing a call's event_id with one, read before
-- the purge's deletes while those rows are still there. A retry adds to what earlier tries stored.
CREATE TABLE purge_monitor_match_sessions (
    replay_id  bigint NOT NULL REFERENCES purges ON DELETE CASCADE,
    session_id bytea  NOT NULL CHECK (octet_length(session_id) = 16),
    PRIMARY KEY (replay_id, session_id)
);

-- What the agents said of files written anew (scry_pipeline::ClosedReading): each new reading of a
-- file, once all of its lines arrived, and the earlier readings it replaces. The replay runner marks
-- a replaced record only while every line of the new reading is stored, so a record that arrives
-- late raises due_count, and the runner looks again until checked_count has reached it. Read and
-- written by the store's own user alone, as the replay tables are.
CREATE TABLE file_readings (
    file_reading_id bigint      GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    tenant_id       uuid        NOT NULL,
    host_id         uuid        NOT NULL,
    reading_id      uuid        NOT NULL,
    closed          jsonb       NOT NULL,
    -- When ClickHouse stored the agent's record, where the next look for new ones starts.
    inserted_at     timestamptz NOT NULL,
    -- Whether every line of the new reading was stored at the last look.
    is_whole        boolean     NOT NULL DEFAULT false,
    due_count       bigint      NOT NULL DEFAULT 1,
    checked_count   bigint      NOT NULL DEFAULT 0 CHECK (checked_count <= due_count),
    UNIQUE (tenant_id, host_id, reading_id)
);
CREATE INDEX file_readings_due ON file_readings (file_reading_id) WHERE checked_count < due_count;

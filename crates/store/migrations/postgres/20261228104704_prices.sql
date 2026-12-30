-- The price catalog: prices, models, aliases and the rules that match a model id to a model. The
-- server seeds them from the catalog built into it. They are install-wide reference data, so they
-- have no row-level security: ClickHouse's dictionaries read them, and no dictionary holds tenant
-- data. A row's id is a UUIDv7, so ids sort in the order rows were added. `tenant_id` is null on an
-- install-wide row, as every row is now; a tenant's override would set it.

-- The price history: append-only, seeded rows beside user rows, each in force from a UTC day. A
-- correction is a new row. Money is integer nano-dollars per million tokens. A service tier or
-- region of '' is a price that names none. A provider prices a whole request at higher rates once
-- its prompt passes a size: `models.long_prompt_above_tokens` holds each model's size, and a row of
-- the `long` prompt tier its rate.
CREATE TABLE prices (
    model             text        NOT NULL,
    bucket            text        NOT NULL CHECK (bucket IN
                          ('input_uncached', 'cache_read', 'cache_write_5m', 'cache_write_1h', 'output')),
    service_tier      text        NOT NULL DEFAULT '',
    speed             text        NOT NULL DEFAULT 'standard' CHECK (speed IN ('standard', 'fast', 'ultrafast')),
    region            text        NOT NULL DEFAULT '',
    effective_from    date        NOT NULL DEFAULT '1970-01-01',
    nano_usd_per_mtok bigint      NOT NULL CHECK (nano_usd_per_mtok >= 0),
    origin            text        NOT NULL CHECK (origin IN ('seed', 'user')),
    created_at        timestamptz NOT NULL DEFAULT now(),
    prompt_tier       text        NOT NULL DEFAULT 'base' CHECK (prompt_tier IN ('base', 'long')),
    price_id          uuid        NOT NULL DEFAULT uuidv7() PRIMARY KEY,
    tenant_id         uuid
);

-- Routing names mapped to models by date, append-only like prices.
CREATE TABLE model_aliases (
    alias          text        NOT NULL,
    model          text        NOT NULL,
    effective_from date        NOT NULL DEFAULT '1970-01-01',
    origin         text        NOT NULL CHECK (origin IN ('seed', 'user')),
    created_at     timestamptz NOT NULL DEFAULT now(),
    alias_id       uuid        NOT NULL DEFAULT uuidv7() PRIMARY KEY,
    tenant_id      uuid
);

-- What a model is, from a UTC day on: its context window, and the prompt size above which its
-- `long` prices apply; null where its provider publishes none. Append-only like prices, a user row
-- winning inside a range.
CREATE TABLE models (
    model                    text        NOT NULL,
    context_window_tokens    bigint      CHECK (context_window_tokens > 0),
    long_prompt_above_tokens bigint      CHECK (long_prompt_above_tokens > 0),
    effective_from           date        NOT NULL DEFAULT '1970-01-01',
    origin                   text        NOT NULL CHECK (origin IN ('seed', 'user')),
    created_at               timestamptz NOT NULL DEFAULT now(),
    model_id                 uuid        NOT NULL DEFAULT uuidv7() PRIMARY KEY,
    tenant_id                uuid
);

-- The catalog's match rules: a model id is priced as the catalog model of its first rule, by
-- position, that matches it. The server replaces the rows from the catalog built into it at each
-- start, and ClickHouse reads them through the dictionary dict_model_rules.
CREATE TABLE model_rules (
    position integer NOT NULL PRIMARY KEY,
    model    text    NOT NULL,
    kind     text    NOT NULL CHECK (kind IN ('equals', 'starts_with', 'contains')),
    pattern  text    NOT NULL
);

-- The price in force over each range of days, per key, which ClickHouse's `dict_prices` reads.
-- A range starts at each effective_from of its key and ends the day before the next one; the
-- last is open (range_last null). In each range a user row wins over a seeded one, so an
-- override holds from its own date on whatever is seeded later, then the latest effective_from,
-- then the latest row. Rows added in one transaction share a `created_at`, so the id breaks the
-- last tie.
CREATE VIEW price_ranges AS
WITH starts AS (
    SELECT DISTINCT model, bucket, service_tier, speed, region, prompt_tier, effective_from AS range_start
    FROM prices WHERE tenant_id IS NULL
), ranges AS (
    SELECT *, lead(range_start) OVER (
        PARTITION BY model, bucket, service_tier, speed, region, prompt_tier ORDER BY range_start
    ) - 1 AS range_last
    FROM starts
)
SELECT r.model, r.bucket, r.service_tier, r.speed, r.region, r.prompt_tier, r.range_start,
       r.range_last, p.nano_usd_per_mtok, p.origin
FROM ranges r
CROSS JOIN LATERAL (
    SELECT nano_usd_per_mtok, origin FROM prices p
    WHERE p.tenant_id IS NULL
      AND (p.model, p.bucket, p.service_tier, p.speed, p.region, p.prompt_tier)
        = (r.model, r.bucket, r.service_tier, r.speed, r.region, r.prompt_tier)
      AND p.effective_from <= r.range_start
    ORDER BY p.origin = 'user' DESC, p.effective_from DESC, p.created_at DESC, p.price_id DESC
    LIMIT 1
) p;

-- The model each alias names over each range of days, as price_ranges builds prices'.
CREATE VIEW model_alias_ranges AS
WITH starts AS (
    SELECT DISTINCT alias, effective_from AS range_start FROM model_aliases WHERE tenant_id IS NULL
), ranges AS (
    SELECT *, lead(range_start) OVER (PARTITION BY alias ORDER BY range_start) - 1 AS range_last
    FROM starts
)
SELECT r.alias, r.range_start, r.range_last, a.model, a.origin
FROM ranges r
CROSS JOIN LATERAL (
    SELECT model, origin FROM model_aliases a
    WHERE a.tenant_id IS NULL AND a.alias = r.alias AND a.effective_from <= r.range_start
    ORDER BY a.origin = 'user' DESC, a.effective_from DESC, a.created_at DESC, a.alias_id DESC
    LIMIT 1
) a;

-- The model row in force over each range of days, as price_ranges builds prices'.
CREATE VIEW model_ranges AS
WITH starts AS (
    SELECT DISTINCT model, effective_from AS range_start FROM models WHERE tenant_id IS NULL
), ranges AS (
    SELECT *, lead(range_start) OVER (PARTITION BY model ORDER BY range_start) - 1 AS range_last
    FROM starts
)
SELECT r.model, r.range_start, r.range_last, m.context_window_tokens, m.long_prompt_above_tokens,
       m.origin
FROM ranges r
CROSS JOIN LATERAL (
    SELECT context_window_tokens, long_prompt_above_tokens, origin FROM models m
    WHERE m.tenant_id IS NULL AND m.model = r.model AND m.effective_from <= r.range_start
    ORDER BY m.origin = 'user' DESC, m.effective_from DESC, m.created_at DESC, m.model_id DESC
    LIMIT 1
) m;

-- A person's price or alias, added and returned in one call: the store runs a feature's query
-- inside a subquery, where a bare INSERT ... RETURNING can't stand.
CREATE FUNCTION add_user_price(
    model text, bucket text, service_tier text, speed text, region text, prompt_tier text,
    effective_from date, nano_usd_per_mtok bigint
) RETURNS SETOF prices LANGUAGE sql AS $$
    INSERT INTO prices (model, bucket, service_tier, speed, region, prompt_tier, effective_from,
                        nano_usd_per_mtok, origin)
    VALUES (model, bucket, service_tier, speed, region, prompt_tier, effective_from,
            nano_usd_per_mtok, 'user')
    RETURNING *
$$;

CREATE FUNCTION add_user_model_alias(alias text, model text, effective_from date)
RETURNS SETOF model_aliases LANGUAGE sql AS $$
    INSERT INTO model_aliases (alias, model, effective_from, origin)
    VALUES (alias, model, effective_from, 'user')
    RETURNING *
$$;

-- Features add to the price history, models and aliases and never edit them; they replace the match
-- rules whole.
DO $$
DECLARE
    feature text := current_setting('scry.feature_role');
BEGIN
    EXECUTE format('GRANT SELECT, INSERT ON prices, model_aliases, models TO %I', feature);
    EXECUTE format('GRANT SELECT, INSERT, UPDATE, DELETE ON model_rules TO %I', feature);
    EXECUTE format('GRANT SELECT ON price_ranges, model_alias_ranges, model_ranges TO %I', feature);
END
$$;

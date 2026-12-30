-- What a model call's price and person are read from. The dictionaries are install-wide reference
-- data that holds no tenant, which both readers read whole. They read the site's own Postgres views
-- as its feature role. The runner fills each ${postgres_*} from the site's config and secrets when
-- it runs the statement, so no host or password sits in this file. A dictionary's structure can't
-- be altered, so a new column takes a DROP and a CREATE.
--
-- Ranges are inclusive UTC days, and a null range_last is the open last range.

-- The price history. A service tier or region of '' is a price that names none.
CREATE DICTIONARY IF NOT EXISTS dict_prices
(
    model             String,
    bucket            String,
    service_tier      String,
    speed             String,
    region            String,
    prompt_tier       String,
    range_start       Date,
    range_last        Nullable(Date),
    nano_usd_per_mtok UInt64,
    origin            String
)
PRIMARY KEY model, bucket, service_tier, speed, region, prompt_tier
SOURCE(POSTGRESQL(
    host '${postgres_host}' port ${postgres_port} user '${postgres_user}'
    password '${postgres_password}' db '${postgres_database}' table 'price_ranges'
))
LAYOUT(COMPLEX_KEY_RANGE_HASHED())
RANGE(MIN range_start MAX range_last)
LIFETIME(MIN 60 MAX 300);

-- The model each alias names over each range of days.
CREATE DICTIONARY IF NOT EXISTS dict_model_aliases
(
    alias       String,
    range_start Date,
    range_last  Nullable(Date),
    model       String,
    origin      String
)
PRIMARY KEY alias
SOURCE(POSTGRESQL(
    host '${postgres_host}' port ${postgres_port} user '${postgres_user}'
    password '${postgres_password}' db '${postgres_database}' table 'model_alias_ranges'
))
LAYOUT(COMPLEX_KEY_RANGE_HASHED())
RANGE(MIN range_start MAX range_last)
LIFETIME(MIN 60 MAX 300);

-- Each model's context window and long-prompt size over each range of days.
CREATE DICTIONARY IF NOT EXISTS dict_models
(
    model                    String,
    range_start              Date,
    range_last               Nullable(Date),
    context_window_tokens    Nullable(UInt64),
    long_prompt_above_tokens Nullable(UInt64),
    origin                   String
)
PRIMARY KEY model
SOURCE(POSTGRESQL(
    host '${postgres_host}' port ${postgres_port} user '${postgres_user}'
    password '${postgres_password}' db '${postgres_database}' table 'model_ranges'
))
LAYOUT(COMPLEX_KEY_RANGE_HASHED())
RANGE(MIN range_start MAX range_last)
LIFETIME(MIN 60 MAX 300);

-- The price catalog's match rules, which the server replaces in Postgres at each start: a model id
-- is priced as the catalog model of its first rule, by position, that matches it.
CREATE DICTIONARY IF NOT EXISTS dict_model_rules
(
    position UInt64,
    model    String,
    kind     String,
    pattern  String
)
PRIMARY KEY position
SOURCE(POSTGRESQL(
    host '${postgres_host}' port ${postgres_port} user '${postgres_user}'
    password '${postgres_password}' db '${postgres_database}' table 'model_rules'
))
LAYOUT(FLAT())
LIFETIME(MIN 60 MAX 300);

-- Each tenant's people mapping, read from Postgres at each query: an identity names a person's id,
-- or none for a shared account. A table, never a dictionary: the readers' row policy binds a table,
-- while dictGet takes any tenant's key. A PostgreSQL-engine table's columns can't be altered to its
-- view's new ones, so a change takes a DROP and a CREATE.
CREATE TABLE IF NOT EXISTS core_people
(
    tenant_id     UUID,
    identity_kind String,
    identity      String,
    person_id     Nullable(UUID),
    is_shared     Bool
)
ENGINE = PostgreSQL(
    '${postgres_host}:${postgres_port}', '${postgres_database}', 'people_all_tenants',
    '${postgres_user}', '${postgres_password}'
);

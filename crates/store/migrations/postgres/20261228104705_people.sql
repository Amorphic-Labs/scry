-- Who a record belongs to. A person is an entity: an id and a display name. Each identity names one
-- person: an email or account a harness's OTel records carry, a scry agent's host, or the
-- `scry.person` a record's sender names (`scry_person`, as `[agent] person` sets it). An account
-- marked shared names no person, so its calls take another identity's.
CREATE TABLE people (
    tenant_id  uuid        NOT NULL,
    person_id  uuid        NOT NULL DEFAULT uuidv7(),
    name       text        NOT NULL CHECK (btrim(name) <> ''),
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, person_id)
);

CREATE TABLE person_identities (
    tenant_id     uuid        NOT NULL,
    identity_kind text        NOT NULL
        CHECK (identity_kind IN ('email', 'host', 'account', 'scry_person')),
    identity      text        NOT NULL,
    person_id     uuid,
    updated_at    timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, identity_kind, identity),
    FOREIGN KEY (tenant_id, person_id) REFERENCES people ON DELETE CASCADE,
    -- Only an account can be shared, and a shared account is one that names no person.
    CHECK (person_id IS NOT NULL OR identity_kind = 'account')
);

ALTER TABLE people ENABLE ROW LEVEL SECURITY;
CREATE POLICY tenant ON people USING (tenant_id = current_setting('scry.tenant')::uuid);
ALTER TABLE person_identities ENABLE ROW LEVEL SECURITY;
CREATE POLICY tenant ON person_identities
    USING (tenant_id = current_setting('scry.tenant')::uuid);

-- What ClickHouse's core_people reads. A view runs as its owner, the store's user, whom
-- row-level security doesn't bind, so the view filters on the tenant itself: a feature's
-- transaction, which always sets scry.tenant, sees only its tenant's rows, while ClickHouse's
-- connection, which sets none, sees every tenant's, and its readers' row policy keeps each to
-- its own.
CREATE VIEW people_all_tenants AS
SELECT tenant_id, identity_kind, identity, person_id, person_id IS NULL AS is_shared
FROM person_identities
WHERE nullif(current_setting('scry.tenant', true), '') IS NULL
   OR tenant_id = nullif(current_setting('scry.tenant', true), '')::uuid;

DO $$
DECLARE
    feature text := current_setting('scry.feature_role');
BEGIN
    EXECUTE format('GRANT SELECT, INSERT, UPDATE, DELETE ON people, person_identities TO %I', feature);
    EXECUTE format('GRANT SELECT ON people_all_tenants TO %I', feature);
END
$$;

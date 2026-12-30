-- The tenants, their settings and the install's id. sqlx keeps its own `_sqlx_migrations`.
--
-- The store's own user owns every table of these files and bypasses row-level security. Features
-- reach them only as the site's feature role, which owns nothing: on each tenant-scoped table a
-- policy shows and accepts only the rows of the tenant its transaction sets in `scry.tenant`, and
-- a transaction that sets none fails. The runner creates the role before these files run and names
-- it in `scry.feature_role`, since roles are cluster-wide and each site has its own.

-- The data owners. A self-hosted install has one row.
CREATE TABLE tenants (
    tenant_id  uuid PRIMARY KEY,
    created_at timestamptz NOT NULL DEFAULT now()
);

-- User settings, one JSON value per key (the Codex credit price among them).
CREATE TABLE settings (
    tenant_id  uuid        NOT NULL,
    key        text        NOT NULL,
    value      jsonb       NOT NULL,
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, key)
);

ALTER TABLE settings ENABLE ROW LEVEL SECURITY;
CREATE POLICY tenant ON settings USING (tenant_id = current_setting('scry.tenant')::uuid);

-- The install's id, one row, which ClickHouse's `install` holds too: `scry up` refuses to start
-- when the two stores hold different ids, as when one was lost or restored alone. The key holds
-- only `true`, so a second id conflicts with the first. No reader or feature role is granted it.
CREATE TABLE install (
    is_the_row boolean PRIMARY KEY DEFAULT true CHECK (is_the_row),
    install_id uuid NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now()
);

DO $$
BEGIN
    EXECUTE format('GRANT SELECT, INSERT, UPDATE, DELETE ON settings TO %I',
                   current_setting('scry.feature_role'));
END
$$;

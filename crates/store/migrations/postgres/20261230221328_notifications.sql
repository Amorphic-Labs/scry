-- Messages to an address a person sets, such as an ntfy topic or a Slack webhook: an alert fired or
-- resolved, or a session waits for an answer.

-- Where a tenant's messages go. No row, no messages. `address` is a secret, since whoever has it can
-- post to it, so nothing but a send reads it. `app_url` is the origin of the page it was saved from,
-- which a message links to; null when that page's host is none the API answers. `saved_at` is when
-- the address was saved: nothing that happened before it is sent. The last attempt to send, a test's
-- included, is at `last_attempted_at`, with why it failed in `last_error`, null when it arrived.
CREATE TABLE notification_settings (
    tenant_id         uuid        NOT NULL,
    destination_id    uuid        NOT NULL DEFAULT gen_random_uuid(),
    name              text        NOT NULL,
    address           text        NOT NULL,
    format            text        NOT NULL CHECK (format IN ('ntfy', 'slack', 'discord', 'json')),
    alerts            text        NOT NULL CHECK (alerts IN ('none', 'critical', 'all')),
    sends_waits       boolean     NOT NULL,
    wait_seconds      integer     NOT NULL CHECK (wait_seconds BETWEEN 0 AND 86400),
    include_question  boolean     NOT NULL,
    app_url           text,
    saved_at          timestamptz NOT NULL,
    last_attempted_at timestamptz,
    last_error        text,
    waits_since       timestamptz NOT NULL,
    alerts_since      timestamptz NOT NULL,
    warnings_since    timestamptz NOT NULL,
    PRIMARY KEY (tenant_id, destination_id),
    CHECK (last_error IS NULL OR last_attempted_at IS NOT NULL)
);

-- Each message, stored before it is sent, so a restart neither loses one nor repeats one that was
-- delivered. `event_id` is the alert's id or the wait's, so one event makes one message. A server
-- claims a message by moving `next_attempt_at` on from the value it read, so of two that read the
-- same one, one sends it. `message` holds names and numbers only. A message about one session names
-- it in `session_id`, so a purge of the session deletes the message.
CREATE TABLE notifications (
    tenant_id       uuid        NOT NULL,
    destination_id  uuid        NOT NULL,
    kind            text        NOT NULL CHECK (kind IN ('alert_fired', 'escalated', 'alert_resolved', 'wait', 'clear')),
    event_id        uuid        NOT NULL,
    session_id      bytea       CHECK (octet_length(session_id) = 16),
    message         jsonb       NOT NULL CHECK (jsonb_typeof(message) = 'object'),
    created_at      timestamptz NOT NULL,
    next_attempt_at timestamptz NOT NULL,
    attempt_count   integer     NOT NULL DEFAULT 0,
    delivered_at    timestamptz,
    stopped_at      timestamptz,
    snoozed_until   timestamptz,
    monitor_id      uuid,
    definition_at   timestamptz,
    PRIMARY KEY (tenant_id, destination_id, event_id, kind),
    FOREIGN KEY (tenant_id, destination_id) REFERENCES notification_settings ON DELETE CASCADE
);

-- A page refreshes its lease while visible and focused. Separate tabs can name the same session.
CREATE TABLE notification_pages (
    tenant_id uuid NOT NULL,
    tab_id uuid NOT NULL,
    session_id bytea CHECK (octet_length(session_id) = 16),
    revision bigint NOT NULL,
    expires_at timestamptz NOT NULL,
    PRIMARY KEY (tenant_id, tab_id)
);

ALTER TABLE notification_pages ENABLE ROW LEVEL SECURITY;
CREATE POLICY tenant ON notification_pages USING (tenant_id = current_setting('scry.tenant')::uuid);

-- Each table shows and accepts only the transaction's tenant.
ALTER TABLE notification_settings ENABLE ROW LEVEL SECURITY;
CREATE POLICY tenant ON notification_settings
    USING (tenant_id = current_setting('scry.tenant')::uuid);
ALTER TABLE notifications ENABLE ROW LEVEL SECURITY;
CREATE POLICY tenant ON notifications USING (tenant_id = current_setting('scry.tenant')::uuid);

-- A live snapshot can still list a session during and after its purge. Give the feature role
-- only the cutoff it needs, for its own tenant, without access to the audit tables.
CREATE VIEW notification_purges WITH (security_barrier = true) AS
    SELECT p.session_id, r.ended_at FROM purges p JOIN replays r USING (replay_id)
    WHERE p.tenant_id = current_setting('scry.tenant')::uuid AND p.session_id IS NOT NULL;

DO $$
BEGIN
    EXECUTE format('GRANT SELECT ON notification_purges TO %I', current_setting('scry.feature_role'));
    EXECUTE format('GRANT SELECT, INSERT, UPDATE, DELETE ON notification_settings, notifications, notification_pages TO %I',
                   current_setting('scry.feature_role'));
END
$$;

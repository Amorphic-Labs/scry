-- A server can finish another server's scan, replay or settle pass. A gap in the
-- revisions a counter joined locally tells it to reread the stored lists.
ALTER TABLE tenants ADD COLUMN usage_revision bigint NOT NULL DEFAULT 0;

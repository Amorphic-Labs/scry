-- A deleted session whose usage stays in the totals has no call row left to store its lines from,
-- so each of its lines says that its deletion kept it, and the session's next batch carries it on.
ALTER TABLE core_llm_call_line ADD COLUMN IF NOT EXISTS is_kept Bool DEFAULT false AFTER attempts;

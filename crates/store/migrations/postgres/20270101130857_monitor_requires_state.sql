-- The requirement belongs to the built-in definition. Derive it on both existing
-- rows and future tenant seeds, independently of edits to the name or thresholds.
ALTER TABLE monitors ADD COLUMN requires_state text GENERATED ALWAYS AS (
    CASE WHEN is_builtin AND monitor_id = '00000000-0000-4000-8000-00000000001a'
         THEN 'working' END
) STORED;

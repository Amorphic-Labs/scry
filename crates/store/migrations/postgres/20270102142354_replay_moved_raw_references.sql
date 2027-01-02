-- Deleting a session could move the raw records stored beside its own, so a row built before then
-- can name another record, or none. Without recorded normalizer versions the next start replays
-- every stream once, which builds those rows again.
DELETE FROM normalizer_versions
WHERE EXISTS (SELECT FROM purges WHERE session_id IS NOT NULL);

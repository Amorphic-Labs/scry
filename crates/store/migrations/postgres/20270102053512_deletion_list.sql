-- What the install's list of deleted sessions held after its newest change, as JSON. The list is a
-- file outside the stores, so the two are never lost together: a start whose list doesn't grow out of
-- this one lost deletions, and asks before it reads old sessions again. Null until a start wrote it.
ALTER TABLE install ADD COLUMN deletion_list jsonb;

-- One raw reply can contribute to both its requester and a different holder.
-- A null session still identifies just one block reader for this owner.
ALTER TABLE purge_readers
    DROP CONSTRAINT purge_readers_pkey,
    ADD UNIQUE NULLS NOT DISTINCT (replay_id, raw_table, block, block_offset, owner, session_id);

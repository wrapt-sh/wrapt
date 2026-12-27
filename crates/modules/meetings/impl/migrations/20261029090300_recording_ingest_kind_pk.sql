-- recording_ingest_kind_pk: the ledger is keyed by (recording, generation, kind), so one
-- generation owes both its raw file and its package to cleanup (CC3 review M7). The unique index
-- was built concurrently by the previous migration.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- squawk-ignore ban-drop-constraint
ALTER TABLE meetings.recording_ingest DROP CONSTRAINT recording_ingest_pkey;
ALTER TABLE meetings.recording_ingest
    ADD CONSTRAINT recording_ingest_pkey PRIMARY KEY USING INDEX recording_ingest_kind_key;

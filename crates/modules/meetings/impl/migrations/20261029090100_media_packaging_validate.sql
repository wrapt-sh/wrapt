-- media_packaging_validate: validates the checks added NOT VALID by media_packaging.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE meetings.recording VALIDATE CONSTRAINT recording_package_state_check;
ALTER TABLE meetings.recording_ingest VALIDATE CONSTRAINT recording_ingest_kind_check;

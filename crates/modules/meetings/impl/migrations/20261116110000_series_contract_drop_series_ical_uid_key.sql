-- series_contract_drop_series_ical_uid_key: contract step of ADR-0112 (PJ8c drop). The per-project unique index series_project_ical_uid_key now
-- covers what series_ical_uid_key covered across the whole workspace, so the global constraint goes. The writer names (project_id, ical_uid) since PJ8c writers.
-- Qualify every object with the crate's schema (meetings.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '120s';

-- squawk-ignore ban-drop-constraint
ALTER TABLE meetings.series DROP CONSTRAINT IF EXISTS series_ical_uid_key;

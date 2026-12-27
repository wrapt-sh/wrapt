-- activity_purged: the entities whose activity entries were deleted because the entity was hard-deleted
-- (ADR-0006 "Activity"). The activity consumer checks it before it writes an entry, so a parked event
-- replayed after the purge does not bring the entries back. One small row per purged entity, and no
-- personal data. Additive; the previous binary (N-1) never reads it (ADR-0003).
-- Qualify every object with the crate's schema (events.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE events.activity_purged (
    entity_id uuid PRIMARY KEY,
    purged_at timestamptz NOT NULL DEFAULT now()
);

-- create_settings: runtime values and gates with persistent versions (KR11, D2).
-- Qualify every object with the crate's schema (settings.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- Timestamps come from the injected clock. SQL NULL in value resets a key to its
-- registered default while retaining its version and audit metadata.
CREATE TABLE settings.value (
    key text PRIMARY KEY CHECK (key ~ '^[a-z][a-z0-9_]*(\.[a-z][a-z0-9_]*)+$' AND length(key) <= 100),
    value jsonb NULL,
    version bigint NOT NULL CHECK (version >= 1),
    updated_by jsonb NULL,
    updated_at timestamptz NOT NULL
);

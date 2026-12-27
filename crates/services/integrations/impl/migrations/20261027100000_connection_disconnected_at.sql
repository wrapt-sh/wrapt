-- connection_disconnected_at: when the person last disconnected a connection (ADR-0015, SV3b PR review M2).
-- A disconnect must win over an OAuth callback that was in flight when it committed, even when a
-- newer flow reconnected the row first, so the time is kept apart from the status.
-- Qualify every object with the crate's schema (integrations.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- NULL: never disconnected. Set by the disconnect, never cleared.
ALTER TABLE integrations.connection ADD COLUMN disconnected_at timestamptz;

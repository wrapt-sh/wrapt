-- agent_catalog: the models each agent's own CLI lists on this computer (ADR-0118).
-- Expand only (ADR-0003):
-- one new table, nothing existing changes.
--
-- threads.agent_catalog keeps one row per place and agent. `place` is `host` today: the live
-- listing of the agent CLIs on the computer the server runs on, for threads on the host runner.
-- The thread image's catalog is the committed pinned file, not a row; `place` leaves room for a
-- per-runner image listing later (follow-up F1).
--   models         the normalised list, listed models first; a model a later listing dropped
--                  stays with `retired_at` (at most 300 retired entries, the oldest dropped)
--   default_model  the agent's own default (null when it reports none, as OpenCode)
--   version        the CLI version that listed them
--   listed_at      the last successful listing; null until one succeeds
--   attempted_at   the last attempt, successful or not
--   error_code     the last attempt's failure (`cli_not_found`, `failed`); null after a success
--   error          one line about it, at most 300 characters; null after a success
-- A failure never erases the last good list. No person reference, no secret, no row content.
--
-- Down path: the previous release (N-1) ignores the table, so rolling back needs no data change.
-- To remove it after a rollback: DROP TABLE threads.agent_catalog.
-- Qualify every object with the crate's schema (threads.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE threads.agent_catalog (
    place text NOT NULL CHECK (place IN ('host')),
    agent text NOT NULL CHECK (agent IN ('claude', 'codex', 'opencode')),
    models jsonb NOT NULL DEFAULT '[]',
    default_model text CHECK (char_length(default_model) BETWEEN 1 AND 200),
    version text CHECK (char_length(version) BETWEEN 1 AND 100),
    listed_at timestamptz,
    attempted_at timestamptz,
    error_code text CHECK (error_code IN ('cli_not_found', 'failed')),
    error text CHECK (char_length(error) <= 300),
    PRIMARY KEY (place, agent)
);

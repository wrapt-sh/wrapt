-- runner_profiles: OS4b (ADR-0117 section 5). Expand only (ADR-0003).
--
-- * threads.sandbox.runner: the profile a sandbox is pinned to for life. `NOT NULL DEFAULT
--   'default'` is metadata only on PostgreSQL 17 and is the backfill: every existing sandbox keeps
--   its machine, workspace and snapshot references and gets `default`.
-- * threads.thread.requested_runner: the profile a person named at creation (nullable).
-- * threads.runner_profile: the registry. `config` is non-secret; `secret_refs` holds controller-
--   local reference names, never values (ADR-0018). `allowed_for.users` and `acknowledged_by` are
--   person references (ADR-0019, registered in the privacy handler).
-- * threads.runner_lease: one owning control plane per profile, with a fencing epoch. `fenced`
--   is set once a fenced (new-style) owner has held the profile and never reset.
-- * threads.project_setting: the per-project default runner.
--
-- An installation that already has sandboxes gets the implicit profile `default` (enabled), so a
-- thread can still start before its control plane has announced; the first announce fills in the
-- kind, capabilities and backend identity.
--
-- Down path: the previous release (N-1) ignores the new column and tables, so rolling back needs
-- no data change. To remove them after a rollback: DROP TABLE threads.project_setting,
-- threads.runner_lease, threads.runner_profile; ALTER TABLE threads.thread DROP COLUMN
-- requested_runner; ALTER TABLE threads.sandbox DROP COLUMN runner. (The column is normally left.)
-- Qualify every object with the crate's schema (threads.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE threads.sandbox ADD COLUMN runner text NOT NULL DEFAULT 'default';
ALTER TABLE threads.thread ADD COLUMN requested_runner text;

CREATE TABLE threads.runner_profile (
    name text PRIMARY KEY CHECK (name ~ '^[a-z][a-z0-9-]{0,39}$'),
    kind text NOT NULL,
    config jsonb NOT NULL DEFAULT '{}',
    secret_refs jsonb NOT NULL DEFAULT '{}',
    capabilities jsonb NOT NULL DEFAULT '{}',
    backend_identity text,
    enabled boolean NOT NULL DEFAULT false,
    implicit boolean NOT NULL DEFAULT false,
    allowed_for jsonb NOT NULL DEFAULT '{"mode":"everyone","users":[]}',
    cross_thread text NOT NULL DEFAULT 'isolated' CHECK (cross_thread IN ('shared', 'isolated')),
    acknowledgement_missing boolean NOT NULL DEFAULT false,
    acknowledged_at timestamptz,
    acknowledged_by uuid,
    version bigint NOT NULL DEFAULT 1 CHECK (version >= 1),
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    updated_by uuid
);

CREATE TABLE threads.runner_lease (
    profile text PRIMARY KEY,
    owner_id text NOT NULL,
    epoch bigint NOT NULL CHECK (epoch >= 1),
    fenced boolean NOT NULL DEFAULT false,
    expires_at timestamptz NOT NULL,
    renewed_at timestamptz NOT NULL
);

CREATE TABLE threads.project_setting (
    platform_project_id uuid PRIMARY KEY,
    default_runner text,
    version bigint NOT NULL DEFAULT 1 CHECK (version >= 1),
    updated_at timestamptz NOT NULL DEFAULT now(),
    updated_by uuid REFERENCES identity."user" (id)
);

INSERT INTO threads.runner_profile (name, kind, enabled, implicit)
SELECT 'default', 'unannounced', true, true
WHERE EXISTS (SELECT 1 FROM threads.sandbox);

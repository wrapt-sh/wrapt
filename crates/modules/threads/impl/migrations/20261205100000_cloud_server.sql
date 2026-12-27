-- cloud_server: OV4d (ADR-0125 section 3, plan 2026-12-03-ov4d-cloud-runners D4, D7). Expand only
-- (ADR-0003).
--
-- * threads.cloud_server: a server Wrapt created (DigitalOcean by API) or opened a quick-create
--   link for (AWS), from the request until it is destroyed or released. The row exists before the
--   provider is called, so a lost answer never leaves a paid server untracked: the reconcile job
--   finds it again by `tag`. `token_id` names the one-time pairing token the server's user data
--   carries; its claim links the server to its machine. `connection_id` and `connection_scope`
--   name the cloud account used (DigitalOcean): the reconcile job acts with that connection only.
--   The unique partial index `cloud_server_live_name` reserves the profile name while the row is
--   `requested`, `creating` or `running`.
-- * threads.cloud_server_member: the profiles a server serves (monotonic: a member is never
--   removed). Filled by the destroy work; created here so the table ships with the server row.
--
-- `created_by`, `destroy_requested_by` and `destroyed_by` are person references registered in the
-- threads privacy handler (ADR-0019).
--
-- The statements are idempotent, so the file can be run again.
--
-- Down path: the previous release (N-1) ignores both tables, so rolling back needs no data
-- change. To remove them after a rollback: DROP TABLE threads.cloud_server_member,
-- threads.cloud_server.
-- Qualify every object with the crate's schema (threads.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE IF NOT EXISTS threads.cloud_server (
    id uuid PRIMARY KEY,
    provider text NOT NULL CHECK (provider IN ('digitalocean', 'aws')),
    name text NOT NULL,
    region text NOT NULL,
    -- The size slug (DigitalOcean) or the instance type (AWS).
    size text NOT NULL,
    price_hourly double precision,
    state text NOT NULL CHECK (state IN
        ('requested', 'creating', 'running', 'gone', 'failed', 'destroying', 'destroyed', 'released')),
    provider_ref text,
    public_ipv4 text,
    error text,
    connection_id uuid,
    connection_scope text CHECK (connection_scope IN ('org', 'user')),
    token_id uuid,
    tag text NOT NULL,
    -- NULL once the person is erased (ADR-0019).
    created_by uuid,
    created_at timestamptz NOT NULL,
    destroy_requested_by uuid,
    destroyed_by uuid,
    destroyed_at timestamptz,
    updated_at timestamptz NOT NULL,
    last_checked_at timestamptz
);

CREATE UNIQUE INDEX IF NOT EXISTS cloud_server_live_name
    ON threads.cloud_server (name) WHERE state IN ('requested', 'creating', 'running');

CREATE INDEX IF NOT EXISTS cloud_server_state ON threads.cloud_server (state, created_at);

COMMENT ON TABLE threads.cloud_server IS
    'A server Wrapt created at a cloud provider (OV4d); the row reserves the runner profile name while live';

CREATE TABLE IF NOT EXISTS threads.cloud_server_member (
    server_id uuid NOT NULL REFERENCES threads.cloud_server (id),
    profile text NOT NULL,
    fingerprint text NOT NULL,
    backend_identity text NOT NULL,
    added_at timestamptz NOT NULL,
    PRIMARY KEY (server_id, profile)
);

COMMENT ON TABLE threads.cloud_server_member IS
    'The runner profiles a cloud server serves; members are never removed (OV4d)';

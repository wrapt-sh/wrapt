-- move_servers: servers a move creates to run Wrapt itself (OV4g, ADR-0125 section 5, plan D3).
-- Expand only (ADR-0003): one new table and two nullable columns on the attempt.
--
-- * relocation.server: a server Wrapt created (DigitalOcean by API), opened a quick-create link
--   for (AWS), or gave a Helm line or an install command for (Kubernetes, an own server), from the
--   request until the move connected it, it was destroyed or released. The row exists before the
--   provider is called, so a lost answer never leaves a paid server untracked: the reconcile job
--   finds it again by `tag`. `token_sealed` and `token_nonce` hold the setup code T sealed under
--   the seal key; they are set to NULL once the row is `connected`, destroyed, released or failed
--   (only the hash of T ever left this database). `connection_id` and `connection_scope` name the
--   cloud account used (DigitalOcean): the reconcile job acts with that connection only.
--   `created_by` is a person reference registered in the relocation privacy entry (ADR-0019).
-- * relocation.attempt.via: how the move reaches the target (`https` when NULL; `home_network` for
--   a target whose certificate has no public chain; `reverse` for the way back).
-- * relocation.attempt.server_id: the server row the attempt's target came from.
--
-- Down path: the previous release (N-1) ignores the table and the columns, so rolling back needs
-- no data change. To remove them after a rollback: ALTER TABLE relocation.attempt DROP COLUMN via,
-- DROP COLUMN server_id; DROP TABLE relocation.server.
-- Qualify every object with the crate's schema (relocation.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE IF NOT EXISTS relocation.server (
    id uuid PRIMARY KEY,                                  -- UUIDv7
    provider text NOT NULL CHECK (provider IN ('digitalocean', 'aws', 'kubernetes', 'own')),
    name text NOT NULL,
    region text,
    size text,
    price_hourly double precision,
    address text NOT NULL,                                -- the app origin (https://<host>)
    files_address text NOT NULL,                          -- the files origin
    address_kind text NOT NULL CHECK (address_kind IN ('domain', 'home_network')),
    state text NOT NULL CHECK (state IN
        ('requested', 'creating', 'installing', 'waiting_dns', 'waiting_tls', 'answering',
         'connected', 'failed', 'gone', 'destroying', 'destroyed', 'released')),
    provider_ref text,
    public_ipv4 text,
    connection_id uuid,
    connection_scope text CHECK (connection_scope IN ('org', 'user')),
    token_sealed bytea,
    token_nonce bytea,
    code_expires_at timestamptz NOT NULL,
    tag text NOT NULL,
    error text,
    -- NULL once the person is erased (ADR-0019).
    created_by uuid,
    created_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL,
    last_checked_at timestamptz,
    attempt_id uuid,
    CHECK ((token_sealed IS NULL) = (token_nonce IS NULL))
);

-- One live server per name; a failed, gone, destroyed or released row frees the name.
CREATE UNIQUE INDEX IF NOT EXISTS server_live_name
    ON relocation.server (name)
    WHERE state NOT IN ('failed', 'gone', 'destroyed', 'released');

CREATE INDEX IF NOT EXISTS server_state ON relocation.server (state, created_at);

COMMENT ON TABLE relocation.server IS
    'A server a move creates to run Wrapt (OV4g); the row reserves the name while live';

ALTER TABLE relocation.attempt ADD COLUMN IF NOT EXISTS via text
    CHECK (via IN ('https', 'home_network', 'reverse'));
ALTER TABLE relocation.attempt ADD COLUMN IF NOT EXISTS server_id uuid;

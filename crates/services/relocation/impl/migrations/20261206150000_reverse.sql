-- reverse: the way back, a Wrapt on a server moving to a computer (OV4g, ADR-0125 section 5,
-- plan D8). A computer has no address a server can reach, so the computer opens the connection.
-- Expand only (ADR-0003): two new tables and two nullable columns on the receive.
--
-- * relocation.reverse_wait: the source side. `target:await` stores the rendezvous (only its
--   SHA-256, the rendezvous itself is never kept) and the setup key K sealed under the seal key;
--   the wait lives 15 minutes and its first dial claims it once. After the claim the row stays
--   `attached` so every later dial of the move (an upload resumed, the commit after the switch)
--   is matched until the move is settled, cancelled or its fallback is deleted.
-- * relocation.reverse_dial: the computer side. The address of the server and the rendezvous it
--   dials with, kept so a restart (the fenced process, the committed normal process) goes on
--   dialing until the commit is settled. The rendezvous is derived from the setup code and is
--   useless without a server that holds the same code.
-- * relocation.receive.via: how the receive's source reached this server (`reverse` for the way
--   back); relocation.receive.settled_at: the source confirmed that it recorded the commit's
--   acknowledgement, so the computer stops dialing.
--
-- Down path: the previous release (N-1) ignores the tables and the columns. To remove them after
-- a rollback: ALTER TABLE relocation.receive DROP COLUMN via, DROP COLUMN settled_at; DROP TABLE
-- relocation.reverse_dial; DROP TABLE relocation.reverse_wait.
-- Qualify every object with the crate's schema (relocation.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE IF NOT EXISTS relocation.reverse_wait (
    id uuid PRIMARY KEY,                                  -- UUIDv7
    rendezvous_hash bytea NOT NULL,                       -- SHA-256 of the rendezvous
    key_sealed bytea NOT NULL,                            -- the setup key K, sealed
    key_nonce bytea NOT NULL,
    state text NOT NULL CHECK (state IN ('waiting', 'claiming', 'attached', 'failed', 'closed')),
    -- A person reference registered in the relocation privacy entry (ADR-0019); NULL once erased.
    created_by uuid,
    attempt_id uuid,
    last_error text,
    created_at timestamptz NOT NULL,
    expires_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL
);

CREATE UNIQUE INDEX IF NOT EXISTS reverse_wait_rendezvous
    ON relocation.reverse_wait (rendezvous_hash);

COMMENT ON TABLE relocation.reverse_wait IS
    'A server waiting for a computer to dial it for a move (OV4g); the rendezvous is stored hashed';

CREATE TABLE IF NOT EXISTS relocation.reverse_dial (
    id uuid PRIMARY KEY,
    source_address text NOT NULL,                         -- the server's origin
    rendezvous bytea NOT NULL,
    state text NOT NULL CHECK (state IN ('dialing', 'connected', 'stopped')),
    last_error text,
    started_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL,
    stopped_at timestamptz
);

-- One dialer at a time.
CREATE UNIQUE INDEX IF NOT EXISTS reverse_dial_one_active
    ON relocation.reverse_dial ((true)) WHERE state <> 'stopped';

COMMENT ON TABLE relocation.reverse_dial IS
    'The server a computer dials to receive a move (OV4g); one active row at most';

ALTER TABLE relocation.receive ADD COLUMN IF NOT EXISTS via text
    CHECK (via IN ('https', 'home_network', 'reverse'));
ALTER TABLE relocation.receive ADD COLUMN IF NOT EXISTS settled_at timestamptz;

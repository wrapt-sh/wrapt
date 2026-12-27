-- create_relocation: the move's own state (OV4f, plan 2026-12-02-ov4f-move-bundle D1 to D13).
-- The instance mode, the processes that serve, the source attempt and its step log, the target
-- receive, the imported keys, the one-time links, the provider tests and the thread decisions.
-- Rules: nothing secret is ever stored in clear (every secret column is a sealed ciphertext with
-- its own nonce, D9); no foreign key leaves this schema (people and threads are plain ids); this
-- schema is never part of a dump (D5), so a restore leaves it alone.
-- Qualify every object with the crate's schema (relocation.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- The instance mode: one row, `singleton` is always true.
CREATE TABLE relocation.instance (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    mode text NOT NULL DEFAULT 'normal' CHECK (mode IN ('normal', 'moving', 'moved', 'receiving')),
    moved_to text,                                        -- the target's origin, once moved
    cutover_at timestamptz,
    fallback_delete_at timestamptz,                       -- cutover + 30 days, or the cutover itself
    commit_acked_at timestamptz,                          -- the target acknowledged the commit
    fallback_deleted_at timestamptz,
    imported_keys_active boolean NOT NULL DEFAULT false,  -- the key overlay applies at every start
    updated_at timestamptz NOT NULL DEFAULT now(),
    CHECK (mode <> 'moved' OR (moved_to IS NOT NULL AND cutover_at IS NOT NULL))
);
INSERT INTO relocation.instance (singleton) VALUES (true);

-- Every process that serves or works (D2 step 5): heartbeat and quiescence for the drain.
CREATE TABLE relocation.process (
    process_id uuid PRIMARY KEY,
    kind text NOT NULL CHECK (kind IN ('server', 'worker', 'server_with_worker')),
    started_at timestamptz NOT NULL,
    heartbeat_at timestamptz NOT NULL,
    mode_seen text CHECK (mode_seen IN ('normal', 'moving', 'moved', 'receiving')),
    quiet_at timestamptz,
    closed_seen boolean NOT NULL DEFAULT false            -- saw the internal admission closed (M2)
);

-- The source attempt (D1). At most one is open: see attempt_one_open below.
CREATE TABLE relocation.attempt (
    id uuid PRIMARY KEY,                                  -- UUIDv7
    state text NOT NULL CHECK (state IN ('draft', 'freezing', 'exporting', 'uploading', 'restoring', 'ready', 'failed', 'moved', 'cancelled')),
    failed_step text CHECK (failed_step IN ('freezing', 'exporting', 'uploading', 'restoring', 'verifying')),
    failure_reason text,
    failure_detail text,                                  -- redacted, at most 2 KiB
    cancel_requested boolean NOT NULL DEFAULT false,
    internal_closed_at timestamptz,                       -- the freeze closed internal admission (M2)
    started_by uuid,                                      -- the admin, a plain id
    target_address text,                                  -- what the admin pasted, without the code
    target_origin text,                                   -- pinned from the authenticated hello
    target_release text,
    target_receive_id uuid,
    session_keys_sealed bytea,                            -- D9: sealed, never clear
    session_keys_nonce bytea,
    write_seq bigint NOT NULL DEFAULT 0,                  -- the number of the last write acknowledged
    pending_write_seq bigint,                             -- the write sent and not yet acknowledged (M2)
    pending_write_hash bytea,
    bundle_id uuid,
    -- A bundle has at most 1,000,000 parts (MAX_PARTS); the Rust type is i32.
    -- squawk-ignore prefer-bigint-over-int
    bundle_part_count integer,
    bundle_manifest_hash bytea,
    dk_sealed bytea,                                      -- the data key, kept for the fallback
    dk_nonce bytea,
    queues_paused_before text[] NOT NULL DEFAULT '{}',    -- Cancel resumes only what the move paused
    queues_paused_by_move text[] NOT NULL DEFAULT '{}',
    keep_fallback boolean NOT NULL DEFAULT true,
    target_release_pending boolean NOT NULL DEFAULT false,
    ready_mac bytea,
    created_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL,
    started_at timestamptz,
    ready_at timestamptz,
    finished_at timestamptz,
    version bigint NOT NULL DEFAULT 1,                    -- optimistic concurrency
    CHECK ((session_keys_sealed IS NULL) = (session_keys_nonce IS NULL)),
    CHECK ((dk_sealed IS NULL) = (dk_nonce IS NULL)),
    CHECK (state <> 'failed' OR failed_step IS NOT NULL)
);
-- At most one attempt is not over (a draft counts).
CREATE UNIQUE INDEX attempt_one_open ON relocation.attempt ((true))
    WHERE state NOT IN ('moved', 'cancelled');

-- The step log of an attempt: survives the cutover, unlike audit rows written after the snapshot.
CREATE TABLE relocation.attempt_event (
    id uuid PRIMARY KEY,
    attempt_id uuid NOT NULL REFERENCES relocation.attempt (id) ON DELETE CASCADE,
    at timestamptz NOT NULL,
    step text NOT NULL,
    kind text NOT NULL,                                   -- started, finished, failed, retried, cancelled, ...
    detail jsonb NOT NULL DEFAULT '{}'                    -- ids, counts and reason codes only
);
CREATE INDEX attempt_event_attempt_idx ON relocation.attempt_event (attempt_id, at);

-- The target receive (D1, D3). At most one is open: see receive_one_open below. The last write
-- (M2) is recorded in the same transaction as its effect.
CREATE TABLE relocation.receive (
    id uuid PRIMARY KEY,
    state text NOT NULL CHECK (state IN ('claimed', 'receiving', 'restoring', 'verifying', 'ready', 'committed', 'failed', 'released', 'aborted')),
    source_origin text NOT NULL,
    source_release text NOT NULL,
    session_keys_sealed bytea NOT NULL,
    session_keys_nonce bytea NOT NULL,
    transcript_hash bytea NOT NULL,
    last_write_seq bigint NOT NULL DEFAULT 0,
    last_write_hash bytea,
    -- An HTTP status code; the Rust type is i32.
    -- squawk-ignore prefer-bigint-over-int
    last_write_status integer,
    last_write_response bytea,                            -- an answer body: public or already encrypted
    bundle_id uuid,
    -- A bundle has at most 1,000,000 parts (MAX_PARTS); the Rust type is i32.
    -- squawk-ignore prefer-bigint-over-int
    bundle_part_count integer,
    -- A bundle has at most 1,000,000 parts (MAX_PARTS); the Rust type is i32.
    -- squawk-ignore prefer-bigint-over-int
    parts_received integer NOT NULL DEFAULT 0,
    wrapped_dk_sealed bytea,                              -- D9: sealed, never clear
    wrapped_dk_nonce bytea,
    manifest_hash bytea,
    ready_mac bytea,
    failed_step text CHECK (failed_step IN ('freezing', 'exporting', 'uploading', 'restoring', 'verifying')),
    failure_reason text,
    failure_detail text,                                  -- redacted, at most 2 KiB
    claimed_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL,
    committed_at timestamptz,
    version bigint NOT NULL DEFAULT 1,
    CHECK ((wrapped_dk_sealed IS NULL) = (wrapped_dk_nonce IS NULL)),
    CHECK (state <> 'failed' OR failed_step IS NOT NULL)
);
CREATE UNIQUE INDEX receive_one_open ON relocation.receive ((true))
    WHERE state NOT IN ('committed', 'released', 'aborted');

-- The keys the moved instance runs with (D9 overlay): sealed under the seal key.
CREATE TABLE relocation.key (
    name text PRIMARY KEY,                                -- the registry name, D5
    value_sealed bytea NOT NULL,
    value_nonce bytea NOT NULL,
    receive_id uuid NOT NULL,
    created_at timestamptz NOT NULL
);

-- One-time links (D7): issued by the target, fetched and shown by the source. Sealed plaintext.
CREATE TABLE relocation.link (
    id uuid PRIMARY KEY,
    attempt_id uuid REFERENCES relocation.attempt (id) ON DELETE CASCADE,  -- the source's copy
    receive_id uuid REFERENCES relocation.receive (id) ON DELETE CASCADE,  -- the target's copy
    user_id uuid NOT NULL,                                -- a plain id
    link_sealed bytea NOT NULL,
    link_nonce bytea NOT NULL,
    issued_at timestamptz NOT NULL,
    expires_at timestamptz NOT NULL,
    revoked_at timestamptz,
    CHECK ((attempt_id IS NULL) <> (receive_id IS NULL))
);
CREATE INDEX link_attempt_idx ON relocation.link (attempt_id) WHERE attempt_id IS NOT NULL;
CREATE INDEX link_receive_idx ON relocation.link (receive_id) WHERE receive_id IS NOT NULL;

-- A sign-in provider tested at the new address (D7).
CREATE TABLE relocation.provider_test (
    id uuid PRIMARY KEY,
    attempt_id uuid NOT NULL REFERENCES relocation.attempt (id) ON DELETE CASCADE,
    provider_id uuid NOT NULL,                            -- a plain id (identity owns providers)
    origin text NOT NULL,                                 -- the target origin it was tested for
    status text NOT NULL CHECK (status IN ('pending', 'passed', 'failed')),
    state_hash bytea NOT NULL,                            -- SHA-256 of the OIDC state
    verifier_sealed bytea,                                -- the PKCE verifier, sealed
    verifier_nonce bytea,
    detail text,
    started_at timestamptz NOT NULL,
    tested_at timestamptz,
    UNIQUE (attempt_id, provider_id, origin),
    CHECK ((verifier_sealed IS NULL) = (verifier_nonce IS NULL))
);

-- The admin's decision about an open host-runner thread (D13).
CREATE TABLE relocation.thread_decision (
    attempt_id uuid NOT NULL REFERENCES relocation.attempt (id) ON DELETE CASCADE,
    thread_key text NOT NULL,                             -- the thread's key, TH-n
    decision text NOT NULL CHECK (decision IN ('end', 'leave_suspended')),
    decided_by uuid,                                      -- a plain id
    decided_at timestamptz NOT NULL,
    PRIMARY KEY (attempt_id, thread_key)
);

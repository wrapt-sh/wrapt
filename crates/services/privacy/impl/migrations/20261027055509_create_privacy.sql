-- create_privacy: the privacy service's tables (ADR-0019, SV7 plan 2026-10-27 D4 to D14).
-- Data subjects, their requests and per-module tasks, tombstones, retention sweeps, legal holds,
-- retention overrides and consent records.
-- Qualify every object with the crate's schema (privacy.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- A data subject: the identifiers an admin verified for a request. After an erasure completes,
-- `identifiers` holds only hashes (`scrubbed_at` is set).
CREATE TABLE privacy.subject (
    id uuid PRIMARY KEY,                                  -- UUIDv7
    kind text NOT NULL CHECK (kind IN ('staff', 'external_person', 'visitor')),
    identifiers jsonb NOT NULL,
    scrubbed_at timestamptz,
    created_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL
);

CREATE TABLE privacy.request (
    id uuid PRIMARY KEY,
    type text NOT NULL CHECK (type IN ('access', 'erasure', 'rectification', 'restriction', 'objection')),
    erase_mode text CHECK (erase_mode IN ('delete', 'pseudonymize')),
    subject_id uuid NOT NULL REFERENCES privacy.subject (id),
    source text NOT NULL CHECK (source IN ('admin', 'mailbox', 'restore')),
    status text NOT NULL CHECK (status IN ('received', 'verified', 'in_progress', 'completed', 'failed', 'closed', 'rejected')),
    received_at timestamptz NOT NULL,
    due_at timestamptz NOT NULL,                          -- received_at + 30 days
    notes text,
    outcome text,
    created_by uuid NOT NULL REFERENCES identity."user" (id),
    verified_by uuid REFERENCES identity."user" (id),
    verified_at timestamptz,
    ledger_written_at timestamptz,                        -- erasure: the tombstone ledger is outside Postgres
    completed_at timestamptz,
    closed_by uuid REFERENCES identity."user" (id),
    closed_at timestamptz,
    alerted_at timestamptz,                               -- day-20 alert sent
    escalated_at timestamptz,                             -- day-25 escalation sent
    export_key text,                                      -- the assembled export in object storage
    export_expires_at timestamptz,
    reapply_of uuid,                                      -- a restore re-applied this request id
    created_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL,
    CHECK ((type = 'erasure') = (erase_mode IS NOT NULL))
);
CREATE INDEX request_status_due ON privacy.request (status, due_at);
CREATE INDEX request_subject_id ON privacy.request (subject_id);

-- One row per handler of a request (plan D7).
CREATE TABLE privacy.request_task (
    request_id uuid NOT NULL REFERENCES privacy.request (id) ON DELETE CASCADE,
    module text NOT NULL,
    -- squawk-ignore prefer-bigint-over-int
    phase integer NOT NULL CHECK (phase IN (1, 2)),
    status text NOT NULL CHECK (status IN ('pending', 'running', 'waiting', 'done', 'failed')),
    -- squawk-ignore prefer-bigint-over-int
    attempts integer NOT NULL DEFAULT 0,
    report jsonb NOT NULL DEFAULT '{}',                   -- before, erase counts, after
    error text,
    started_at timestamptz,
    finished_at timestamptz,
    updated_at timestamptz NOT NULL,
    PRIMARY KEY (request_id, module)
);

-- Keyed hashes of erased identifiers. No foreign key on request_id: a restore loads tombstones
-- before the requests exist.
CREATE TABLE privacy.tombstone (
    id_hash bytea PRIMARY KEY,                            -- HMAC-SHA256(pepper, kind || ':' || value)
    kind text NOT NULL CHECK (kind IN ('email', 'user_id', 'person_ref', 'visitor_id', 'stripe_customer')),
    request_id uuid,
    erased_at timestamptz NOT NULL
);

-- One row per handler of a retention sweep run.
CREATE TABLE privacy.sweep (
    run_id uuid NOT NULL,
    module text NOT NULL,
    status text NOT NULL CHECK (status IN ('pending', 'running', 'done', 'failed')),
    cutoffs jsonb NOT NULL DEFAULT '{}',
    report jsonb NOT NULL DEFAULT '{}',
    error text,
    started_at timestamptz,
    finished_at timestamptz,
    created_at timestamptz NOT NULL,
    PRIMARY KEY (run_id, module)
);
CREATE INDEX sweep_created_at ON privacy.sweep (created_at);

CREATE TABLE privacy.legal_hold (
    id uuid PRIMARY KEY,
    entity_id uuid NOT NULL REFERENCES graph.entity (id),
    entity_ref text NOT NULL,
    reason text NOT NULL,
    placed_by uuid NOT NULL REFERENCES identity."user" (id),
    placed_at timestamptz NOT NULL,
    released_by uuid REFERENCES identity."user" (id),
    released_at timestamptz,
    release_reason text
);
CREATE UNIQUE INDEX legal_hold_active ON privacy.legal_hold (entity_id) WHERE released_at IS NULL;

CREATE TABLE privacy.retention_override (
    rule text PRIMARY KEY,
    -- squawk-ignore prefer-bigint-over-int
    days integer NOT NULL CHECK (days > 0),
    reason text NOT NULL,
    set_by uuid NOT NULL REFERENCES identity."user" (id),
    set_at timestamptz NOT NULL
);

CREATE TABLE privacy.consent (
    id uuid PRIMARY KEY,
    subject_ref text NOT NULL,                            -- email, person reference or visitor id
    purpose text NOT NULL CHECK (purpose IN ('meeting_recording', 'marketing', 'enrichment')),
    state text NOT NULL CHECK (state IN ('notice_given', 'granted', 'denied', 'withdrawn', 'objected')),
    source text NOT NULL,
    evidence jsonb NOT NULL DEFAULT '{}',
    recorded_by uuid REFERENCES identity."user" (id),
    recorded_at timestamptz NOT NULL,
    created_at timestamptz NOT NULL
);
CREATE INDEX consent_subject_ref ON privacy.consent (subject_ref);

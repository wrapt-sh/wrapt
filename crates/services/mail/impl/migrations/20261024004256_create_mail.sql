-- create_mail: the mail service's message records (ADR-0015 as built, SV4; plan 2026-10-24-adr-0015-mail D4).
-- One row per idempotency key: delivery mode, state, attempts and lease, closed error codes and
-- numeric SMTP status only; subject and bodies are cleared once the message is sent or failed.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE mail.message (
    id uuid PRIMARY KEY,                                  -- UUIDv7; also the Message-ID local part
    idempotency_key text NOT NULL UNIQUE,
    fingerprint bytea NOT NULL,                           -- SHA-256 over the message (D5)
    delivery text NOT NULL CHECK (delivery IN ('direct', 'queued')),
    template text NOT NULL,
    recipient text NOT NULL,
    recipient_name text,
    subject text, body_text text, body_html text,         -- NULL once the message is final (D6)
    status text NOT NULL CHECK (status IN ('pending', 'sending', 'sent', 'failed')),
    -- D4 specifies integer; delivery stops at MAX_SEND_ATTEMPTS (10).
    -- squawk-ignore prefer-bigint-over-int
    attempts integer NOT NULL DEFAULT 0,
    lease_until timestamptz,
    last_error_code text,                                 -- from the closed list of D7, never free text
    last_smtp_status text CHECK (last_smtp_status ~ '^[245][0-9]{2}( [245]\.[0-9]{1,3}\.[0-9]{1,3})?$'),
    provider_message_id text CHECK (provider_message_id ~ '^[A-Za-z0-9._-]{1,100}$'),
    requested_by_kind text NOT NULL CHECK (requested_by_kind IN ('user', 'integration', 'system', 'erased')),
    requested_by_user_id uuid NOT NULL,                   -- the caller's user id (system: the system user)
    correlation_id uuid NOT NULL,
    created_at timestamptz NOT NULL, updated_at timestamptz NOT NULL,
    sent_at timestamptz, failed_at timestamptz, finished_at timestamptz,
    CHECK ((status IN ('sent', 'failed')) = (finished_at IS NOT NULL)),
    CHECK (status <> 'sent' OR sent_at IS NOT NULL),
    CHECK (status <> 'failed' OR failed_at IS NOT NULL),
    CHECK ((status = 'sending') = (lease_until IS NOT NULL))
);
CREATE INDEX message_recipient_idx ON mail.message (lower(recipient));
CREATE INDEX message_requested_by_idx ON mail.message (requested_by_user_id);
CREATE INDEX message_finished_at_idx ON mail.message (finished_at) WHERE finished_at IS NOT NULL;
CREATE INDEX message_unfinished_idx ON mail.message (updated_at) WHERE finished_at IS NULL;

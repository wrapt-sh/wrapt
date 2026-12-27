-- create_delivery: the notification email deliveries (plan SV8c D6). One row per email the shell
-- owes a person: an immediate email for one Inbox item, or a digest for one local date. The `key`
-- is the idempotency key and also the mail key (`key:g<n>` after generation n); `content` holds
-- the frozen render inputs while the delivery is pending. Every time comes from the injected
-- clock, so no column defaults to now().
-- Qualify every object with the crate's schema (shell.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE shell.delivery (
    id uuid PRIMARY KEY,
    user_id uuid NOT NULL REFERENCES identity."user" (id),
    channel text NOT NULL,
    key text NOT NULL,
    item_ids uuid[] NOT NULL DEFAULT '{}',
    status text NOT NULL DEFAULT 'pending',
    reason text NULL,
    content jsonb NULL,
    mail_generation bigint NOT NULL DEFAULT 0,
    email_id uuid NULL,
    provider_id text NULL,
    created_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL,
    sent_at timestamptz NULL,
    finished_at timestamptz NULL,
    CONSTRAINT delivery_key_unique UNIQUE (key),
    CONSTRAINT delivery_channel_check CHECK (channel IN ('email_immediate', 'email_digest')),
    CONSTRAINT delivery_status_check CHECK (status IN ('pending', 'sent', 'skipped', 'failed')),
    CONSTRAINT delivery_reason_check CHECK (
        reason IS NULL OR reason IN (
            'gone', 'not_open', 'seen', 'recipient_inactive', 'not_readable', 'channel_off',
            'address_changed', 'redaction_changed', 'empty', 'mail_disabled', 'rejected', 'invalid',
            'content_changed', 'gave_up', 'abandoned'
        )
    ),
    CONSTRAINT delivery_key_check CHECK (key ~ '^[!-~]{1,200}$'),
    CONSTRAINT delivery_finished_check CHECK ((status = 'pending') = (finished_at IS NULL)),
    CONSTRAINT delivery_content_final_check CHECK (status = 'pending' OR content IS NULL),
    CONSTRAINT delivery_sent_at_check CHECK ((status = 'sent') = (sent_at IS NOT NULL)),
    CONSTRAINT delivery_reason_status_check CHECK (
        (reason IS NULL) = (status IN ('pending', 'sent'))
    ),
    CONSTRAINT delivery_content_size_check CHECK (
        content IS NULL OR octet_length(content::text) <= 262144
    ),
    CONSTRAINT delivery_mail_generation_check CHECK (mail_generation BETWEEN 0 AND 3)
);

CREATE INDEX delivery_user_idx ON shell.delivery (user_id, channel, created_at DESC);
CREATE INDEX delivery_finished_idx ON shell.delivery (finished_at) WHERE finished_at IS NOT NULL;
CREATE INDEX delivery_pending_idx ON shell.delivery (updated_at) WHERE status = 'pending';

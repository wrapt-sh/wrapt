-- create_outreach: the send log, the agent drafts and the C8 apply ledger (ADR-0110 section 3).
-- `send_request` keeps recipients and subject for the Sent list; the body is nulled once the
-- send finishes. `draft` is the graph entity (`MD-n`) an agent's `outreach.send` proposal
-- targets. Both carry a SHA-256 fingerprint of their semantic fields so an idempotency key
-- reused with another payload is refused.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE outreach.send_request (
    id uuid PRIMARY KEY,
    sender_user_id uuid NOT NULL,
    connection_id uuid,
    -- Server derived: `user:<sender>:<header key>` or `proposal:<proposal id>`.
    idempotency_key text NOT NULL,
    request_fingerprint text NOT NULL,
    to_addrs text[] NOT NULL,
    cc_addrs text[] NOT NULL DEFAULT '{}',
    subject text NOT NULL,
    body_md text,
    status text NOT NULL,
    error_code text,
    receipt_id text,
    provider_message_id text,
    provider_thread_id text,
    proposal_ref text,
    source_kind text,
    source_ref text,
    campaign_ref text,
    subject_refs jsonb NOT NULL DEFAULT '[]',
    -- The source's access, so the Sent list and the CRM item can be read against it.
    visibility_ref text,
    visibility_entity_id uuid,
    data_classes text[] NOT NULL DEFAULT '{}',
    created_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL,
    sent_at timestamptz,
    CONSTRAINT send_request_key_unique UNIQUE (idempotency_key),
    CONSTRAINT send_request_status CHECK (status IN ('sending', 'sent', 'failed')),
    CONSTRAINT send_request_error_code CHECK (
        error_code IS NULL OR error_code IN (
            'mail_not_enabled', 'unknown_outcome', 'provider_rejected', 'rate_limited', 'transient'
        )
    ),
    CONSTRAINT send_request_source_kind CHECK (
        source_kind IS NULL OR source_kind IN (
            'crm_person', 'crm_company', 'campaign_partner', 'proposal', 'meeting', 'loop_run'
        )
    ),
    CONSTRAINT send_request_source_pair CHECK ((source_kind IS NULL) = (source_ref IS NULL)),
    CONSTRAINT send_request_recipients CHECK (
        cardinality(to_addrs) BETWEEN 1 AND 20 AND cardinality(to_addrs) + cardinality(cc_addrs) <= 20
    ),
    CONSTRAINT send_request_failed_has_code CHECK (status <> 'failed' OR error_code IS NOT NULL),
    CONSTRAINT send_request_body_gone_after_send CHECK (status <> 'sent' OR body_md IS NULL)
);

CREATE INDEX send_request_sender_created ON outreach.send_request (sender_user_id, created_at DESC, id DESC);
CREATE INDEX send_request_created ON outreach.send_request (created_at DESC, id DESC);
CREATE INDEX send_request_source ON outreach.send_request (source_kind, source_ref) WHERE source_kind IS NOT NULL;
CREATE INDEX send_request_sending ON outreach.send_request (created_at) WHERE status = 'sending';
CREATE INDEX send_request_proposal ON outreach.send_request (proposal_ref) WHERE proposal_ref IS NOT NULL;

CREATE TABLE outreach.draft (
    id uuid PRIMARY KEY,
    number bigint NOT NULL UNIQUE,
    version bigint NOT NULL DEFAULT 1,
    -- The person the draft is for: the only possible sender, and the reader of the draft.
    on_behalf_of_user_id uuid NOT NULL,
    -- Who filed it (a user id of the accountable person, or the agent actor's user).
    created_by uuid,
    visibility text NOT NULL DEFAULT 'restricted',
    acl_principals uuid[] NOT NULL DEFAULT '{}',
    data_class text,
    status text NOT NULL DEFAULT 'pending_submit',
    to_addrs text[] NOT NULL,
    cc_addrs text[] NOT NULL DEFAULT '{}',
    subject text NOT NULL,
    body_md text,
    source_kind text,
    source_ref text,
    campaign_ref text,
    subject_refs jsonb NOT NULL DEFAULT '[]',
    visibility_ref text,
    visibility_entity_id uuid,
    data_classes text[] NOT NULL DEFAULT '{}',
    -- Server derived: `draft:<on_behalf_of>:<tool idempotency_key>`.
    submit_key text NOT NULL,
    request_fingerprint text NOT NULL,
    proposal_ref text,
    send_request_id uuid,
    created_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL,
    closed_at timestamptz,
    CONSTRAINT draft_submit_key_unique UNIQUE (submit_key),
    CONSTRAINT draft_visibility CHECK (visibility IN ('org', 'restricted')),
    CONSTRAINT draft_status CHECK (
        status IN ('pending_submit', 'proposed', 'sent', 'rejected', 'expired')
    ),
    CONSTRAINT draft_source_kind CHECK (
        source_kind IS NULL OR source_kind IN (
            'crm_person', 'crm_company', 'campaign_partner', 'proposal', 'meeting', 'loop_run'
        )
    ),
    CONSTRAINT draft_source_pair CHECK ((source_kind IS NULL) = (source_ref IS NULL)),
    CONSTRAINT draft_recipients CHECK (
        cardinality(to_addrs) BETWEEN 1 AND 20 AND cardinality(to_addrs) + cardinality(cc_addrs) <= 20
    ),
    CONSTRAINT draft_body_gone_when_closed CHECK (status NOT IN ('sent', 'rejected', 'expired') OR body_md IS NULL)
);

CREATE INDEX draft_on_behalf_created ON outreach.draft (on_behalf_of_user_id, created_at DESC, id DESC);
CREATE INDEX draft_status_created ON outreach.draft (status, created_at);
CREATE INDEX draft_proposal ON outreach.draft (proposal_ref) WHERE proposal_ref IS NOT NULL;

-- One row per proposal and operation: the fence and the recorded result (module author guide
-- section 5, obligation 1), as `campaigns.apply_ledger`.
CREATE TABLE outreach.apply_ledger (
    proposal_id uuid NOT NULL,
    operation text NOT NULL,
    fenced_through bigint NOT NULL DEFAULT 0,
    result jsonb,
    PRIMARY KEY (proposal_id, operation)
);

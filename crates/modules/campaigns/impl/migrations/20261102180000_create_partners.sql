-- create_partners: partner records, their history and their feedback (CM4; ADR-0104, plan
-- 2026-11-02-campaigns-partners.md). `person_key` is nulled by erasure (C15); the row survives
-- anonymous. Money is bigint minor units + ISO 4217 currency, as elsewhere in the module.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE campaigns.partner (
    id uuid PRIMARY KEY,
    campaign_id uuid NOT NULL REFERENCES campaigns.campaign (id) ON DELETE CASCADE,
    person_key text CHECK (person_key ~ '^P-[0-9]+$'),
    company_key text CHECK (company_key ~ '^C-[0-9]+$'),
    outlet text NOT NULL DEFAULT '' CHECK (char_length(outlet) <= 200),
    outlet_url text CHECK (char_length(outlet_url) <= 2048),
    stage text NOT NULL CHECK (stage IN ('researching', 'contacted', 'replied', 'access_granted', 'review_published', 'followed_up', 'declined')),
    stage_since date NOT NULL,
    access jsonb,
    deliverables jsonb NOT NULL DEFAULT '[]',
    reach jsonb,
    fee_minor bigint CHECK (fee_minor >= 0),
    fee_currency text CHECK (fee_currency ~ '^[A-Z]{3}$'),
    value_given_minor bigint CHECK (value_given_minor >= 0),
    value_given_currency text CHECK (value_given_currency ~ '^[A-Z]{3}$'),
    link_code text,
    access_proposal_key text,
    reminder_task_key text,
    reminder_notified_at timestamptz,
    notes text NOT NULL DEFAULT '' CHECK (char_length(notes) <= 5000),
    version bigint NOT NULL DEFAULT 1,
    created_at timestamptz NOT NULL,
    created_by uuid NOT NULL REFERENCES identity."user" (id),
    updated_at timestamptz NOT NULL,
    updated_by uuid NOT NULL REFERENCES identity."user" (id),
    CHECK ((fee_minor IS NULL) = (fee_currency IS NULL)),
    CHECK ((value_given_minor IS NULL) = (value_given_currency IS NULL))
);

CREATE UNIQUE INDEX partner_campaign_person ON campaigns.partner (campaign_id, person_key) WHERE person_key IS NOT NULL;
CREATE INDEX partner_person ON campaigns.partner (person_key) WHERE person_key IS NOT NULL;
CREATE INDEX partner_expiry ON campaigns.partner ((access ->> 'expires_at')) WHERE access IS NOT NULL;

CREATE TABLE campaigns.partner_event (
    id uuid PRIMARY KEY,
    partner_id uuid NOT NULL REFERENCES campaigns.partner (id) ON DELETE CASCADE,
    at timestamptz NOT NULL,
    actor_id uuid NOT NULL REFERENCES identity."user" (id),
    by_agent boolean NOT NULL DEFAULT false,
    kind text NOT NULL CHECK (kind IN ('created', 'stage', 'access', 'deliverable', 'reach', 'link', 'feedback', 'updated', 'merged')),
    from_stage text,
    to_stage text,
    detail text NOT NULL DEFAULT '' CHECK (char_length(detail) <= 1000)
);

CREATE INDEX partner_event_partner ON campaigns.partner_event (partner_id, at DESC);

CREATE TABLE campaigns.partner_feedback (
    id uuid PRIMARY KEY,
    partner_id uuid NOT NULL REFERENCES campaigns.partner (id) ON DELETE CASCADE,
    campaign_id uuid NOT NULL REFERENCES campaigns.campaign (id) ON DELETE CASCADE,
    quote text NOT NULL CHECK (char_length(quote) BETWEEN 1 AND 2000),
    source text NOT NULL DEFAULT '' CHECK (char_length(source) <= 500),
    task_key text,
    product_feedback boolean NOT NULL DEFAULT false,
    product_note_key text,
    created_by uuid NOT NULL REFERENCES identity."user" (id),
    created_at timestamptz NOT NULL
);

CREATE INDEX partner_feedback_partner ON campaigns.partner_feedback (partner_id, created_at DESC);

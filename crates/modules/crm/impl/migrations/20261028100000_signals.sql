-- signals: the C5 signals feed state, rule settings, account links and revenue customers (CC5 D1 to D11, ADR-0081, ADR-0082).
-- Qualify every object with the crate's schema (crm.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- Dedupe of feed facts: one row per provider event and projection (D1).
CREATE TABLE crm.feed_event (
    event_id uuid NOT NULL,
    part text NOT NULL DEFAULT '',
    applied_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (event_id, part)
);

-- The fixed rules and their settings (D6).
CREATE TABLE crm.signal_rule (
    key text PRIMARY KEY CHECK (key IN ('web_buying_signal', 'product_account_created',
        'product_health_dropped', 'pilot_activity_drop', 'revenue_movement', 'ab_exposure', 'ab_decision')),
    enabled boolean NOT NULL DEFAULT true,
    params jsonb NOT NULL DEFAULT '{}' CHECK (jsonb_typeof(params) = 'object'),
    cooldown_days bigint NOT NULL DEFAULT 7 CHECK (cooldown_days BETWEEN 0 AND 365),
    version bigint NOT NULL DEFAULT 1,
    updated_at timestamptz NOT NULL DEFAULT now(),
    updated_by uuid REFERENCES identity."user" (id)
);

INSERT INTO crm.signal_rule (key, enabled, params, cooldown_days) VALUES
    ('web_buying_signal', true, '{}', 7),
    ('product_account_created', true, '{}', 7),
    ('product_health_dropped', true,
     '{"states":["at_risk","dormant"],"stage_keys":["pilot"],"paying":true}', 7),
    ('pilot_activity_drop', true,
     '{"drop_pct":40,"min_previous":5,"stage_keys":["pilot"]}', 7),
    ('revenue_movement', true,
     '{"notify_types":["churn","contraction"],"notify_at_or_below_cents":-20000}', 7),
    ('ab_exposure', true, '{}', 7),
    ('ab_decision', true, '{}', 7);

-- The last time a rule fired for a company: the cooldown (D6).
CREATE TABLE crm.signal_fire (
    rule_key text NOT NULL REFERENCES crm.signal_rule (key),
    company_id uuid NOT NULL REFERENCES crm.company (id),
    last_fired_at timestamptz NOT NULL,
    PRIMARY KEY (rule_key, company_id)
);

-- Notices delivered per recipient and UTC day: the daily cap (D7). Workspace user ids only.
CREATE TABLE crm.signal_delivery (
    recipient uuid NOT NULL REFERENCES identity."user" (id),
    day date NOT NULL,
    delivered bigint NOT NULL DEFAULT 0 CHECK (delivered >= 0),
    folded bigint NOT NULL DEFAULT 0 CHECK (folded >= 0),
    PRIMARY KEY (recipient, day)
);

-- Product accounts linked to companies (D10, ADR-0082).
CREATE TABLE crm.company_account (
    namespace text NOT NULL,
    account_id text NOT NULL,
    company_id uuid NOT NULL REFERENCES crm.company (id),
    link_source text NOT NULL CHECK (link_source IN ('auto', 'manual')),
    status text NOT NULL CHECK (status IN ('linked', 'unlinked')),
    linked_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL,
    PRIMARY KEY (namespace, account_id)
);
CREATE INDEX company_account_company ON crm.company_account (company_id);

-- Every product account the CRM has heard of, linked or not (D5).
CREATE TABLE crm.product_account (
    namespace text NOT NULL,
    account_id text NOT NULL,
    name text NOT NULL,
    created_at_source timestamptz,
    last_seen_at timestamptz,
    health text CHECK (health IN ('healthy', 'at_risk', 'dormant')),
    health_as_of timestamptz,
    PRIMARY KEY (namespace, account_id)
);

-- Daily active users per account, kept 15 days (D5).
CREATE TABLE crm.account_usage (
    namespace text NOT NULL,
    account_id text NOT NULL,
    date date NOT NULL,
    active_users_7d bigint NOT NULL CHECK (active_users_7d >= 0),
    as_of timestamptz NOT NULL,
    PRIMARY KEY (namespace, account_id, date)
);

-- One paying customer of a revenue source; a null company is an ordering tombstone (D11).
CREATE TABLE crm.revenue_customer (
    source_id text NOT NULL,
    customer_ref text NOT NULL,
    company_id uuid REFERENCES crm.company (id),
    source_label text NOT NULL,
    currency text NOT NULL,
    mrr_cents bigint NOT NULL,
    plan text,
    billing_interval text CHECK (billing_interval IN ('month', 'year')),
    seats bigint CHECK (seats >= 0),
    status text NOT NULL CHECK (status IN ('paying', 'past_due', 'churned', 'never_paid')),
    paying_since date,
    as_of timestamptz NOT NULL,
    PRIMARY KEY (source_id, customer_ref)
);
CREATE INDEX revenue_customer_company ON crm.revenue_customer (company_id) WHERE company_id IS NOT NULL;

-- Replaceable facts apply only when newer (D1); the signal columns get their vocabulary checked.
ALTER TABLE crm.timeline_item ADD COLUMN source_as_of timestamptz;
ALTER TABLE crm.timeline_item
    ADD CONSTRAINT timeline_item_severity_check CHECK (severity IN ('info', 'notify')) NOT VALID;
ALTER TABLE crm.timeline_item
    ADD CONSTRAINT timeline_item_rule_check CHECK (signal_rule_key IN ('web_buying_signal',
        'product_account_created', 'product_health_dropped', 'pilot_activity_drop',
        'revenue_movement', 'ab_exposure', 'ab_decision')) NOT VALID;

-- The summary columns of D5.
ALTER TABLE crm.company_summary
    ADD COLUMN web_views_7d bigint,
    ADD COLUMN web_people_7d bigint,
    ADD COLUMN product_active_users_7d bigint,
    ADD COLUMN product_health text,
    ADD COLUMN mrr_cents bigint,
    ADD COLUMN mrr_currency text,
    ADD COLUMN seats bigint,
    ADD COLUMN plan text,
    ADD COLUMN billing_status text,
    ADD COLUMN paying_since date,
    ADD COLUMN customer_of jsonb NOT NULL DEFAULT '[]';
ALTER TABLE crm.company_summary
    ADD CONSTRAINT company_summary_health_check CHECK (product_health IN ('healthy', 'at_risk', 'dormant')) NOT VALID;
ALTER TABLE crm.company_summary
    ADD CONSTRAINT company_summary_billing_check CHECK (billing_status IN ('paying', 'past_due', 'churned', 'never_paid')) NOT VALID;

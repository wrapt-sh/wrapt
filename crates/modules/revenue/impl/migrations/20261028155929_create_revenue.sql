-- create_revenue: the Revenue module's Postgres schema (DT7c D5 to D16, ADR-0073 to ADR-0075).
-- Sources, ingestion state, the raw archive outbox and crypto-shredding keys, builds, configuration
-- that is pushed to revenue_dict, the customer mapping with history, the movement ledger and the
-- customer state. Money is bigint minor units plus a currency; enums are checked text. MRR
-- overrides (REV-FR-23) are in scope.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE revenue.source (
    id uuid PRIMARY KEY,
    key text NOT NULL UNIQUE CHECK (key ~ '^[a-z][a-z0-9_]{1,30}$'),
    label text NOT NULL CHECK (char_length(label) BETWEEN 1 AND 100),
    connection_id uuid NOT NULL UNIQUE,
    stripe_account_id text NOT NULL UNIQUE,
    api_version text NOT NULL,
    currency text NOT NULL CHECK (char_length(currency) = 3),
    reporting_timezone text NOT NULL,
    seat_metadata_key text NOT NULL DEFAULT 'product_name',
    workspace_metadata_key text,
    status text NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'paused', 'invalid_credentials')),
    pause_reason text,
    consecutive_failures bigint NOT NULL DEFAULT 0 CHECK (consecutive_failures >= 0),
    last_webhook_at timestamptz,
    last_event_at timestamptz,
    last_pull_at timestamptz,
    last_backfill_at timestamptz,
    -- Backfill run state (D6). A run starts with a request (connect, admin, re-run of one object
    -- kind) and ends when every window is done and nothing waits to be planned.
    -- `backfill_replan` lists the object kinds whose windows the job still has to plan (and clear
    -- first), so a re-run of one kind during a run is a state change, not a job.
    backfill_started_at timestamptz,
    backfill_not_before timestamptz,
    backfill_replan text[] NOT NULL DEFAULT '{}',
    -- NULL: the run plans every kind from the account's first object. Set: a partial run (the
    -- event gap exceeded the Events API retention) plans monthly windows from this time.
    backfill_since timestamptz,
    -- Set when `revenue.sync.failed` (kind `webhook`) was raised for the current incident of
    -- failing fetches; cleared when no fetch of the source is failing (REV-FR-32).
    webhook_alerted_at timestamptz,
    version bigint NOT NULL DEFAULT 1,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    created_by uuid REFERENCES identity."user" (id)
);

CREATE TABLE revenue.ingestion_job (
    id uuid PRIMARY KEY,
    source_id uuid NOT NULL REFERENCES revenue.source (id),
    object_kind text NOT NULL,
    window_from timestamptz NOT NULL,
    window_to timestamptz NOT NULL,
    cursor text,
    status text NOT NULL DEFAULT 'planned' CHECK (status IN ('planned', 'running', 'done', 'failed')),
    objects bigint NOT NULL DEFAULT 0 CHECK (objects >= 0),
    started_at timestamptz,
    finished_at timestamptz,
    error_code text,
    CHECK (window_to >= window_from),
    UNIQUE (source_id, object_kind, window_from, window_to)
);

CREATE TABLE revenue.stripe_event (
    source_id uuid NOT NULL REFERENCES revenue.source (id),
    event_id text NOT NULL,
    event_type text NOT NULL,
    created_at timestamptz NOT NULL,
    received_at timestamptz NOT NULL DEFAULT now(),
    received_via text NOT NULL CHECK (received_via IN ('webhook', 'events_pull')),
    lag_ms bigint,
    PRIMARY KEY (source_id, event_id)
);

CREATE TABLE revenue.fetch_request (
    source_id uuid NOT NULL REFERENCES revenue.source (id),
    kind text NOT NULL,
    object_id text NOT NULL,
    requested_gen bigint NOT NULL DEFAULT 0 CHECK (requested_gen >= 0),
    served_gen bigint NOT NULL DEFAULT 0 CHECK (served_gen >= 0),
    requested_at timestamptz NOT NULL DEFAULT now(),
    -- When the request first failed to be served; cleared once it is served (REV-FR-32).
    first_failed_at timestamptz,
    PRIMARY KEY (source_id, kind, object_id)
);

CREATE TABLE revenue.archive_outbox (
    id uuid PRIMARY KEY,
    source_id uuid NOT NULL REFERENCES revenue.source (id),
    kind text NOT NULL,
    line jsonb NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX archive_outbox_flush ON revenue.archive_outbox (source_id, kind, created_at);

CREATE TABLE revenue.pii_key (
    source_id uuid NOT NULL REFERENCES revenue.source (id),
    stripe_customer_id text NOT NULL,
    key_ref text NOT NULL,
    wrapped_key bytea NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (source_id, stripe_customer_id)
);

CREATE TABLE revenue.build (
    id uuid PRIMARY KEY,
    number bigint NOT NULL UNIQUE,
    database text NOT NULL UNIQUE,
    kind text NOT NULL CHECK (kind IN ('incremental', 'nightly', 'manual')),
    status text NOT NULL CHECK (status IN ('queued', 'running', 'testing', 'publishing', 'published', 'failed', 'cancelled')),
    trigger text NOT NULL,
    image text,
    dbt_vars_hash text,
    reporting_timezone text,
    models_ok bigint,
    tests_passed bigint,
    tests_failed bigint,
    tests_warned bigint,
    error_code text,
    error_summary text,
    data_through timestamptz,
    started_at timestamptz,
    finished_at timestamptz,
    is_current boolean NOT NULL DEFAULT false,
    artefacts jsonb NOT NULL DEFAULT '{}',
    created_at timestamptz NOT NULL DEFAULT now()
);
-- One published build, and one build in flight, across all workers (D11): no advisory locks.
CREATE UNIQUE INDEX build_one_current ON revenue.build ((true)) WHERE is_current;
CREATE UNIQUE INDEX build_one_in_flight ON revenue.build ((true)) WHERE status IN ('queued', 'running', 'testing', 'publishing');

CREATE TABLE revenue.build_state (
    id bigint PRIMARY KEY CHECK (id = 1),
    dirty_since timestamptz,
    last_started_at timestamptz,
    nightly_pending boolean NOT NULL DEFAULT false
);
INSERT INTO revenue.build_state (id) VALUES (1);

CREATE TABLE revenue.seat_setting (
    source_id uuid PRIMARY KEY REFERENCES revenue.source (id),
    seat_metadata_key text NOT NULL,
    unlimited_free_threshold bigint NOT NULL DEFAULT 10000 CHECK (unlimited_free_threshold >= 0),
    version bigint NOT NULL DEFAULT 1,
    updated_at timestamptz NOT NULL DEFAULT now(),
    updated_by uuid REFERENCES identity."user" (id)
);

CREATE TABLE revenue.price_override (
    id uuid PRIMARY KEY,
    source_id uuid NOT NULL REFERENCES revenue.source (id),
    price_id text NOT NULL,
    override_category text NOT NULL DEFAULT '',
    override_kind text NOT NULL DEFAULT '',
    override_unlimited boolean,
    version bigint NOT NULL DEFAULT 1,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    created_by uuid REFERENCES identity."user" (id),
    updated_by uuid REFERENCES identity."user" (id),
    deleted_at timestamptz
);
CREATE UNIQUE INDEX price_override_live ON revenue.price_override (source_id, price_id) WHERE deleted_at IS NULL;

-- Effective-dated MRR override of one subscription (REV-FR-23). Non-overlap among live rows is
-- enforced by the service (`overlapping_override`): the repository enables no btree_gist.
CREATE TABLE revenue.mrr_override (
    id uuid PRIMARY KEY,
    source_id uuid NOT NULL REFERENCES revenue.source (id),
    stripe_subscription_id text NOT NULL,
    stripe_customer_id text NOT NULL,
    mrr_cents bigint NOT NULL CHECK (mrr_cents >= 0),
    currency text NOT NULL CHECK (char_length(currency) = 3),
    effective_from timestamptz NOT NULL,
    effective_to timestamptz,
    reason text NOT NULL CHECK (char_length(reason) BETWEEN 1 AND 500),
    evidence text,
    version bigint NOT NULL DEFAULT 1,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    created_by uuid REFERENCES identity."user" (id),
    created_via text NOT NULL DEFAULT 'system',
    deleted_at timestamptz,
    CHECK (effective_to IS NULL OR effective_to > effective_from)
);
CREATE INDEX mrr_override_subscription ON revenue.mrr_override (source_id, stripe_subscription_id);

CREATE TABLE revenue.exclusion (
    id uuid PRIMARY KEY,
    source_id uuid NOT NULL REFERENCES revenue.source (id),
    pattern text NOT NULL CHECK (char_length(pattern) BETWEEN 1 AND 200),
    note text,
    version bigint NOT NULL DEFAULT 1,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    created_by uuid REFERENCES identity."user" (id),
    deleted_at timestamptz
);
CREATE UNIQUE INDEX exclusion_live ON revenue.exclusion (source_id, pattern) WHERE deleted_at IS NULL;

CREATE TABLE revenue.privacy_tombstone (
    source_id uuid NOT NULL REFERENCES revenue.source (id),
    stripe_customer_id text NOT NULL,
    erased_at timestamptz NOT NULL DEFAULT now(),
    -- What an erasure needs to be repeatable (D9). The salt of the keyed hashes (so a re-ingested
    -- or replayed row of an erased customer gets the same pseudonyms as the rows that were
    -- mutated); the erasure always writes it, there is no default. `mutations_issued_at` is the
    -- moment the ClickHouse mutations were issued (so a re-run only checks that they finished).
    salt bytea NOT NULL,
    mutations_issued_at timestamptz,
    PRIMARY KEY (source_id, stripe_customer_id)
);

CREATE TABLE revenue.customer_link (
    id uuid PRIMARY KEY,
    source_id uuid NOT NULL REFERENCES revenue.source (id),
    stripe_customer_id text NOT NULL,
    account_ref text,
    account_method text CHECK (account_method IN ('manual', 'product_trait', 'stripe_metadata', 'checkout_reference', 'user_email')),
    account_confidence numeric(4, 3) CHECK (account_confidence BETWEEN 0 AND 1),
    company_id uuid,
    company_key text,
    company_method text CHECK (company_method IN ('manual', 'account_company', 'crm_resolver_domain')),
    company_confidence numeric(4, 3) CHECK (company_confidence BETWEEN 0 AND 1),
    valid_from timestamptz NOT NULL DEFAULT now(),
    valid_to timestamptz,
    created_by uuid REFERENCES identity."user" (id),
    created_via text NOT NULL DEFAULT 'system',
    evidence jsonb NOT NULL DEFAULT '{}',
    CHECK ((account_ref IS NULL) = (account_method IS NULL)),
    CHECK ((company_id IS NULL) = (company_method IS NULL)),
    CHECK (valid_to IS NULL OR valid_to >= valid_from)
);
CREATE UNIQUE INDEX customer_link_current ON revenue.customer_link (source_id, stripe_customer_id) WHERE valid_to IS NULL;
CREATE INDEX customer_link_company ON revenue.customer_link (company_id) WHERE valid_to IS NULL AND company_id IS NOT NULL;

CREATE TABLE revenue.link_suggestion (
    id uuid PRIMARY KEY,
    source_id uuid NOT NULL REFERENCES revenue.source (id),
    stripe_customer_id text NOT NULL,
    -- NULL company for an account conflict (D16): two automatic methods that disagree about the
    -- *account* also open an item; the Unmapped screen shows the company's name, not its id.
    company_id uuid,
    company_key text,
    account_ref text,
    company_name text,
    reason text NOT NULL,
    score numeric(4, 3) CHECK (score BETWEEN 0 AND 1),
    status text NOT NULL DEFAULT 'open' CHECK (status IN ('open', 'accepted', 'dismissed')),
    created_at timestamptz NOT NULL DEFAULT now(),
    resolved_at timestamptz,
    CONSTRAINT link_suggestion_target CHECK ((company_id IS NULL) = (company_key IS NULL) AND (company_id IS NOT NULL OR account_ref IS NOT NULL))
);
CREATE UNIQUE INDEX link_suggestion_company ON revenue.link_suggestion (source_id, stripe_customer_id, company_id) WHERE company_id IS NOT NULL;
CREATE UNIQUE INDEX link_suggestion_account ON revenue.link_suggestion (source_id, stripe_customer_id, account_ref) WHERE account_ref IS NOT NULL;
CREATE INDEX link_suggestion_open ON revenue.link_suggestion (source_id, stripe_customer_id) WHERE status = 'open';

CREATE TABLE revenue.account_trait (
    namespace text NOT NULL,
    account_id text NOT NULL,
    stripe_customer_id text,
    billing_source text,
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (namespace, account_id)
);
CREATE INDEX account_trait_customer ON revenue.account_trait (stripe_customer_id) WHERE stripe_customer_id IS NOT NULL;

CREATE TABLE revenue.account_company (
    account_ref text PRIMARY KEY,
    company_id uuid NOT NULL,
    company_key text NOT NULL,
    updated_at timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE revenue.customer_state (
    source_id uuid NOT NULL REFERENCES revenue.source (id),
    stripe_customer_id text NOT NULL,
    mrr_cents bigint NOT NULL,
    status text NOT NULL,
    plan text,
    billing_interval text CHECK (billing_interval IN ('month', 'quarter', 'year')),
    seats bigint,
    paying_since timestamptz,
    currency text NOT NULL CHECK (char_length(currency) = 3),
    revision_at timestamptz NOT NULL DEFAULT now(),
    last_build uuid REFERENCES revenue.build (id),
    PRIMARY KEY (source_id, stripe_customer_id)
);

CREATE TABLE revenue.movement_ledger (
    source_id uuid NOT NULL REFERENCES revenue.source (id),
    movement_id text NOT NULL,
    stripe_customer_id text NOT NULL,
    kind text NOT NULL CHECK (kind IN ('new', 'expansion', 'contraction', 'churn', 'reactivation')),
    mrr_delta_cents bigint NOT NULL,
    mrr_before_cents bigint NOT NULL,
    mrr_after_cents bigint NOT NULL,
    currency text NOT NULL CHECK (char_length(currency) = 3),
    effective_at timestamptz NOT NULL,
    billing_interval text CHECK (billing_interval IN ('month', 'quarter', 'year')),
    inferred boolean NOT NULL DEFAULT false,
    detail jsonb NOT NULL DEFAULT '{}',
    content_hash text NOT NULL,
    state text NOT NULL DEFAULT 'live' CHECK (state IN ('live', 'retracted')),
    revision_at timestamptz NOT NULL DEFAULT now(),
    first_build uuid NOT NULL REFERENCES revenue.build (id),
    last_build uuid NOT NULL REFERENCES revenue.build (id),
    PRIMARY KEY (source_id, movement_id)
);
CREATE INDEX movement_ledger_customer ON revenue.movement_ledger (source_id, stripe_customer_id, effective_at);

CREATE TABLE revenue.segment (
    id uuid PRIMARY KEY,
    name text NOT NULL CHECK (char_length(name) BETWEEN 1 AND 100),
    filter jsonb NOT NULL DEFAULT '{}',
    owner_id uuid NOT NULL REFERENCES identity."user" (id),
    version bigint NOT NULL DEFAULT 1,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    deleted_at timestamptz
);

CREATE TABLE revenue.methodology_change (
    id uuid PRIMARY KEY,
    summary text NOT NULL CHECK (char_length(summary) BETWEEN 1 AND 300),
    details jsonb NOT NULL DEFAULT '{}',
    dbt_vars_hash text,
    created_by uuid REFERENCES identity."user" (id),
    created_at timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE revenue.processed_event (
    consumer text NOT NULL,
    event_id uuid NOT NULL,
    processed_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (consumer, event_id)
);

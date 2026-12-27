-- create_experiments: the A/B tests registry, flags, layers, SDK clients, results and ledgers (DT10 D2, PRD-08 section 7, ADR-0070 to ADR-0072).
-- Standard entity columns follow ADR-0003 on `experiment` and `flag`; enums are text plus CHECK.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE experiments.layer (
    id uuid PRIMARY KEY,
    key text NOT NULL UNIQUE CHECK (key ~ '^[a-z0-9][a-z0-9-]{1,63}$'),
    salt text NOT NULL CHECK (salt ~ '^[0-9a-f]{16}$'),
    property_id bigint NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE experiments.audience (
    id uuid PRIMARY KEY,
    name text NOT NULL CHECK (char_length(name) BETWEEN 1 AND 100),
    property_id bigint NOT NULL,
    condition jsonb NOT NULL DEFAULT '{}',
    created_by uuid NOT NULL REFERENCES identity."user" (id),
    created_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (property_id, name)
);

CREATE TABLE experiments.attribute (
    id uuid PRIMARY KEY,
    property_id bigint NOT NULL,
    name text NOT NULL CHECK (name ~ '^[a-z][a-z0-9_]{0,63}$'),
    type text NOT NULL CHECK (type IN ('string', 'number', 'boolean', 'version', 'string_array', 'number_array')),
    source text NOT NULL CHECK (source IN ('builtin', 'custom')),
    pii boolean NOT NULL DEFAULT false,
    created_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (property_id, name)
);

CREATE TABLE experiments.flag (
    id uuid PRIMARY KEY,
    number bigint NOT NULL UNIQUE,
    version bigint NOT NULL DEFAULT 1,
    visibility text NOT NULL DEFAULT 'org' CHECK (visibility IN ('org', 'restricted')),
    acl_principals uuid[] NOT NULL DEFAULT '{}',
    data_class text,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    created_by uuid NOT NULL REFERENCES identity."user" (id),
    updated_by uuid NOT NULL REFERENCES identity."user" (id),
    created_via jsonb NOT NULL,
    updated_via jsonb NOT NULL,
    archived_at timestamptz,
    deleted_at timestamptz,
    key text NOT NULL UNIQUE CHECK (key ~ '^[a-z0-9][a-z0-9-]{1,63}$'),
    description text NOT NULL DEFAULT '',
    type text NOT NULL CHECK (type IN ('boolean', 'string', 'number', 'json')),
    default_value jsonb NOT NULL,
    owner_id uuid REFERENCES identity."user" (id),
    linked_task_id uuid,
    state text NOT NULL DEFAULT 'active' CHECK (state IN ('active', 'archived')),
    browser_visible boolean NOT NULL DEFAULT false,
    last_changed_at timestamptz NOT NULL DEFAULT now(),
    stale_notified_at timestamptz
);
CREATE INDEX flag_owner ON experiments.flag (owner_id) WHERE deleted_at IS NULL;

CREATE TABLE experiments.flag_environment (
    flag_id uuid NOT NULL REFERENCES experiments.flag (id),
    environment text NOT NULL CHECK (environment ~ '^[a-z][a-z0-9_-]{0,31}$'),
    killed_at timestamptz,
    killed_by uuid REFERENCES identity."user" (id),
    kill_value jsonb,
    kill_reason text,
    PRIMARY KEY (flag_id, environment)
);

CREATE TABLE experiments.experiment (
    id uuid PRIMARY KEY,
    number bigint NOT NULL UNIQUE,
    version bigint NOT NULL DEFAULT 1,
    visibility text NOT NULL DEFAULT 'org' CHECK (visibility IN ('org', 'restricted')),
    acl_principals uuid[] NOT NULL DEFAULT '{}',
    data_class text,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    created_by uuid NOT NULL REFERENCES identity."user" (id),
    updated_by uuid NOT NULL REFERENCES identity."user" (id),
    created_via jsonb NOT NULL,
    updated_via jsonb NOT NULL,
    archived_at timestamptz,
    deleted_at timestamptz,
    title text NOT NULL CHECK (char_length(title) BETWEEN 1 AND 200),
    status text NOT NULL DEFAULT 'draft' CHECK (status IN ('draft', 'review', 'running', 'stopped', 'decided', 'archived')),
    review_state text CHECK (review_state IN ('pending', 'approved', 'rejected')),
    rejection_reason text,
    origin_task_id uuid NOT NULL,
    origin_task_key text NOT NULL,
    tombstone_origin_ref text,
    owner_id uuid NOT NULL REFERENCES identity."user" (id),
    ai_drafted boolean NOT NULL DEFAULT false,
    surface text NOT NULL CHECK (surface IN ('web', 'product')),
    property_id bigint,
    property_slug text,
    environment text NOT NULL DEFAULT 'production',
    unit_type text NOT NULL CHECK (unit_type IN ('visitor', 'user', 'account')),
    delivery text CHECK (delivery IN ('server_render', 'client_side', 'server_sdk')),
    hypothesis text NOT NULL DEFAULT '',
    flag_id uuid REFERENCES experiments.flag (id),
    layer_id uuid REFERENCES experiments.layer (id),
    layer_start numeric CHECK (layer_start >= 0 AND layer_start <= 1),
    layer_end numeric CHECK (layer_end >= 0 AND layer_end <= 1),
    audience_id uuid REFERENCES experiments.audience (id),
    condition jsonb,
    coverage numeric NOT NULL DEFAULT 1 CHECK (coverage >= 0 AND coverage <= 1),
    salt text CHECK (salt ~ '^[0-9a-f]{16}$'),
    hash_version bigint NOT NULL DEFAULT 2 CHECK (hash_version = 2),
    sticky_bucketing boolean NOT NULL DEFAULT false,
    phase bigint NOT NULL DEFAULT 0 CHECK (phase >= 0),
    start_at timestamptz,
    started_at timestamptz,
    planned_end_at timestamptz,
    stopped_at timestamptz,
    stop_reason text CHECK (stop_reason IN ('reached_plan', 'end_date', 'guardrail', 'srm', 'invalid', 'business')),
    stopped_reason_text text,
    planned_units_per_arm bigint CHECK (planned_units_per_arm > 0),
    mde_rel numeric CHECK (mde_rel > 0),
    alpha numeric NOT NULL DEFAULT 0.05 CHECK (alpha > 0 AND alpha < 1),
    power numeric NOT NULL DEFAULT 0.8 CHECK (power > 0 AND power < 1),
    max_duration_days bigint NOT NULL DEFAULT 42 CHECK (max_duration_days > 0),
    results_mode text NOT NULL DEFAULT 'automatic' CHECK (results_mode IN ('automatic', 'manual')),
    analysis_mode text NOT NULL DEFAULT 'fixed' CHECK (analysis_mode IN ('fixed', 'sequential')),
    cuped boolean NOT NULL DEFAULT false,
    auto_stop_on_breach boolean NOT NULL DEFAULT false,
    price_change boolean NOT NULL DEFAULT false,
    price_signoff_by uuid REFERENCES identity."user" (id),
    price_signoff_at timestamptz,
    overlap_ok boolean NOT NULL DEFAULT false,
    consent_option text NOT NULL DEFAULT 'not_enrolled',
    approved_by uuid REFERENCES identity."user" (id),
    approved_at timestamptz,
    start_blocked_reason text,
    removal_task_key text,
    removal_waived_reason text,
    health jsonb,
    health_at timestamptz,
    refresh_requested_at timestamptz,
    CHECK (layer_start IS NULL OR layer_end IS NULL OR layer_start < layer_end)
);
CREATE INDEX experiment_status ON experiments.experiment (status) WHERE deleted_at IS NULL;
CREATE INDEX experiment_owner ON experiments.experiment (owner_id) WHERE deleted_at IS NULL;
CREATE INDEX experiment_origin_task ON experiments.experiment (origin_task_id);
CREATE INDEX experiment_flag ON experiments.experiment (flag_id);

CREATE TABLE experiments.variant (
    id uuid PRIMARY KEY,
    experiment_id uuid NOT NULL REFERENCES experiments.experiment (id),
    idx bigint NOT NULL CHECK (idx BETWEEN 0 AND 3),
    key text NOT NULL CHECK (key IN ('A', 'B', 'C', 'D')),
    name text NOT NULL CHECK (char_length(name) BETWEEN 1 AND 100),
    description text NOT NULL DEFAULT '',
    weight numeric NOT NULL CHECK (weight >= 0 AND weight <= 1),
    is_control boolean NOT NULL DEFAULT false,
    flag_value jsonb,
    asset_ids uuid[] NOT NULL DEFAULT '{}',
    qa_checked_at timestamptz,
    qa_checked_by uuid REFERENCES identity."user" (id),
    UNIQUE (experiment_id, idx),
    UNIQUE (experiment_id, key)
);
CREATE UNIQUE INDEX one_control_variant ON experiments.variant (experiment_id) WHERE is_control;

CREATE TABLE experiments.experiment_metric (
    id uuid PRIMARY KEY,
    experiment_id uuid NOT NULL REFERENCES experiments.experiment (id),
    metric_key text,
    metric_version bigint,
    metric_name text NOT NULL CHECK (char_length(metric_name) BETWEEN 1 AND 200),
    metric_unit text,
    metric_type text,
    role text NOT NULL CHECK (role IN ('primary', 'secondary', 'guardrail')),
    direction text NOT NULL DEFAULT 'increase' CHECK (direction IN ('increase', 'decrease')),
    ni_margin numeric NOT NULL DEFAULT 0.02 CHECK (ni_margin >= 0),
    capping jsonb,
    free_text boolean NOT NULL DEFAULT false,
    position bigint NOT NULL DEFAULT 0
);
CREATE INDEX experiment_metric_experiment ON experiments.experiment_metric (experiment_id);
CREATE UNIQUE INDEX one_primary_metric ON experiments.experiment_metric (experiment_id) WHERE role = 'primary';

CREATE TABLE experiments.phase (
    experiment_id uuid NOT NULL REFERENCES experiments.experiment (id),
    n bigint NOT NULL CHECK (n >= 1),
    started_at timestamptz NOT NULL,
    ended_at timestamptz,
    weights jsonb NOT NULL,
    coverage numeric NOT NULL CHECK (coverage >= 0 AND coverage <= 1),
    targeting_hash text,
    salt text NOT NULL CHECK (salt ~ '^[0-9a-f]{16}$'),
    reason text,
    PRIMARY KEY (experiment_id, n)
);

CREATE TABLE experiments.replan (
    id uuid PRIMARY KEY,
    experiment_id uuid NOT NULL REFERENCES experiments.experiment (id),
    declared_at timestamptz NOT NULL DEFAULT now(),
    declared_by uuid NOT NULL REFERENCES identity."user" (id),
    old_units bigint,
    new_units bigint NOT NULL CHECK (new_units > 0),
    reason text NOT NULL,
    last_snapshot_viewed_at timestamptz
);
CREATE INDEX replan_experiment ON experiments.replan (experiment_id);

CREATE TABLE experiments.dependency (
    experiment_id uuid NOT NULL REFERENCES experiments.experiment (id),
    starts_after_id uuid NOT NULL REFERENCES experiments.experiment (id),
    PRIMARY KEY (experiment_id, starts_after_id),
    CHECK (experiment_id <> starts_after_id)
);

CREATE TABLE experiments.layer_allocation (
    layer_id uuid NOT NULL REFERENCES experiments.layer (id),
    experiment_id uuid NOT NULL REFERENCES experiments.experiment (id),
    range_start numeric NOT NULL CHECK (range_start >= 0 AND range_start <= 1),
    range_end numeric NOT NULL CHECK (range_end >= 0 AND range_end <= 1),
    PRIMARY KEY (layer_id, experiment_id),
    CHECK (range_start < range_end)
);

CREATE TABLE experiments.result_snapshot (
    id uuid PRIMARY KEY,
    experiment_id uuid NOT NULL REFERENCES experiments.experiment (id),
    phase bigint NOT NULL DEFAULT 1,
    computed_at timestamptz NOT NULL,
    data_through timestamptz,
    kind text NOT NULL CHECK (kind IN ('scheduled', 'on_demand', 'final', 'decision_grade', 'manual')),
    stats jsonb NOT NULL,
    inputs jsonb,
    metric_versions jsonb,
    srm_p double precision,
    engine_version text,
    query_hash text,
    decision_grade boolean NOT NULL DEFAULT false,
    viewed_at timestamptz
);
CREATE INDEX result_snapshot_experiment ON experiments.result_snapshot (experiment_id, computed_at DESC);

CREATE TABLE experiments.decision (
    id uuid PRIMARY KEY,
    experiment_id uuid NOT NULL REFERENCES experiments.experiment (id),
    outcome text NOT NULL CHECK (outcome IN ('ship', 'rollback', 'iterate')),
    variant_key text CHECK (variant_key IN ('A', 'B', 'C', 'D')),
    rationale text NOT NULL CHECK (char_length(rationale) >= 1),
    decided_by uuid NOT NULL REFERENCES identity."user" (id),
    decided_at timestamptz NOT NULL DEFAULT now(),
    meeting_ref text,
    note_ref text,
    decision_grade_snapshot_id uuid REFERENCES experiments.result_snapshot (id),
    latest_snapshot_id uuid REFERENCES experiments.result_snapshot (id),
    early_decision_reason text,
    replanned_after_view boolean NOT NULL DEFAULT false
);
CREATE INDEX decision_experiment ON experiments.decision (experiment_id);

CREATE TABLE experiments.alert (
    id uuid PRIMARY KEY,
    experiment_id uuid NOT NULL REFERENCES experiments.experiment (id),
    kind text NOT NULL CHECK (kind IN ('srm', 'guardrail', 'end_date', 'sample_reached', 'exposure_gap', 'crossover', 'handoff_mismatch')),
    opened_at timestamptz NOT NULL DEFAULT now(),
    resolved_at timestamptz,
    detail jsonb,
    ack_by uuid REFERENCES identity."user" (id),
    ack_at timestamptz,
    ack_reason text
);
CREATE UNIQUE INDEX one_open_alert ON experiments.alert (experiment_id, kind) WHERE resolved_at IS NULL;
CREATE INDEX alert_experiment ON experiments.alert (experiment_id);

CREATE TABLE experiments.flag_rule (
    id uuid PRIMARY KEY,
    flag_id uuid NOT NULL REFERENCES experiments.flag (id),
    environment text NOT NULL,
    position bigint NOT NULL CHECK (position >= 0),
    kind text NOT NULL CHECK (kind IN ('force', 'rollout', 'experiment')),
    condition jsonb,
    value jsonb,
    coverage numeric CHECK (coverage >= 0 AND coverage <= 1),
    experiment_id uuid REFERENCES experiments.experiment (id),
    UNIQUE (flag_id, environment, position)
);

CREATE TABLE experiments.flag_change (
    id uuid PRIMARY KEY,
    flag_id uuid NOT NULL REFERENCES experiments.flag (id),
    environment text,
    before jsonb,
    after jsonb,
    changed_by uuid NOT NULL REFERENCES identity."user" (id),
    changed_via jsonb NOT NULL,
    reason text,
    at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX flag_change_flag ON experiments.flag_change (flag_id, at DESC);

CREATE TABLE experiments.sdk_client (
    id uuid PRIMARY KEY,
    client_key text NOT NULL UNIQUE CHECK (client_key ~ '^sdk-[0-9a-f]{16}$'),
    property_id bigint NOT NULL,
    environment text NOT NULL,
    kind text NOT NULL CHECK (kind IN ('browser', 'server')),
    revoked_at timestamptz,
    created_at timestamptz NOT NULL DEFAULT now()
);
-- One active client per property, environment and kind; a revoked one can be replaced.
CREATE UNIQUE INDEX one_active_sdk_client ON experiments.sdk_client (property_id, environment, kind)
    WHERE revoked_at IS NULL;

CREATE TABLE experiments.payload (
    client_id uuid NOT NULL REFERENCES experiments.sdk_client (id),
    version bigint NOT NULL CHECK (version >= 1),
    body jsonb NOT NULL,
    etag text NOT NULL,
    sha256 text NOT NULL CHECK (sha256 ~ '^[0-9a-f]{64}$'),
    created_at timestamptz NOT NULL DEFAULT now(),
    published_at timestamptz,
    PRIMARY KEY (client_id, version)
);

CREATE TABLE experiments.property_aa (
    property_id bigint PRIMARY KEY,
    status text NOT NULL CHECK (status IN ('none', 'running', 'passed', 'waived')),
    experiment_id uuid REFERENCES experiments.experiment (id),
    waiver_reason text,
    by uuid REFERENCES identity."user" (id),
    at timestamptz,
    CHECK (status <> 'waived' OR waiver_reason IS NOT NULL)
);

CREATE TABLE experiments.apply_ledger (
    proposal_id uuid NOT NULL,
    operation text NOT NULL,
    fenced_through bigint NOT NULL DEFAULT 0,
    result jsonb,
    PRIMARY KEY (proposal_id, operation)
);

CREATE TABLE experiments.tool_request (
    actor_key text NOT NULL,
    idempotency_key text NOT NULL,
    tool text NOT NULL,
    request_hash text NOT NULL,
    result jsonb NOT NULL,
    created_at timestamptz NOT NULL,
    PRIMARY KEY (actor_key, idempotency_key)
);
CREATE INDEX tool_request_created_at ON experiments.tool_request (created_at);

CREATE TABLE experiments.processed_event (
    consumer text NOT NULL,
    event_id uuid NOT NULL,
    processed_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (consumer, event_id)
);

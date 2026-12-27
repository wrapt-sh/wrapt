-- create_crm: pipeline, companies, persons, deals, matching, timeline and ledgers (CC4 D2, ADR-0080 to ADR-0082).
-- Standard entity columns follow ADR-0003; CRM entities are `org`, PII is field-level (PRD-10 section 11).
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE crm.pipeline (
    id uuid PRIMARY KEY,
    slug text NOT NULL UNIQUE CHECK (slug ~ '^[a-z0-9][a-z0-9-]{0,63}$'),
    name text NOT NULL CHECK (char_length(name) BETWEEN 1 AND 100),
    value_mode text NOT NULL CHECK (value_mode IN ('manual', 'per_unit')),
    unit_field_key text,
    unit_price_cents bigint CHECK (unit_price_cents >= 0),
    currency text NOT NULL DEFAULT 'USD' CHECK (currency ~ '^[A-Z]{3}$'),
    lost_reasons text[] NOT NULL DEFAULT '{}',
    lead_user_id uuid REFERENCES identity."user" (id),
    archived_at timestamptz,
    version bigint NOT NULL DEFAULT 1,
    CONSTRAINT pipeline_per_unit_check CHECK (value_mode <> 'per_unit' OR (unit_field_key IS NOT NULL AND unit_price_cents IS NOT NULL))
);

CREATE TABLE crm.stage (
    id uuid PRIMARY KEY,
    pipeline_id uuid NOT NULL REFERENCES crm.pipeline (id),
    key text NOT NULL CHECK (key ~ '^[a-z][a-z0-9_]{0,31}$'),
    name text NOT NULL CHECK (char_length(name) BETWEEN 1 AND 40),
    position bigint NOT NULL CHECK (position >= 0),
    kind text NOT NULL CHECK (kind IN ('open', 'won', 'lost')),
    UNIQUE (pipeline_id, key),
    UNIQUE (pipeline_id, position)
);

CREATE TABLE crm.company (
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
    name text NOT NULL CHECK (char_length(name) BETWEEN 1 AND 200),
    status text NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'hidden', 'merged')),
    merged_into_id uuid REFERENCES crm.company (id),
    owner_id uuid REFERENCES identity."user" (id),
    website text,
    source text,
    origin text NOT NULL CHECK (origin IN ('manual', 'meeting', 'loop', 'import', 'product', 'stripe', 'web_form')),
    relationship text CHECK (relationship IN ('customer', 'prospect', 'partner', 'vendor', 'investor', 'other')),
    custom jsonb NOT NULL DEFAULT '{}' CHECK (octet_length(custom::text) <= 16384)
);
CREATE INDEX company_name_trgm ON crm.company USING gin (lower(name) public.gin_trgm_ops);
CREATE INDEX company_custom ON crm.company USING gin (custom jsonb_path_ops);
CREATE INDEX company_owner ON crm.company (owner_id) WHERE deleted_at IS NULL;
CREATE INDEX company_deleted ON crm.company (deleted_at) WHERE deleted_at IS NOT NULL;

CREATE TABLE crm.company_domain (
    domain text PRIMARY KEY,
    company_id uuid NOT NULL REFERENCES crm.company (id),
    is_primary boolean NOT NULL DEFAULT false,
    source text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now()
);
CREATE UNIQUE INDEX one_primary_domain ON crm.company_domain (company_id) WHERE is_primary;
CREATE INDEX company_domain_company ON crm.company_domain (company_id);

CREATE TABLE crm.person (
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
    full_name text CHECK (char_length(full_name) BETWEEN 1 AND 200),
    phone text,
    linkedin_url text,
    title text,
    status text NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'merged', 'erased')),
    merged_into_id uuid REFERENCES crm.person (id),
    origin text NOT NULL CHECK (origin IN ('manual', 'meeting', 'loop', 'import', 'product', 'stripe', 'web_form')),
    custom jsonb NOT NULL DEFAULT '{}' CHECK (octet_length(custom::text) <= 16384),
    last_seen_at timestamptz NOT NULL DEFAULT now(),
    last_meeting_ref text,
    last_meeting_at timestamptz,
    CONSTRAINT person_erased_check CHECK (status <> 'erased' OR (full_name IS NULL AND phone IS NULL AND linkedin_url IS NULL))
);
CREATE INDEX person_name_trgm ON crm.person USING gin (lower(full_name) public.gin_trgm_ops);
CREATE INDEX person_last_seen ON crm.person (last_seen_at) WHERE deleted_at IS NULL;

CREATE TABLE crm.person_email (
    email text PRIMARY KEY,
    match_key text NOT NULL,
    person_id uuid NOT NULL REFERENCES crm.person (id),
    is_primary boolean NOT NULL DEFAULT false,
    source text NOT NULL
);
CREATE UNIQUE INDEX one_primary_email ON crm.person_email (person_id) WHERE is_primary;
CREATE INDEX person_email_match_key ON crm.person_email (match_key);
CREATE INDEX person_email_person ON crm.person_email (person_id);

CREATE TABLE crm.affiliation (
    person_id uuid NOT NULL REFERENCES crm.person (id),
    company_id uuid NOT NULL REFERENCES crm.company (id),
    title text,
    is_current boolean NOT NULL DEFAULT true,
    is_primary_contact boolean NOT NULL DEFAULT false,
    source text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (person_id, company_id)
);
CREATE UNIQUE INDEX one_primary_contact ON crm.affiliation (company_id) WHERE is_primary_contact;
CREATE INDEX affiliation_company ON crm.affiliation (company_id);

CREATE TABLE crm.deal (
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
    company_id uuid NOT NULL REFERENCES crm.company (id),
    pipeline_id uuid NOT NULL REFERENCES crm.pipeline (id),
    stage_id uuid NOT NULL REFERENCES crm.stage (id),
    rank text COLLATE "C" NOT NULL,
    status text NOT NULL DEFAULT 'open' CHECK (status IN ('open', 'won', 'lost', 'merged')),
    owner_id uuid REFERENCES identity."user" (id),
    source text,
    value_cents bigint CHECK (value_cents >= 0),
    value_is_manual boolean NOT NULL DEFAULT false,
    next_action_task_id uuid,
    next_action_kind text CHECK (next_action_kind IN ('follow_up', 'meeting')),
    next_action_due date,
    next_action_key text,
    next_action_suggested boolean NOT NULL DEFAULT false,
    no_next_action_since timestamptz,
    no_next_action_notified_at timestamptz,
    stage_entered_at timestamptz NOT NULL,
    closed_at timestamptz,
    lost_reason text CHECK (char_length(lost_reason) <= 200),
    custom jsonb NOT NULL DEFAULT '{}' CHECK (octet_length(custom::text) <= 16384),
    CONSTRAINT deal_closed_check CHECK ((status IN ('won', 'lost')) = (closed_at IS NOT NULL)),
    CONSTRAINT deal_lost_reason_status_check CHECK (lost_reason IS NULL OR status = 'lost')
);
CREATE UNIQUE INDEX one_open_deal ON crm.deal (company_id, pipeline_id) WHERE status = 'open' AND deleted_at IS NULL;
CREATE INDEX deal_board ON crm.deal (pipeline_id, stage_id, rank) WHERE status = 'open' AND deleted_at IS NULL;
CREATE UNIQUE INDEX deal_stage_rank ON crm.deal (stage_id, rank) WHERE status = 'open' AND deleted_at IS NULL;
CREATE INDEX deal_closed ON crm.deal (pipeline_id, closed_at DESC) WHERE status IN ('won', 'lost') AND deleted_at IS NULL;
CREATE INDEX deal_company ON crm.deal (company_id);
CREATE INDEX deal_owner ON crm.deal (owner_id) WHERE deleted_at IS NULL;
CREATE INDEX deal_deleted ON crm.deal (deleted_at) WHERE deleted_at IS NOT NULL;

CREATE TABLE crm.custom_field_def (
    id uuid PRIMARY KEY,
    entity_type text NOT NULL CHECK (entity_type IN ('company', 'deal', 'person')),
    key text NOT NULL,
    label text NOT NULL,
    type text NOT NULL,
    options jsonb NOT NULL DEFAULT '{}',
    required boolean NOT NULL DEFAULT false,
    position bigint NOT NULL,
    archived_at timestamptz,
    UNIQUE (entity_type, key)
);

CREATE TABLE crm.field_source (
    entity_id uuid NOT NULL,
    field_key text NOT NULL,
    source_kind text NOT NULL CHECK (source_kind IN ('user', 'import', 'loop', 'vendor', 'system')),
    source_ref text,
    confidence real,
    evidence jsonb,
    observed_at timestamptz,
    applied_at timestamptz NOT NULL,
    applied_by jsonb NOT NULL,
    proposal_ref text,
    PRIMARY KEY (entity_id, field_key)
);

CREATE TABLE crm.domain_rule (
    pattern text PRIMARY KEY,
    kind text NOT NULL CHECK (kind IN ('free_mail', 'disposable', 'internal', 'ignored')),
    source text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    created_by uuid REFERENCES identity."user" (id)
);

CREATE TABLE crm.match_override (
    id uuid PRIMARY KEY,
    subject_kind text NOT NULL CHECK (subject_kind IN ('email', 'domain', 'meeting')),
    subject_key text NOT NULL,
    target_ref text,
    created_by uuid NOT NULL REFERENCES identity."user" (id),
    created_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (subject_kind, subject_key)
);

CREATE TABLE crm.match_decision (
    id uuid PRIMARY KEY,
    subject_kind text NOT NULL CHECK (subject_kind IN ('email', 'domain', 'meeting')),
    subject_key text NOT NULL,
    caller text NOT NULL,
    caller_ref text,
    result_ref text,
    rule text NOT NULL,
    at timestamptz NOT NULL
);
CREATE INDEX match_decision_subject ON crm.match_decision (subject_kind, subject_key, at DESC);

CREATE TABLE crm.company_suggestion (
    domain text PRIMARY KEY,
    derived_name text NOT NULL,
    state text NOT NULL DEFAULT 'open' CHECK (state IN ('open', 'added', 'ignored')),
    recipients uuid[] NOT NULL DEFAULT '{}',
    first_caller_ref text,
    created_at timestamptz NOT NULL,
    decided_at timestamptz,
    decided_by uuid REFERENCES identity."user" (id),
    company_id uuid REFERENCES crm.company (id)
);

CREATE TABLE crm.meeting_state (
    meeting_id uuid PRIMARY KEY,
    meeting_ref text NOT NULL,
    version bigint NOT NULL,
    state text NOT NULL CHECK (state IN ('scheduled', 'held', 'cancelled')),
    private boolean NOT NULL DEFAULT false,
    starts_at timestamptz,
    updated_at timestamptz NOT NULL
);

CREATE TABLE crm.linked_task (
    task_id uuid PRIMARY KEY,
    task_key text NOT NULL,
    company_id uuid NOT NULL REFERENCES crm.company (id),
    deal_id uuid REFERENCES crm.deal (id),
    via text NOT NULL CHECK (via IN ('source', 'company_field')),
    next_action_kind text CHECK (next_action_kind IN ('follow_up', 'meeting')),
    status text NOT NULL,
    suggested boolean NOT NULL DEFAULT false,
    due_date date,
    assignee_id uuid,
    task_version bigint NOT NULL,
    set_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL
);
CREATE INDEX linked_task_company ON crm.linked_task (company_id);
CREATE INDEX linked_task_deal ON crm.linked_task (deal_id) WHERE deal_id IS NOT NULL;

CREATE TABLE crm.timeline_item (
    id uuid PRIMARY KEY,
    company_id uuid NOT NULL REFERENCES crm.company (id),
    deal_id uuid,
    person_id uuid,
    occurred_at timestamptz NOT NULL,
    kind text NOT NULL,
    source_module text NOT NULL,
    subject_ref text,
    visibility_ref text NOT NULL,
    visibility_entity_id uuid NOT NULL,
    data_class text,
    dedupe_key text NOT NULL UNIQUE,
    payload jsonb NOT NULL,
    signal_rule_key text,
    severity text,
    acknowledged_at timestamptz,
    acknowledged_by jsonb,
    updated_at timestamptz NOT NULL
);
CREATE INDEX tl_company ON crm.timeline_item (company_id, occurred_at DESC, id DESC);
CREATE INDEX tl_signals ON crm.timeline_item (occurred_at DESC) WHERE signal_rule_key IS NOT NULL;

CREATE TABLE crm.company_summary (
    company_id uuid PRIMARY KEY REFERENCES crm.company (id),
    last_activity_at timestamptz,
    last_meeting_at timestamptz,
    next_meeting_at timestamptz,
    refreshed_at timestamptz NOT NULL
);

CREATE TABLE crm.erased_identifier (
    key_hash bytea PRIMARY KEY,
    erased_at timestamptz NOT NULL
);

CREATE TABLE crm.erasure_key (
    id bigint PRIMARY KEY CHECK (id = 1),
    key bytea NOT NULL CHECK (octet_length(key) = 32)
);

CREATE TABLE crm.apply_ledger (
    proposal_id uuid NOT NULL,
    operation text NOT NULL,
    fenced_through bigint NOT NULL DEFAULT 0,
    result jsonb,
    PRIMARY KEY (proposal_id, operation)
);

CREATE TABLE crm.tool_request (
    actor_key text NOT NULL,
    idempotency_key text NOT NULL,
    tool text NOT NULL,
    request_hash text NOT NULL,
    result jsonb NOT NULL,
    created_at timestamptz NOT NULL,
    PRIMARY KEY (actor_key, idempotency_key)
);
CREATE INDEX tool_request_created_at ON crm.tool_request (created_at);

CREATE TABLE crm.processed_event (
    consumer text NOT NULL,
    event_id uuid NOT NULL,
    processed_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (consumer, event_id)
);

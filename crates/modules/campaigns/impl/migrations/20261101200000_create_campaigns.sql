-- squawk-ignore-file prefer-bigint-over-int
-- create_campaigns: the tables of the Campaigns module (CM1; ADR-0104, ADR-0003).
-- Campaigns and their team, versioned goals, readouts, lead links, tracked links, self-report
-- aliases, manual spend, the task index, type templates, the agent audit and the apply ledger.
-- Partner tables (CM4) are not created here. No enums, functions or triggers: states are
-- text + CHECK. Money is bigint minor units + ISO 4217 currency.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE campaigns.template (
    id uuid PRIMARY KEY,
    type text NOT NULL CHECK (type IN ('thought_leadership', 'paid_ads', 'webinar', 'event', 'outreach', 'content', 'partnership', 'pr', 'launch', 'referral', 'other')),
    label text NOT NULL CHECK (char_length(label) BETWEEN 1 AND 100),
    channels text[] NOT NULL DEFAULT '{}',
    goal_suggestion jsonb,
    milestone_tasks jsonb NOT NULL DEFAULT '[]',
    sections jsonb NOT NULL DEFAULT '[]',
    built_in boolean NOT NULL DEFAULT false,
    created_at timestamptz NOT NULL
);

CREATE UNIQUE INDEX template_built_in_type ON campaigns.template (type) WHERE built_in;

CREATE TABLE campaigns.campaign (
    id uuid PRIMARY KEY,
    number bigint NOT NULL UNIQUE,
    version bigint NOT NULL DEFAULT 1,
    slug text NOT NULL CHECK (slug ~ '^[a-z0-9-]{3,40}$'),
    name text NOT NULL CHECK (char_length(name) BETWEEN 1 AND 200),
    type text NOT NULL CHECK (type IN ('thought_leadership', 'paid_ads', 'webinar', 'event', 'outreach', 'content', 'partnership', 'pr', 'launch', 'referral', 'other')),
    status text NOT NULL DEFAULT 'draft' CHECK (status IN ('draft', 'planned', 'live', 'paused', 'stopped', 'completed', 'measuring', 'closed')),
    owner_id uuid NOT NULL REFERENCES identity."user" (id),
    visibility text NOT NULL DEFAULT 'org' CHECK (visibility IN ('org', 'restricted')),
    acl_principals uuid[] NOT NULL DEFAULT '{}',
    data_class text,
    start_date date,
    end_date date,
    budget_planned_minor bigint CHECK (budget_planned_minor >= 0),
    budget_currency text CHECK (budget_currency ~ '^[A-Z]{3}$'),
    audience text NOT NULL DEFAULT '' CHECK (char_length(audience) <= 2000),
    channels text[] NOT NULL DEFAULT '{}',
    description jsonb,
    links jsonb NOT NULL DEFAULT '[]',
    template_id uuid REFERENCES campaigns.template (id),
    launched_at timestamptz,
    stopped_at timestamptz,
    stop_reason text CHECK (stop_reason IN ('goal_met_early', 'not_performing', 'budget', 'out_of_capacity', 'strategy_change', 'other')),
    stop_note text CHECK (char_length(stop_note) <= 2000),
    stop_by uuid REFERENCES identity."user" (id),
    paused_note text CHECK (char_length(paused_note) <= 2000),
    closed_at timestamptz,
    completed_at timestamptz,
    verdict jsonb,
    not_trackable_reason text CHECK (char_length(not_trackable_reason) <= 500),
    stop_cancel_pending boolean NOT NULL DEFAULT false,
    created_at timestamptz NOT NULL,
    created_by uuid NOT NULL REFERENCES identity."user" (id),
    created_via jsonb NOT NULL,
    updated_at timestamptz NOT NULL,
    updated_by uuid NOT NULL REFERENCES identity."user" (id),
    updated_via jsonb NOT NULL,
    archived_at timestamptz,
    deleted_at timestamptz,
    CONSTRAINT campaign_budget_check CHECK ((budget_planned_minor IS NULL) = (budget_currency IS NULL)),
    CONSTRAINT campaign_dates_check CHECK (end_date IS NULL OR start_date IS NULL OR end_date >= start_date)
);

CREATE UNIQUE INDEX campaign_slug ON campaigns.campaign (slug) WHERE deleted_at IS NULL;
CREATE INDEX campaign_owner ON campaigns.campaign (owner_id) WHERE deleted_at IS NULL;
CREATE INDEX campaign_status ON campaigns.campaign (status, updated_at DESC) WHERE deleted_at IS NULL;
CREATE INDEX campaign_acl ON campaigns.campaign USING gin (acl_principals);

CREATE TABLE campaigns.campaign_member (
    campaign_id uuid NOT NULL REFERENCES campaigns.campaign (id) ON DELETE CASCADE,
    user_id uuid NOT NULL REFERENCES identity."user" (id),
    role text NOT NULL DEFAULT 'team' CHECK (role IN ('team')),
    created_at timestamptz NOT NULL,
    created_by uuid NOT NULL REFERENCES identity."user" (id),
    PRIMARY KEY (campaign_id, user_id)
);

CREATE INDEX campaign_member_user ON campaigns.campaign_member (user_id);

-- Versions only grow; the latest version of a campaign is current, older ones stay (ADR-0104).
CREATE TABLE campaigns.goal (
    campaign_id uuid NOT NULL REFERENCES campaigns.campaign (id) ON DELETE CASCADE,
    version integer NOT NULL CHECK (version >= 1),
    metric_key text NOT NULL CHECK (metric_key ~ '^MET-[0-9]+$'),
    metric_version integer,
    model text NOT NULL CHECK (model IN ('first', 'influenced', 'last_non_direct', 'observational')),
    target double precision NOT NULL,
    direction text NOT NULL DEFAULT 'up' CHECK (direction IN ('up', 'down')),
    due_date date NOT NULL,
    window_days integer NOT NULL DEFAULT 30 CHECK (window_days IN (30, 90)),
    curve jsonb,
    secondary jsonb NOT NULL DEFAULT '[]',
    guardrails jsonb NOT NULL DEFAULT '[]',
    set_by uuid NOT NULL REFERENCES identity."user" (id),
    reason text CHECK (char_length(reason) <= 2000),
    set_at timestamptz NOT NULL,
    PRIMARY KEY (campaign_id, version)
);

-- `window` names one of the four derived readout windows, or `ad_hoc` (CM3a). A waiver is a row of
-- kind `waiver` that carries its reason in `text`; numbers and drafts arrive with CM3a.
CREATE TABLE campaigns.readout (
    id uuid PRIMARY KEY,
    campaign_id uuid NOT NULL REFERENCES campaigns.campaign (id) ON DELETE CASCADE,
    window_key text NOT NULL CHECK (window_key IN ('launch_30', 'launch_90', 'stop_30', 'stop_90', 'ad_hoc')),
    kind text NOT NULL CHECK (kind IN ('human', 'agent_draft', 'waiver')),
    taken_at timestamptz NOT NULL,
    data_through timestamptz,
    numbers jsonb,
    text jsonb,
    draft_verdict jsonb,
    author_id uuid NOT NULL REFERENCES identity."user" (id),
    created_at timestamptz NOT NULL
);

CREATE INDEX readout_campaign ON campaigns.readout (campaign_id, taken_at);
CREATE UNIQUE INDEX readout_window_once ON campaigns.readout (campaign_id, window_key)
    WHERE window_key <> 'ad_hoc' AND kind IN ('human', 'waiver');

CREATE TABLE campaigns.lead_link (
    id uuid PRIMARY KEY,
    campaign_id uuid NOT NULL REFERENCES campaigns.campaign (id) ON DELETE CASCADE,
    person_key text NOT NULL CHECK (person_key ~ '^P-[0-9]+$'),
    company_key text CHECK (company_key ~ '^C-[0-9]+$'),
    basis text NOT NULL CHECK (basis IN ('touch', 'self_reported', 'event_import', 'code', 'manual')),
    models text[] NOT NULL DEFAULT '{}',
    evidence jsonb NOT NULL DEFAULT '{}',
    created_by uuid REFERENCES identity."user" (id),
    created_at timestamptz NOT NULL,
    last_touch_at timestamptz,
    retracted_at timestamptz,
    retracted_by uuid REFERENCES identity."user" (id),
    retract_reason text CHECK (char_length(retract_reason) <= 2000)
);

CREATE UNIQUE INDEX lead_link_active ON campaigns.lead_link (campaign_id, person_key, basis) WHERE retracted_at IS NULL;
CREATE INDEX lead_link_person ON campaigns.lead_link (person_key);
CREATE INDEX lead_link_company ON campaigns.lead_link (company_key) WHERE company_key IS NOT NULL;

CREATE TABLE campaigns.tracked_link (
    id uuid PRIMARY KEY,
    campaign_id uuid NOT NULL REFERENCES campaigns.campaign (id) ON DELETE CASCADE,
    code text NOT NULL CHECK (code ~ '^[a-z0-9_-]{3,64}$'),
    destination_url text NOT NULL CHECK (char_length(destination_url) <= 2048),
    utm_source text NOT NULL,
    utm_medium text NOT NULL,
    utm_campaign text NOT NULL,
    utm_content text NOT NULL,
    utm_term text,
    channel text NOT NULL DEFAULT '',
    placement text NOT NULL DEFAULT '',
    partner_ref text,
    archived_at timestamptz,
    created_at timestamptz NOT NULL,
    created_by uuid NOT NULL REFERENCES identity."user" (id)
);

CREATE UNIQUE INDEX tracked_link_code ON campaigns.tracked_link (code);
CREATE INDEX tracked_link_campaign ON campaigns.tracked_link (campaign_id);

CREATE TABLE campaigns.self_report_alias (
    answer text NOT NULL CHECK (char_length(answer) BETWEEN 1 AND 200),
    campaign_id uuid NOT NULL REFERENCES campaigns.campaign (id) ON DELETE CASCADE,
    created_by uuid NOT NULL REFERENCES identity."user" (id),
    created_at timestamptz NOT NULL,
    PRIMARY KEY (answer, campaign_id)
);

CREATE TABLE campaigns.spend_entry (
    id uuid PRIMARY KEY,
    campaign_id uuid NOT NULL REFERENCES campaigns.campaign (id) ON DELETE CASCADE,
    spent_on date NOT NULL,
    amount_minor bigint NOT NULL CHECK (amount_minor >= 0),
    currency text NOT NULL CHECK (currency ~ '^[A-Z]{3}$'),
    channel text NOT NULL DEFAULT '',
    note text NOT NULL DEFAULT '' CHECK (char_length(note) <= 2000),
    invoice_url text CHECK (char_length(invoice_url) <= 2048),
    source text NOT NULL DEFAULT 'manual' CHECK (source IN ('manual', 'import')),
    import_run uuid,
    history jsonb NOT NULL DEFAULT '[]',
    version bigint NOT NULL DEFAULT 1,
    created_by uuid NOT NULL REFERENCES identity."user" (id),
    created_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL
);

CREATE INDEX spend_entry_campaign ON campaigns.spend_entry (campaign_id, spent_on);

-- Rows are kept only while the task's `source.ref` is a campaign key; a task has one source.
CREATE TABLE campaigns.task_index (
    task_key text PRIMARY KEY,
    task_id uuid NOT NULL,
    campaign_id uuid NOT NULL REFERENCES campaigns.campaign (id) ON DELETE CASCADE,
    title text NOT NULL,
    status text NOT NULL,
    owner_id uuid,
    due_date date,
    task_version bigint NOT NULL,
    updated_at timestamptz NOT NULL
);

CREATE INDEX task_index_campaign ON campaigns.task_index (campaign_id);

CREATE TABLE campaigns.agent_action (
    id uuid PRIMARY KEY,
    campaign_id uuid REFERENCES campaigns.campaign (id) ON DELETE SET NULL,
    action text NOT NULL,
    outcome text NOT NULL CHECK (outcome IN ('applied', 'proposed', 'refused')),
    proposal_key text,
    on_behalf_of uuid REFERENCES identity."user" (id),
    actor jsonb NOT NULL,
    created_at timestamptz NOT NULL
);

CREATE INDEX agent_action_created ON campaigns.agent_action (created_at);

CREATE TABLE campaigns.apply_ledger (
    proposal_id uuid NOT NULL,
    operation text NOT NULL,
    fenced_through bigint NOT NULL DEFAULT 0,
    result jsonb,
    PRIMARY KEY (proposal_id, operation)
);

CREATE TABLE campaigns.processed_event (
    consumer text NOT NULL,
    event_id uuid NOT NULL,
    processed_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (consumer, event_id)
);

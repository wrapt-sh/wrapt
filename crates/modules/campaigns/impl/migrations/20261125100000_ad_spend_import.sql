-- squawk-ignore-file prefer-bigint-over-int
-- ad_spend_import: the storage of the ad-spend import (CM6a; ADR-0108 section 5).
-- Expand only (ADR-0003): seven new tables
-- and one nullable column; an older binary (N-1) neither reads nor writes any of them, and its spend inserts
-- and selects keep working. Nothing is imported until an instance installs a connector plugin and an admin
-- switches an ad account on, so this migration changes no existing row.
--
-- `spend_entry.ad_spend_day_key` links an imported entry to its day: the text
-- `<platform_object.id>:<YYYY-MM-DD>` (the natural key of `ad_spend_day`, stable across versions, so a
-- restatement updates the same entry). One text column rather than two keeps the uniqueness one partial
-- index. Its unique index is built concurrently in the next file.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- An ad account of a platform, in one project. `status` is what the importer is allowed to do; it starts
-- `off` and only an admin switches it on. `connection_ref` is the integrations connection the account was
-- discovered through (an id, never a join: ADR-0002).
CREATE TABLE campaigns.ad_account (
    id uuid PRIMARY KEY,
    project_id uuid REFERENCES projects.project (id),
    connection_ref uuid NOT NULL,
    platform text NOT NULL CHECK (platform IN ('meta', 'google', 'linkedin')),
    platform_account_id text NOT NULL CHECK (char_length(platform_account_id) BETWEEN 1 AND 200),
    name text NOT NULL DEFAULT '' CHECK (char_length(name) <= 500),
    currency text NOT NULL CHECK (currency ~ '^[A-Z]{3}$'),
    timezone text NOT NULL CHECK (char_length(timezone) BETWEEN 1 AND 100),
    status text NOT NULL DEFAULT 'off' CHECK (status IN ('active', 'off', 'needs_reauth', 'unavailable', 'blocked_currency', 'needs_setup')),
    status_detail text NOT NULL DEFAULT '' CHECK (char_length(status_detail) <= 500),
    backfill_from date,
    backfill_cursor date,
    last_success_at timestamptz,
    token_expires_at timestamptz,
    created_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL
);

-- One row per (project, platform, platform account); a null project counts as one project.
CREATE UNIQUE INDEX ad_account_platform_account
    ON campaigns.ad_account (coalesce(project_id, '00000000-0000-0000-0000-000000000000'::uuid), platform, platform_account_id);
CREATE INDEX ad_account_project ON campaigns.ad_account (project_id);
CREATE INDEX ad_account_status ON campaigns.ad_account (status);

-- A campaign or ad set of the platform, with the UTM values its ads carry and where it stands in mapping.
CREATE TABLE campaigns.platform_object (
    id uuid PRIMARY KEY,
    ad_account_id uuid NOT NULL REFERENCES campaigns.ad_account (id) ON DELETE CASCADE,
    platform_object_id text NOT NULL CHECK (char_length(platform_object_id) BETWEEN 1 AND 200),
    kind text NOT NULL CHECK (kind IN ('campaign', 'adset')),
    name text NOT NULL DEFAULT '' CHECK (char_length(name) <= 500),
    parent_id uuid REFERENCES campaigns.platform_object (id) ON DELETE SET NULL,
    utm_values text[] NOT NULL DEFAULT '{}',
    mapping_state text NOT NULL DEFAULT 'unmapped' CHECK (mapping_state IN ('unmapped', 'mapped', 'ambiguous', 'ignored')),
    ignore_reason text CHECK (char_length(ignore_reason) <= 500),
    first_seen_at timestamptz NOT NULL,
    last_seen_at timestamptz NOT NULL,
    UNIQUE (ad_account_id, platform_object_id),
    CHECK (mapping_state <> 'ignored' OR ignore_reason IS NOT NULL)
);

CREATE INDEX platform_object_parent ON campaigns.platform_object (parent_id) WHERE parent_id IS NOT NULL;
CREATE INDEX platform_object_state ON campaigns.platform_object (ad_account_id, mapping_state);

-- The mapping of an object to a campaign: at most one per object. `how` is who decided: a person
-- (`manual`, never changed by a rule), the UTM rule or the naming rule.
CREATE TABLE campaigns.ad_mapping (
    id uuid PRIMARY KEY,
    platform_object_id uuid NOT NULL UNIQUE REFERENCES campaigns.platform_object (id) ON DELETE CASCADE,
    campaign_id uuid NOT NULL REFERENCES campaigns.campaign (id) ON DELETE CASCADE,
    how text NOT NULL CHECK (how IN ('manual', 'utm', 'naming')),
    created_by uuid REFERENCES identity."user" (id),
    created_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL,
    CHECK (how <> 'manual' OR created_by IS NOT NULL)
);

CREATE INDEX ad_mapping_campaign ON campaigns.ad_mapping (campaign_id);

-- One run of the importer for one account: requested by Campaigns, read by the connector, completed or
-- failed. Counts and the error code only: no token, no response body.
CREATE TABLE campaigns.import_run (
    id uuid PRIMARY KEY,
    ad_account_id uuid NOT NULL REFERENCES campaigns.ad_account (id) ON DELETE CASCADE,
    kind text NOT NULL CHECK (kind IN ('daily', 'backfill', 'resync', 'remap', 'monthly')),
    status text NOT NULL DEFAULT 'requested' CHECK (status IN ('requested', 'running', 'completed', 'failed')),
    window_from date NOT NULL,
    window_to date NOT NULL,
    local_date date,
    days_read bigint NOT NULL DEFAULT 0 CHECK (days_read >= 0),
    days_changed bigint NOT NULL DEFAULT 0 CHECK (days_changed >= 0),
    entries_written bigint NOT NULL DEFAULT 0 CHECK (entries_written >= 0),
    error_code text CHECK (char_length(error_code) <= 100),
    requested_by uuid REFERENCES identity."user" (id),
    requested_at timestamptz NOT NULL,
    started_at timestamptz,
    finished_at timestamptz,
    CHECK (window_to >= window_from)
);

CREATE INDEX import_run_account ON campaigns.import_run (ad_account_id, requested_at DESC);
-- At most one run per account and kind that is not finished (plan D3, dedupe).
CREATE UNIQUE INDEX import_run_open ON campaigns.import_run (ad_account_id, kind) WHERE status IN ('requested', 'running');

-- Days as they arrive page by page; nothing here is spend until the run's completion item promotes it.
CREATE TABLE campaigns.ad_stage_day (
    import_run_id uuid NOT NULL REFERENCES campaigns.import_run (id) ON DELETE CASCADE,
    platform_object_id uuid NOT NULL REFERENCES campaigns.platform_object (id) ON DELETE CASCADE,
    date date NOT NULL,
    amount_minor bigint NOT NULL CHECK (amount_minor >= 0),
    currency text NOT NULL CHECK (currency ~ '^[A-Z]{3}$'),
    impressions bigint NOT NULL DEFAULT 0 CHECK (impressions >= 0),
    clicks bigint NOT NULL DEFAULT 0 CHECK (clicks >= 0),
    staged_at timestamptz NOT NULL,
    PRIMARY KEY (import_run_id, platform_object_id, date)
);

CREATE INDEX ad_stage_day_object ON campaigns.ad_stage_day (platform_object_id);
CREATE INDEX ad_stage_day_staged ON campaigns.ad_stage_day (staged_at);

-- The versioned days: natural key (platform_object_id, date); a changed restatement is version n+1 and
-- supersedes n. A closed campaign is frozen: its restatements are stored with `campaign_frozen` and
-- `spend_entry` is not touched.
CREATE TABLE campaigns.ad_spend_day (
    id uuid PRIMARY KEY,
    platform_object_id uuid NOT NULL REFERENCES campaigns.platform_object (id) ON DELETE CASCADE,
    date date NOT NULL,
    version bigint NOT NULL DEFAULT 1 CHECK (version >= 1),
    amount_minor bigint NOT NULL CHECK (amount_minor >= 0),
    currency text NOT NULL CHECK (currency ~ '^[A-Z]{3}$'),
    impressions bigint NOT NULL DEFAULT 0 CHECK (impressions >= 0),
    clicks bigint NOT NULL DEFAULT 0 CHECK (clicks >= 0),
    import_run_id uuid REFERENCES campaigns.import_run (id) ON DELETE SET NULL,
    superseded_at timestamptz,
    campaign_frozen boolean NOT NULL DEFAULT false,
    spend_entry_id uuid REFERENCES campaigns.spend_entry (id) ON DELETE SET NULL,
    created_at timestamptz NOT NULL,
    UNIQUE (platform_object_id, date, version)
);

-- Exactly one current row per object and day.
CREATE UNIQUE INDEX ad_spend_day_current ON campaigns.ad_spend_day (platform_object_id, date) WHERE superseded_at IS NULL;
CREATE INDEX ad_spend_day_entry ON campaigns.ad_spend_day (spend_entry_id) WHERE spend_entry_id IS NOT NULL;
CREATE INDEX ad_spend_day_run ON campaigns.ad_spend_day (import_run_id) WHERE import_run_id IS NOT NULL;

-- Reach per object and window, versioned like days, never summed (plan D7).
CREATE TABLE campaigns.ad_reach_window (
    id uuid PRIMARY KEY,
    platform_object_id uuid NOT NULL REFERENCES campaigns.platform_object (id) ON DELETE CASCADE,
    window_from date NOT NULL,
    window_to date NOT NULL,
    version bigint NOT NULL DEFAULT 1 CHECK (version >= 1),
    reach bigint NOT NULL CHECK (reach >= 0),
    approximate boolean NOT NULL DEFAULT false,
    import_run_id uuid REFERENCES campaigns.import_run (id) ON DELETE SET NULL,
    superseded_at timestamptz,
    created_at timestamptz NOT NULL,
    UNIQUE (platform_object_id, window_from, window_to, version),
    CHECK (window_to >= window_from)
);

CREATE UNIQUE INDEX ad_reach_window_current ON campaigns.ad_reach_window (platform_object_id, window_from, window_to) WHERE superseded_at IS NULL;
CREATE INDEX ad_reach_window_run ON campaigns.ad_reach_window (import_run_id) WHERE import_run_id IS NOT NULL;

-- The link from an imported entry to its day. Nullable, no default: every existing row stays null.
ALTER TABLE campaigns.spend_entry ADD COLUMN ad_spend_day_key text;
-- NOT VALID: the column is null for every existing row; new and updated rows are still checked.
ALTER TABLE campaigns.spend_entry ADD CONSTRAINT spend_entry_ad_spend_day_key_format
    CHECK (ad_spend_day_key ~ '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}:[0-9]{4}-[0-9]{2}-[0-9]{2}$') NOT VALID;

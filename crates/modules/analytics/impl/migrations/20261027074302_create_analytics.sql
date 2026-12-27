-- create_analytics: the DT3a tables of the analytics module (ADR-0060, ADR-0068, plan DT3 D9, D11,
-- D14). Properties, their hosts, browser and server keys, versioned consent policies and internal
-- networks (WEB-FR-01..03); the daily cookieless salts and the trailing peak rates the ingestion
-- snapshot carries; the archive reconciler's ledger, missing parts, pods and state; and a cursor
-- table for scheduled jobs. `property.id` is the ClickHouse `UInt16` `property_id` (B14); a
-- smallint identity is plenty (a company has tens of properties), so squawk's bigint rule is
-- ignored on those columns. Enums are text plus CHECK.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE analytics.property (
    -- squawk-ignore prefer-bigint-over-smallint
    id smallint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    slug text NOT NULL UNIQUE CHECK (slug ~ '^[a-z0-9][a-z0-9-]{0,62}$'),
    name text NOT NULL CHECK (char_length(name) BETWEEN 1 AND 200),
    kind text NOT NULL CHECK (kind IN ('web', 'app', 'server')),
    namespace text NOT NULL CHECK (char_length(namespace) BETWEEN 1 AND 100),
    timezone text NOT NULL DEFAULT 'UTC',
    cookie_domain text,
    version bigint NOT NULL DEFAULT 1,
    created_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL,
    created_by uuid REFERENCES identity."user" (id)
);

-- A host belongs to one property (WEB-FR-02); a leading `*.` is a wildcard.
CREATE TABLE analytics.property_host (
    host text PRIMARY KEY CHECK (host = lower(host) AND char_length(host) BETWEEN 1 AND 253),
    -- squawk-ignore prefer-bigint-over-smallint
    property_id smallint NOT NULL REFERENCES analytics.property (id),
    environment text NOT NULL DEFAULT 'production',
    created_at timestamptz NOT NULL
);

CREATE INDEX property_host_property_idx ON analytics.property_host (property_id);

-- Browser keys are public. A rotation sets `expires_at` of the previous key to now + 7 days.
CREATE TABLE analytics.browser_key (
    key text PRIMARY KEY,
    -- squawk-ignore prefer-bigint-over-smallint
    property_id smallint NOT NULL REFERENCES analytics.property (id),
    created_at timestamptz NOT NULL,
    expires_at timestamptz
);

CREATE INDEX browser_key_property_idx ON analytics.browser_key (property_id);

-- Server write keys are shown once; only the SHA-256 is stored.
CREATE TABLE analytics.write_key (
    id uuid PRIMARY KEY,
    -- squawk-ignore prefer-bigint-over-smallint
    property_id smallint NOT NULL REFERENCES analytics.property (id),
    hash bytea NOT NULL UNIQUE CHECK (octet_length(hash) = 32),
    label text NOT NULL CHECK (char_length(label) <= 200),
    created_at timestamptz NOT NULL,
    revoked_at timestamptz
);

CREATE INDEX write_key_property_idx ON analytics.write_key (property_id);

CREATE TABLE analytics.consent_policy (
    -- squawk-ignore prefer-bigint-over-smallint
    property_id smallint NOT NULL REFERENCES analytics.property (id),
    -- squawk-ignore prefer-bigint-over-int
    version integer NOT NULL CHECK (version >= 1),
    default_mode text NOT NULL CHECK (default_mode IN ('full', 'exempt_measurement', 'consent_required')),
    modes jsonb NOT NULL DEFAULT '{}',
    created_at timestamptz NOT NULL,
    created_by uuid REFERENCES identity."user" (id),
    PRIMARY KEY (property_id, version)
);

CREATE TABLE analytics.internal_network (
    -- squawk-ignore prefer-bigint-over-smallint
    property_id smallint NOT NULL REFERENCES analytics.property (id),
    cidr cidr NOT NULL,
    PRIMARY KEY (property_id, cidr)
);

-- A 128-bit random salt per property and local day for the cookieless visitor hash (ADR-0068);
-- deleted 48 hours after the day ended.
CREATE TABLE analytics.daily_salt (
    -- squawk-ignore prefer-bigint-over-smallint
    property_id smallint NOT NULL REFERENCES analytics.property (id),
    day date NOT NULL,
    salt bytea NOT NULL CHECK (octet_length(salt) = 16),
    created_at timestamptz NOT NULL,
    PRIMARY KEY (property_id, day)
);

CREATE TABLE analytics.peak_rate (
    -- squawk-ignore prefer-bigint-over-smallint
    property_id smallint PRIMARY KEY REFERENCES analytics.property (id),
    events_per_second double precision NOT NULL,
    computed_at timestamptz NOT NULL
);

-- The reconciler's ledger (ADR-0060): one row per UTC hour.
CREATE TABLE analytics.archive_ledger (
    hour timestamptz PRIMARY KEY,
    status text NOT NULL DEFAULT 'open' CHECK (status IN ('open', 'confirmed', 'repairing')),
    -- squawk-ignore prefer-bigint-over-int
    pods_seen integer NOT NULL DEFAULT 0,
    batches bigint NOT NULL DEFAULT 0,
    rows bigint NOT NULL DEFAULT 0,
    missing bigint NOT NULL DEFAULT 0,
    duplicate_rows bigint NOT NULL DEFAULT 0,
    checked_at timestamptz,
    confirmed_at timestamptz
);

-- One row per archived part (events, consent records, identify traits) that ClickHouse lacked.
CREATE TABLE analytics.archive_missing (
    batch_id uuid NOT NULL,
    part text NOT NULL CHECK (part IN ('events', 'consent', 'pii')),
    hour timestamptz NOT NULL,
    key text NOT NULL,
    -- squawk-ignore prefer-bigint-over-smallint
    property_ids smallint[] NOT NULL DEFAULT '{}',
    min_received_at timestamptz NOT NULL,
    rows bigint NOT NULL,
    found_at timestamptz NOT NULL,
    loaded_at timestamptz,
    PRIMARY KEY (batch_id, part)
);

CREATE INDEX archive_missing_unloaded_idx ON analytics.archive_missing (min_received_at) WHERE loaded_at IS NULL;

-- Every edge incarnation that registered a manifest (its pod id carries a random incarnation id).
CREATE TABLE analytics.archive_pod (
    pod text PRIMARY KEY,
    first_seen timestamptz NOT NULL,
    last_manifest_at timestamptz,
    last_seq bigint NOT NULL DEFAULT 0,
    pending_since jsonb NOT NULL DEFAULT '{}',
    closed_at timestamptz,
    repaired_at timestamptz
);

-- One row (`id` is always true).
CREATE TABLE analytics.reconcile_state (
    id boolean PRIMARY KEY DEFAULT true CHECK (id),
    last_success_started_at timestamptz
);

CREATE TABLE analytics.job_cursor (
    job text PRIMARY KEY,
    cursor timestamptz,
    updated_at timestamptz NOT NULL
);

-- identity_graph: the Postgres identity graph of the analytics module (ADR-0062 "Storage", plan
-- DT3 D20, D23). Postgres is the system of record; the identity job pushes the non-PII parts to
-- ClickHouse. Emails and names live only here (class `analytics.pii`). `seq` columns draw from
-- `identity_seq`, the "link sequence": every change takes the next value, which becomes the
-- ClickHouse `version`, so a replayed push changes nothing (ReplacingMergeTree keeps one row per
-- key and version). `last_seen_at` (review M9) is the activity time the 25-month expiry reads.
-- `erasure_tombstone` (review M6) keeps the SHA-256 of an erased identifier for 60 days so the
-- identity job never recreates the person.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE SEQUENCE analytics.identity_seq;

-- Identified persons only (a user id was seen). `person_id` is the deterministic UUIDv5 of
-- (namespace, user_id) from `harness-analytics-ingest::ids`. `merged_into` marks a person
-- merged into another (rule 6, V1 admin merges); the target is the canonical person.
CREATE TABLE analytics.person (
    person_id uuid PRIMARY KEY,
    namespace text NOT NULL CHECK (char_length(namespace) BETWEEN 1 AND 100),
    user_id text NOT NULL CHECK (char_length(user_id) BETWEEN 1 AND 512),
    email text,
    name text,
    email_domain text,
    traits jsonb NOT NULL DEFAULT '{}',
    traits_at timestamptz,
    merged_into uuid,
    first_seen timestamptz NOT NULL,
    last_seen_at timestamptz,
    seq bigint NOT NULL,
    created_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL,
    UNIQUE (namespace, user_id)
);

CREATE INDEX person_email_idx ON analytics.person (email) WHERE email IS NOT NULL;
CREATE INDEX person_merged_into_idx ON analytics.person (merged_into) WHERE merged_into IS NOT NULL;
CREATE INDEX person_last_seen_idx ON analytics.person (last_seen_at);

-- Anonymous id -> person, one row per anonymous id. `source` is how the link was learned;
-- `compacted_at` is set when the weekly compaction rewrote the history and dropped the override.
CREATE TABLE analytics.identity_link (
    namespace text NOT NULL,
    anonymous_id text NOT NULL,
    person_id uuid NOT NULL,
    source text NOT NULL CHECK (source IN ('identify', 'alias', 'linker')),
    seq bigint NOT NULL,
    first_seen timestamptz NOT NULL,
    last_seen_at timestamptz,
    compacted_at timestamptz,
    PRIMARY KEY (namespace, anonymous_id)
);

CREATE INDEX identity_link_person_idx ON analytics.identity_link (person_id);
CREATE INDEX identity_link_last_seen_idx ON analytics.identity_link (last_seen_at);

CREATE TABLE analytics.account (
    namespace text NOT NULL,
    account_id text NOT NULL CHECK (char_length(account_id) BETWEEN 1 AND 512),
    name text,
    traits jsonb NOT NULL DEFAULT '{}',
    seq bigint NOT NULL,
    created_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL,
    PRIMARY KEY (namespace, account_id)
);

CREATE TABLE analytics.account_member (
    namespace text NOT NULL,
    account_id text NOT NULL,
    person_id uuid NOT NULL,
    is_admin boolean NOT NULL DEFAULT false,
    seq bigint NOT NULL,
    first_seen timestamptz NOT NULL,
    last_seen timestamptz NOT NULL,
    PRIMARY KEY (namespace, account_id, person_id),
    FOREIGN KEY (namespace, account_id) REFERENCES analytics.account (namespace, account_id) ON DELETE CASCADE
);

CREATE INDEX account_member_person_idx ON analytics.account_member (person_id);

-- Audit of person merges: rule 6 (email person into a user) now, admin merges in V1.
CREATE TABLE analytics.person_merge (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    namespace text NOT NULL,
    from_person uuid NOT NULL,
    to_person uuid NOT NULL,
    reason text NOT NULL CHECK (reason IN ('alias', 'admin')),
    actor jsonb NOT NULL DEFAULT '{}',
    created_at timestamptz NOT NULL
);

CREATE INDEX person_merge_from_idx ON analytics.person_merge (from_person);
CREATE INDEX person_merge_to_idx ON analytics.person_merge (to_person);

-- Erasure tombstones (review M6, ADR-0019): SHA-256 of the normalised identifier, never the
-- identifier. `namespace` is '' for emails. Kept 60 days like `erased_subjects`.
CREATE TABLE analytics.erasure_tombstone (
    kind text NOT NULL CHECK (kind IN ('user_id', 'anonymous_id', 'email', 'person_id')),
    namespace text NOT NULL,
    id_hash bytea NOT NULL CHECK (octet_length(id_hash) = 32),
    erased_at timestamptz NOT NULL,
    PRIMARY KEY (kind, namespace, id_hash)
);

CREATE INDEX erasure_tombstone_erased_idx ON analytics.erasure_tombstone (erased_at);

-- The highest `seq` the identity job has pushed to ClickHouse. PG is the system of record and
-- ClickHouse its projection keyed by `seq`, so a push that failed after the Postgres commit is
-- repaired by the next run. One row (`id` is always true).
CREATE TABLE analytics.identity_state (
    id boolean PRIMARY KEY DEFAULT true CHECK (id),
    pushed_seq bigint NOT NULL DEFAULT 0
);

INSERT INTO analytics.identity_state (id, pushed_seq) VALUES (true, 0);

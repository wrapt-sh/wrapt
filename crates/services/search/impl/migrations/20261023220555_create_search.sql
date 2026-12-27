-- create_search: the lexical search index of ADR-0011 (plan SV1, D3, D6): accent-insensitive text
-- search configurations, the document table with its generated tsvector and trigram indexes, the
-- per-entity state the indexer serializes on, and the per-kind backfill lease.
-- Qualify every object with the crate's schema (search.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- unaccent() is STABLE and cannot feed a generated column, so accents are folded by a dictionary
-- in the configuration instead: to_tsvector(regconfig, text) stays immutable, and ts_headline
-- still marks the original, accented words.
CREATE TEXT SEARCH CONFIGURATION search.simple (COPY = pg_catalog.simple);
ALTER TEXT SEARCH CONFIGURATION search.simple
    ALTER MAPPING FOR asciiword, asciihword, hword_asciipart, word, hword, hword_part
    WITH unaccent, simple;

CREATE TEXT SEARCH CONFIGURATION search.english (COPY = pg_catalog.english);
ALTER TEXT SEARCH CONFIGURATION search.english
    ALTER MAPPING FOR asciiword, asciihword, hword_asciipart, word, hword, hword_part
    WITH unaccent, english_stem;

CREATE TEXT SEARCH CONFIGURATION search.german (COPY = pg_catalog.german);
ALTER TEXT SEARCH CONFIGURATION search.german
    ALTER MAPPING FOR asciiword, asciihword, hword_asciipart, word, hword, hword_part
    WITH unaccent, german_stem;

CREATE TEXT SEARCH CONFIGURATION search.russian (COPY = pg_catalog.russian);
ALTER TEXT SEARCH CONFIGURATION search.russian
    ALTER MAPPING FOR asciiword, asciihword, hword_asciipart, word, hword, hword_part
    WITH unaccent, russian_stem;

-- One row per indexed document. The indexer replaces an entity's whole set at once (plan D7).
-- keyword_text is the keywords joined by the indexer: array_to_string is not immutable, so it
-- cannot appear in a generated column.
CREATE TABLE search.document (
    doc_id uuid PRIMARY KEY,
    entity_id uuid NOT NULL,
    ref text NOT NULL,
    module text NOT NULL,
    kind text NOT NULL,
    part text NOT NULL CHECK (part IN ('main', 'segment', 'block', 'message', 'topic', 'decision')),
    anchor jsonb,
    title text NOT NULL,
    subtitle text,
    body text NOT NULL DEFAULT '',
    keywords text[] NOT NULL DEFAULT '{}',
    keyword_text text NOT NULL DEFAULT '',
    facets jsonb NOT NULL DEFAULT '{}',
    lang regconfig NOT NULL DEFAULT 'search.simple'
        CHECK (lang IN ('search.simple'::regconfig, 'search.english'::regconfig,
                        'search.german'::regconfig, 'search.russian'::regconfig)),
    tsv tsvector GENERATED ALWAYS AS (
        setweight(to_tsvector(lang, title), 'A')
        || setweight(to_tsvector('search.simple'::regconfig, keyword_text), 'A')
        || setweight(to_tsvector(lang, body), 'C')
    ) STORED,
    visibility text NOT NULL CHECK (visibility IN ('org', 'restricted')),
    acl_principals uuid[] NOT NULL DEFAULT '{}',
    data_classes text[] NOT NULL DEFAULT '{}',
    affinity uuid[] NOT NULL DEFAULT '{}',
    occurred_at timestamptz,
    updated_at timestamptz NOT NULL,
    source_version bigint NOT NULL,
    doc_sha256 bytea NOT NULL
);

CREATE INDEX document_tsv_idx ON search.document USING gin (tsv);
CREATE INDEX document_keywords_idx ON search.document USING gin (keywords);
CREATE INDEX document_title_trgm_idx ON search.document USING gin (title gin_trgm_ops);
CREATE INDEX document_keyword_text_trgm_idx ON search.document USING gin (keyword_text gin_trgm_ops);
CREATE INDEX document_ref_trgm_idx ON search.document USING gin (ref gin_trgm_ops);
CREATE INDEX document_kind_updated_idx ON search.document (kind, updated_at DESC);
CREATE INDEX document_entity_idx ON search.document (entity_id);
CREATE INDEX document_ref_idx ON search.document (ref);

-- One row per entity the indexer has seen: the per-entity lock and version, and the proof that the
-- backfill has checked the entity (a gone entity keeps its row as a tombstone).
CREATE TABLE search.entity_state (
    entity_id uuid PRIMARY KEY,
    ref text NOT NULL,
    kind text NOT NULL,
    source_version bigint NOT NULL,
    indexed_at timestamptz NOT NULL,
    checked_at timestamptz NOT NULL
);

CREATE INDEX entity_state_kind_checked_idx ON search.entity_state (kind, checked_at);

-- The lease and cursor of the backfill of one kind (plan D8).
CREATE TABLE search.backfill (
    kind text PRIMARY KEY,
    run_id uuid,
    lease_until timestamptz,
    after_id uuid,
    run_started_at timestamptz,
    -- set once a page with a permanently failing entity is checkpointed; it survives resumes and
    -- lease takeovers, and only a new run clears it
    cleanup_blocked boolean NOT NULL DEFAULT false,
    completed_at timestamptz,
    updated_at timestamptz NOT NULL
);

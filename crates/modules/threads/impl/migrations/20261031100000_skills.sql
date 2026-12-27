-- skills library (ADR-0094, PRD-04 THR-FR-160 to 169): Agent Skills folders threads can start
-- with. A skill row is the name and the pointer to its latest content version; versions and their
-- files are immutable. Expand only: new tables, nothing existing changes.
-- Qualify every object with the crate's schema (threads.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE threads.skill (
    id uuid PRIMARY KEY,
    name text NOT NULL CHECK (char_length(name) <= 64 AND name ~ '^[a-z0-9]+(-[a-z0-9]+)*$'),
    -- The description and number of the latest content version, kept here for the list.
    description text NOT NULL CHECK (char_length(description) BETWEEN 1 AND 1024),
    -- squawk-ignore prefer-bigint-over-int
    latest_version integer NOT NULL DEFAULT 1 CHECK (latest_version >= 1),
    deleted_at timestamptz,
    -- The entity version (ETag) for concurrent edits.
    version bigint NOT NULL DEFAULT 1,
    created_at timestamptz NOT NULL DEFAULT now(),
    created_by uuid NOT NULL REFERENCES identity."user" (id),
    updated_at timestamptz NOT NULL DEFAULT now(),
    updated_by uuid NOT NULL REFERENCES identity."user" (id)
);

-- Live names are unique, case-insensitively; a deleted skill frees its name.
CREATE UNIQUE INDEX skill_live_name ON threads.skill (lower(name)) WHERE deleted_at IS NULL;

CREATE TABLE threads.skill_version (
    skill_id uuid NOT NULL REFERENCES threads.skill (id),
    -- squawk-ignore prefer-bigint-over-int
    version integer NOT NULL CHECK (version >= 1),
    description text NOT NULL CHECK (char_length(description) BETWEEN 1 AND 1024),
    -- SHA-256 of the canonical file list, lowercase hex.
    digest text NOT NULL CHECK (digest ~ '^[0-9a-f]{64}$'),
    change_note text NOT NULL DEFAULT '' CHECK (char_length(change_note) <= 500),
    -- squawk-ignore prefer-bigint-over-int
    size_bytes integer NOT NULL CHECK (size_bytes >= 0),
    -- squawk-ignore prefer-bigint-over-int
    file_count integer NOT NULL CHECK (file_count >= 1),
    created_at timestamptz NOT NULL DEFAULT now(),
    created_by uuid NOT NULL REFERENCES identity."user" (id),
    PRIMARY KEY (skill_id, version)
);

CREATE TABLE threads.skill_file (
    skill_id uuid NOT NULL,
    -- squawk-ignore prefer-bigint-over-int
    version integer NOT NULL,
    path text NOT NULL CHECK (char_length(path) BETWEEN 1 AND 200),
    -- UTF-8 text without NUL: Postgres text refuses NUL itself.
    content text NOT NULL CHECK (char_length(content) <= 131072),
    executable boolean NOT NULL DEFAULT false,
    PRIMARY KEY (skill_id, version, path),
    FOREIGN KEY (skill_id, version) REFERENCES threads.skill_version (skill_id, version)
);

-- Versions are immutable by construction: the service only inserts into skill_version and
-- skill_file (the migration lint forbids triggers and REVOKE; a source test guards the service).

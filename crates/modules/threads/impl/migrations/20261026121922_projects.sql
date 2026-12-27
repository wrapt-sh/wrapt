-- projects: a project is a named set of repositories a thread starts in (plan threads-ux-v2 D2, D3;
-- PRD-04 THR-FR-150 to 154). Expand only: new tables and one nullable column.
-- Qualify every object with the crate's schema (threads.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE threads.project (
    id uuid PRIMARY KEY,
    name text NOT NULL CHECK (char_length(name) BETWEEN 1 AND 80),
    description text NOT NULL DEFAULT '' CHECK (char_length(description) <= 2000),
    archived_at timestamptz,
    version bigint NOT NULL DEFAULT 1,
    created_at timestamptz NOT NULL DEFAULT now(),
    created_by uuid NOT NULL REFERENCES identity."user" (id),
    updated_at timestamptz NOT NULL DEFAULT now(),
    updated_by uuid NOT NULL REFERENCES identity."user" (id)
);

-- Live names are unique, case-insensitively; an archived project frees its name.
CREATE UNIQUE INDEX project_live_name ON threads.project (lower(name)) WHERE archived_at IS NULL;

CREATE TABLE threads.project_repo (
    project_id uuid NOT NULL REFERENCES threads.project (id),
    -- squawk-ignore prefer-bigint-over-smallint
    position smallint NOT NULL CHECK (position >= 0),
    repo text NOT NULL CHECK (char_length(repo) BETWEEN 1 AND 200),
    base_branch text NOT NULL DEFAULT 'main' CHECK (char_length(base_branch) BETWEEN 1 AND 255),
    PRIMARY KEY (project_id, repo)
);

CREATE INDEX project_repo_order ON threads.project_repo (project_id, position);

-- The column is nullable and the new table is empty, so the foreign key and the partial index
-- (only rows with a project) take no long lock.
-- squawk-ignore adding-foreign-key-constraint
ALTER TABLE threads.thread ADD COLUMN project_id uuid REFERENCES threads.project (id);
-- squawk-ignore require-concurrent-index-creation
CREATE INDEX thread_project ON threads.thread (project_id) WHERE project_id IS NOT NULL;

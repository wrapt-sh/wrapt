-- code_links: pull requests and branches linked to tasks (ADR-0035, WK3 plan D2).
-- Qualify every object with the crate's schema (tasks.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE tasks.code_link (
    id uuid PRIMARY KEY,
    task_id uuid NOT NULL REFERENCES tasks.task (id),
    provider text NOT NULL DEFAULT 'github' CHECK (provider IN ('github')),
    repo_id bigint NOT NULL,
    repo_full_name text NOT NULL,
    kind text NOT NULL CHECK (kind IN ('branch', 'pr', 'commit')),
    -- GitHub pull request numbers are 32-bit; the Rust types are i32.
    -- squawk-ignore prefer-bigint-over-int
    number integer,
    branch text,
    url text NOT NULL,
    title text,
    state text NOT NULL CHECK (state IN ('active', 'deleted', 'draft', 'open', 'merged', 'closed')),
    closing boolean NOT NULL,
    source text NOT NULL CHECK (source IN ('branch_name', 'title', 'body', 'api', 'thread')),
    author_login text,
    merged_at timestamptz,
    base_ref text,
    provider_updated_at timestamptz,
    explicit boolean NOT NULL DEFAULT false,
    removed_at timestamptz,
    removed_reason text CHECK (removed_reason IN ('unlinked', 'key_removed')),
    attention boolean NOT NULL DEFAULT false,
    -- Counts the row's lifecycle changes (every unlink and every revive); an undo compares it.
    generation bigint NOT NULL DEFAULT 0,
    created_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL,
    CONSTRAINT code_link_pr_number_check CHECK ((kind = 'pr') = (number IS NOT NULL)),
    CONSTRAINT code_link_branch_check CHECK (kind <> 'branch' OR branch IS NOT NULL),
    CONSTRAINT code_link_tombstone_check CHECK ((removed_at IS NULL) = (removed_reason IS NULL))
);

CREATE UNIQUE INDEX code_link_pr_key
    ON tasks.code_link (task_id, provider, repo_id, number) WHERE kind = 'pr';
CREATE UNIQUE INDEX code_link_branch_key
    ON tasks.code_link (task_id, provider, repo_id, branch) WHERE kind = 'branch';
CREATE INDEX code_link_pr_lookup
    ON tasks.code_link (provider, repo_id, number) WHERE kind = 'pr';
CREATE INDEX code_link_branch_lookup
    ON tasks.code_link (provider, repo_id, branch) WHERE kind = 'branch';
CREATE INDEX code_link_task ON tasks.code_link (task_id) WHERE removed_at IS NULL;

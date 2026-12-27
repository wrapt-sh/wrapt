-- projects_adoption: Threads adopts platform projects (ADR-0112 "Absorbing the Threads projects", PJ5).
-- Expand only. The scope column is `platform_project_id`, not `project_id`, because the old
-- `threads.thread.project_id` holds a Threads project id the previous release (N-1) still reads; it
-- keeps that name for good (recorded exception). The column is nullable, so N-1 inserts still work;
-- a BEFORE INSERT trigger gives such a row the first project ("Default", the fixed id of the
-- registry's first migration), and the migrate job backfills the rows that exist. N never writes the
-- old `project_id`. The skillset tables key the platform project by soft reference (the registry
-- owns the project; no key from here), and `migration_state` holds the one-time marker of the merge
-- job. Dropped at N+2 with the legacy tables (the trigger and its function included).
-- Qualify every object with the crate's schema (threads.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE threads.thread ADD COLUMN platform_project_id uuid NULL;

CREATE FUNCTION threads.thread_platform_project_default() RETURNS trigger
LANGUAGE plpgsql AS $fn$
BEGIN
    IF NEW.platform_project_id IS NULL THEN
        NEW.platform_project_id := '01930000-0000-7000-8000-00000000de01'::uuid;
    END IF;
    RETURN NEW;
END
$fn$;

CREATE TRIGGER thread_platform_project_default
BEFORE INSERT ON threads.thread
FOR EACH ROW EXECUTE FUNCTION threads.thread_platform_project_default();

-- The skills a platform project starts threads with, in order (replaces threads.project_skill).
CREATE TABLE threads.project_skillset (
    platform_project_id uuid NOT NULL,
    -- squawk-ignore prefer-bigint-over-smallint
    position smallint NOT NULL CHECK (position >= 0),
    skill_id uuid NOT NULL REFERENCES threads.skill (id),
    PRIMARY KEY (platform_project_id, skill_id)
);

CREATE INDEX project_skillset_order ON threads.project_skillset (platform_project_id, position);

-- One row per project once its skillset was edited or merged; no row means the default (builtins on).
CREATE TABLE threads.project_skillset_setting (
    platform_project_id uuid PRIMARY KEY,
    include_builtins boolean NOT NULL DEFAULT true,
    version bigint NOT NULL DEFAULT 1 CHECK (version >= 1),
    updated_at timestamptz NOT NULL DEFAULT now(),
    updated_by uuid REFERENCES identity."user" (id)
);

-- One-time markers of the migrate jobs: `running` while a job holds work half done, `done` for good.
CREATE TABLE threads.migration_state (
    key text PRIMARY KEY CHECK (key ~ '^[a-z][a-z0-9_]{1,59}$'),
    state text NOT NULL CHECK (state IN ('running', 'done')),
    updated_at timestamptz NOT NULL DEFAULT now()
);

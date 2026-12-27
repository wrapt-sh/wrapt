-- create_module_setup: whether a module was set up in a project (ADR-0112). A module that needs
-- choices asks an administrator when they first open it; the row says that it need not ask again.
-- Expand only, own schema only, no triggers or functions. No rows are written here: a module that
-- is in use already is recorded the first time an administrator opens it.
-- Qualify every object with the crate's schema (projects.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- A row exists only once somebody finished or skipped the setup.
CREATE TABLE projects.module_setup (
    project_id uuid NOT NULL REFERENCES projects.project (id),
    module text NOT NULL CHECK (module ~ '^[a-z][a-z0-9_]{0,39}$'),
    outcome text NOT NULL CHECK (outcome IN ('done', 'skipped')),
    changed_by uuid REFERENCES identity."user" (id),
    changed_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (project_id, module)
);

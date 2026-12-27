-- create_projects: the projects registry (ADR-0112, PJ1a): projects, slug history, members, module
-- switches and resource bindings, and the "Default" project every existing row and user belongs to.
-- Expand only, own schema only, no triggers or functions. Members of Default are written at start-up
-- by the registry from identity's public API (a migration may not read another schema), and
-- `projects.isolation` stays off, so nothing changes for people.
-- Qualify every object with the crate's schema (projects.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE projects.project (
    id uuid PRIMARY KEY,
    slug text NOT NULL CHECK (slug ~ '^[a-z][a-z0-9-]{1,39}$'),
    name text NOT NULL CHECK (char_length(btrim(name)) BETWEEN 1 AND 120),
    description text NOT NULL DEFAULT '',
    currency text NOT NULL DEFAULT 'USD' CHECK (currency ~ '^[A-Z]{3}$'),
    status text NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'archived')),
    archived_at timestamptz,
    -- Set once the first project's currency was read from Campaigns and the CRM at start-up, or
    -- changed on purpose; start-up never initializes it again.
    currency_initialized boolean NOT NULL DEFAULT false,
    -- Set once the start-up pass wrote the members of Default from the existing users.
    members_initialized boolean NOT NULL DEFAULT false,
    version bigint NOT NULL DEFAULT 1 CHECK (version >= 1),
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    CHECK ((status = 'archived') = (archived_at IS NOT NULL))
);
CREATE UNIQUE INDEX project_slug_key ON projects.project (slug);
CREATE UNIQUE INDEX project_name_key ON projects.project (lower(btrim(name)));

-- Old slugs redirect to the project that held them; a slug is held by one project for good.
CREATE TABLE projects.project_slug_history (
    slug text PRIMARY KEY CHECK (slug ~ '^[a-z][a-z0-9-]{1,39}$'),
    project_id uuid NOT NULL REFERENCES projects.project (id),
    replaced_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX project_slug_history_project_idx ON projects.project_slug_history (project_id);

CREATE TABLE projects.member (
    project_id uuid NOT NULL REFERENCES projects.project (id),
    user_id uuid NOT NULL REFERENCES identity."user" (id),
    role text NOT NULL CHECK (role IN ('admin', 'member')),
    added_by uuid REFERENCES identity."user" (id),
    added_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (project_id, user_id)
);
CREATE INDEX member_user_idx ON projects.member (user_id);

-- A row exists only once a module was switched; no row means the module's default (on).
CREATE TABLE projects.module_state (
    project_id uuid NOT NULL REFERENCES projects.project (id),
    module text NOT NULL CHECK (module ~ '^[a-z][a-z0-9_]{0,39}$'),
    enabled boolean NOT NULL,
    changed_by uuid REFERENCES identity."user" (id),
    changed_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (project_id, module)
);

CREATE TABLE projects.resource_binding (
    id uuid PRIMARY KEY,
    project_id uuid NOT NULL REFERENCES projects.project (id),
    -- A soft reference to integrations.connection: no cross-schema foreign key.
    connection_id uuid,
    kind text NOT NULL CHECK (kind ~ '^[a-z][a-z0-9_]{1,39}$'),
    external_id text NOT NULL CHECK (char_length(external_id) BETWEEN 1 AND 300),
    -- An optional human label (a repo's full name, a site's host).
    label text CHECK (char_length(label) <= 200),
    config jsonb NOT NULL DEFAULT '{}'::jsonb,
    created_by uuid REFERENCES identity."user" (id),
    created_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (project_id, kind, external_id)
);
-- "Is this resource bound elsewhere?" for the kinds that allow one project.
CREATE INDEX resource_binding_kind_external_idx ON projects.resource_binding (kind, external_id);

-- The first project ("Default"; it can be renamed and the old slug
-- redirects). A fixed UUIDv7 so every environment agrees on it.
INSERT INTO projects.project (id, slug, name, description, currency)
VALUES ('01930000-0000-7000-8000-00000000de01', 'default', 'Default', '', 'USD');

-- Identity creates users in its own transaction and adds them to projects through the registry's
-- narrow primitive: USAGE on the schema and INSERT on the member table, nothing else.
GRANT USAGE ON SCHEMA projects TO harness_identity;
GRANT INSERT ON projects.member TO harness_identity;

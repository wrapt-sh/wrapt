-- programs: plugins that are programs of their own (tier `process`).
--
-- `plugins.program` holds what the server must know to start such a plugin, and to finish or take
-- back a change that a crash interrupted. It has no foreign key to `plugins.plugin`: its row is
-- there before the plugin's, so an installation that was cut off can be cleaned up.
-- Qualify every object with the crate's schema (plugins.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- The new check allows one tier more.
-- squawk-ignore ban-drop-constraint
ALTER TABLE plugins.plugin DROP CONSTRAINT plugin_tier_check;
ALTER TABLE plugins.plugin ADD CONSTRAINT plugin_tier_check
    CHECK (tier IN ('native', 'service', 'content', 'process')) NOT VALID;
-- The table has a row for each plugin, so the check takes no time.
-- squawk-ignore constraint-missing-not-valid
ALTER TABLE plugins.plugin VALIDATE CONSTRAINT plugin_tier_check;

CREATE TABLE plugins.program (
    plugin_id text PRIMARY KEY CHECK (plugin_id ~ '^[a-z][a-z0-9-]{0,45}$'),
    -- `ready`: nothing is under way. The others are changes that must end or be taken back.
    -- `activating` ends an installation and an update: the new version is installed and has not
    -- begun its work yet.
    step text NOT NULL
        CHECK (step IN ('ready', 'installing', 'updating', 'activating', 'purging')),
    -- The version a change goes to.
    next_version text,
    -- In the step `activating`: the version that was installed before, with its `oldest_program`
    -- and what it said about itself. Null when none was.
    before jsonb,
    -- The public paths that are this plugin's; during a change those of both versions.
    paths text[] NOT NULL DEFAULT '{}',
    -- The oldest version of the plugin that can run on the schema as it is now.
    oldest_program text NOT NULL,
    -- What the installed version said about itself when it was installed. The server starts from
    -- it, so nothing waits for the program.
    described jsonb,
    -- Why it does not run, or why the last update was taken back; shown to administrators.
    problem text,
    updated_at timestamptz NOT NULL DEFAULT now()
);

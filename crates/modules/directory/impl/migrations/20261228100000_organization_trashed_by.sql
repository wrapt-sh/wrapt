-- organization_trashed_by: the plugins that hold an organization in their own trash while another
-- plugin still asserts it (ADR-0126 sections 10 and 11). Such an organization stays active
-- without the plugin's sources and assertions; the plugin can restore it until its own trash
-- period ends, also when the plugin that kept it is purged meanwhile. Expand only: one column
-- with a constant default (no table rewrite), which the previous release neither reads nor
-- writes (ADR-0003, N-1).
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE directory.organization
    ADD COLUMN trashed_by text[] NOT NULL DEFAULT '{}';

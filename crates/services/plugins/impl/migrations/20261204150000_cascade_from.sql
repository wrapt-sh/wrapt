-- Foundation plugins (ADR-0126, section 1): a plugin that went `disabled` because the foundation
-- it requires was switched off records that foundation here, so the admin can switch the group
-- back on together. Cleared on any later state change of the plugin. Expand only: one nullable
-- column, no default, no rewrite; the previous release neither reads nor writes it.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE plugins.plugin ADD COLUMN cascade_from text;

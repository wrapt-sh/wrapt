-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- squawk-ignore prefer-robust-stmts
-- Beside the old unique index, which stays until PJ8 (ADR-0112 "Migration"); nulls are distinct, so
-- rows without a project never conflict.
-- squawk-ignore prefer-robust-stmts
CREATE UNIQUE INDEX CONCURRENTLY campaign_project_slug_key ON campaigns.campaign (project_id, slug) WHERE deleted_at IS NULL;

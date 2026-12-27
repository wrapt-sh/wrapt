-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- campaign_contract_drop_campaign_slug: contract step of ADR-0112 (PJ8a). The per-project unique index of the expand step now
-- covers what campaign_slug covered across the whole workspace, so the global one goes. Dropped concurrently so writes are
-- not blocked.
DROP INDEX CONCURRENTLY IF EXISTS campaigns.campaign_slug;

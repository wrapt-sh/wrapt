-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- squawk-ignore prefer-robust-stmts
CREATE INDEX CONCURRENTLY ad_spend_day_superseded_at_idx ON campaigns.ad_spend_day (superseded_at) WHERE superseded_at IS NOT NULL;

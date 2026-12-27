-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- squawk-ignore prefer-robust-stmts
CREATE UNIQUE INDEX CONCURRENTLY spend_entry_ad_spend_day_key ON campaigns.spend_entry (ad_spend_day_key) WHERE ad_spend_day_key IS NOT NULL;

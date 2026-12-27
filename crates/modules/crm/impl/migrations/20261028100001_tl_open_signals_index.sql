-- no-transaction
-- tl_open_signals_index: open signals per company, for cards, rows and the Signals count (CC5 D8).
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- squawk-ignore prefer-robust-stmts
CREATE INDEX CONCURRENTLY tl_open_signals ON crm.timeline_item (company_id, occurred_at DESC) WHERE signal_rule_key IS NOT NULL AND acknowledged_at IS NULL;

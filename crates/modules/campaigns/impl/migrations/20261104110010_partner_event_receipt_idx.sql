-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- One history entry per mail receipt and partner.
-- squawk-ignore prefer-robust-stmts
CREATE UNIQUE INDEX CONCURRENTLY partner_event_receipt ON campaigns.partner_event (partner_id, receipt_id) WHERE receipt_id IS NOT NULL;

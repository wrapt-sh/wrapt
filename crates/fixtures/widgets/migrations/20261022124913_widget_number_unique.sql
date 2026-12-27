-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- squawk-ignore prefer-robust-stmts
CREATE UNIQUE INDEX CONCURRENTLY widget_number_key ON fx_widgets.widget (number);

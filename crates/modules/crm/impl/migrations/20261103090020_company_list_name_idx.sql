-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- Default company list order (name, id) over the live rows; no merged_into_id term, the list does not filter on it (performance plan PF-23).
-- squawk-ignore prefer-robust-stmts
CREATE INDEX CONCURRENTLY company_list_name_idx ON crm.company (name, id) WHERE deleted_at IS NULL AND archived_at IS NULL;

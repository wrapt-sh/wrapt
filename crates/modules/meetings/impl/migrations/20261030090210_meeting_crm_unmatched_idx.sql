-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- The sweep enqueues meetings whose latest matching input was not matched yet (CC3 review M6).
-- squawk-ignore prefer-robust-stmts
CREATE INDEX CONCURRENTLY meeting_crm_unmatched_idx ON meetings.meeting (id) WHERE crm_matched_gen < crm_input_gen AND merged_into IS NULL;

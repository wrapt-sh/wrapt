-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- The company filter of the calls list (CC3 plan D13): meetings of one CRM company.
-- squawk-ignore prefer-robust-stmts
CREATE INDEX CONCURRENTLY meeting_company_ref_idx ON meetings.meeting_company (company_ref, meeting_id);

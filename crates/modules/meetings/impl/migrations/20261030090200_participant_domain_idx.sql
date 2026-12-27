-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- Re-matching on a CRM domain change pages through the meetings with an external participant on
-- that domain (CC3 D6).
-- squawk-ignore prefer-robust-stmts
CREATE INDEX CONCURRENTLY participant_external_domain_idx ON meetings.participant (lower(split_part(email, '@', 2)), meeting_id) WHERE email IS NOT NULL AND NOT internal;

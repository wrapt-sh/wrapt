-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- Trigram index over the plain person full name, for the compiled ILIKE name filter (performance plan PF-23).
-- squawk-ignore prefer-robust-stmts
CREATE INDEX CONCURRENTLY person_name_trgm_plain ON crm.person USING gin (full_name public.gin_trgm_ops);

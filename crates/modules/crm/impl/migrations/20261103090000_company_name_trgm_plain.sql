-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- Trigram index over the plain company name, which the compiled ILIKE name filter can use (performance plan PF-23).
-- squawk-ignore prefer-robust-stmts
CREATE INDEX CONCURRENTLY company_name_trgm_plain ON crm.company USING gin (name public.gin_trgm_ops);

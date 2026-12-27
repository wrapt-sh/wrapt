-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- Trigram search over page text, for the notes q filter (performance plan PF-11).
-- squawk-ignore prefer-robust-stmts
CREATE INDEX CONCURRENTLY projection_plain_text_trgm ON notes.projection USING gin (plain_text public.gin_trgm_ops);

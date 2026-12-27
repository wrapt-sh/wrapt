-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- Trigram search over page titles, for the notes q filter (performance plan PF-11).
-- squawk-ignore prefer-robust-stmts
CREATE INDEX CONCURRENTLY note_title_trgm ON notes.note USING gin (title public.gin_trgm_ops);

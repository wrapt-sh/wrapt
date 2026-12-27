-- sync_cursor_polled_through: the watermark of polled streams (ADR-0047 section 4, ADR-0015).
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- The start of the last backfill or incremental run that completed: the next incremental run
-- reads everything changed since then. NULL until one completes (the first run looks back seven days).
ALTER TABLE integrations.sync_cursor ADD COLUMN polled_through timestamptz;

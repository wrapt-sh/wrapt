-- PF-28: free page space for HOT updates and earlier autovacuum on a hot-row table.
-- Metadata only: existing pages stay full until rewritten.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE threads.thread SET (fillfactor = 80, autovacuum_vacuum_scale_factor = 0.02);

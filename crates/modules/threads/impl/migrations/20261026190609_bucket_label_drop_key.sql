-- bucket_label_drop_key: the table-wide label constraint is replaced by the partial unique index
-- `capacity_bucket_label_live_key` (previous migration), so a removed bucket frees its label.
-- Qualify every object with the crate's schema (threads.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- The partial unique index capacity_bucket_label_live_key keeps every live label unique; only a
-- removed bucket loses the guarantee, which is the point (plan threads-ux-v2 F1).
-- squawk-ignore ban-drop-constraint
ALTER TABLE threads.capacity_bucket DROP CONSTRAINT capacity_bucket_label_key;

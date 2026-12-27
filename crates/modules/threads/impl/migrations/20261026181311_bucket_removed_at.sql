-- bucket_removed_at: an administrator can remove a seat bucket (plan threads-ux-v2 D16.4,
-- THR-FR-125). Expand only: one nullable column. A removed bucket keeps its row, so leases and
-- usage keep their foreign keys; every pool query filters on `removed_at IS NULL`.
-- Qualify every object with the crate's schema (threads.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE threads.capacity_bucket ADD COLUMN removed_at timestamptz;

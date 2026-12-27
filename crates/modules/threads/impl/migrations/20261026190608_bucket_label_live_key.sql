-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- A removed bucket frees its label (plan threads-ux-v2 D16.4): the label is unique among live
-- buckets only. The next migration drops the old table-wide constraint.
-- squawk-ignore prefer-robust-stmts
CREATE UNIQUE INDEX CONCURRENTLY capacity_bucket_label_live_key ON threads.capacity_bucket (label) WHERE removed_at IS NULL;

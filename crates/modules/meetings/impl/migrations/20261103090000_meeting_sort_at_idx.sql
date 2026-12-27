-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- The list order of meetings, same expression as read.rs SORT_AT (performance plan PF-12).
-- squawk-ignore prefer-robust-stmts
CREATE INDEX CONCURRENTLY meeting_sort_at_idx ON meetings.meeting ((COALESCE(actual_start, scheduled_start, created_at)) DESC, id DESC) WHERE merged_into IS NULL AND deleted_at IS NULL;

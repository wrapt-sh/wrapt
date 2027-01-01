-- runner_lease_waiting: the process that waits for a runner whose lease still protects the former
-- one (ADR-0117 section 5), so the screens say "Starting" and not "Online". Expand only (ADR-0003):
-- nullable columns without a default, so no table rewrite.
--
--   waiting_owner  the lease owner that polls and is refused.
--   waiting_since  its first refused poll.
--   waiting_seen   its latest one.
--   waiting_ended  its machine showed that the former owner has ended, so the wait is over when the
--                  lease has run out.
-- They mean nothing once that owner has the lease. No person reference, no secret, no row content.
--
-- Down path: the previous release (N-1) ignores the columns, so rolling back needs no data change.
-- To remove them after a rollback: ALTER TABLE threads.runner_lease DROP COLUMN waiting_owner,
-- DROP COLUMN waiting_since, DROP COLUMN waiting_seen, DROP COLUMN waiting_ended.
-- Qualify every object with the crate's schema (threads.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE threads.runner_lease
    ADD COLUMN waiting_owner text,
    ADD COLUMN waiting_since timestamptz,
    ADD COLUMN waiting_seen timestamptz,
    ADD COLUMN waiting_ended boolean;

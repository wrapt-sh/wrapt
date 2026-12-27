-- codex_bucket_slots: threads on a host runner share one Codex auth.json per login (ADR-0054,
-- "Amendment (2026-12-09)", plan 2026-12-09-codex-shared-login D2). Data only.
--
-- Until this release the server accepted 1 as the only slot count of a Codex (`openai`) bucket,
-- so a live Codex bucket with one slot records no choice. It gets the new default, 4 (the host
-- runner's default max_running). Rows with another value, written before the one-slot rule, keep
-- it; removed buckets and Claude buckets are untouched. The version moves, so an administrator's
-- form opened before the upgrade answers 412 and refetches. The stored credential is untouched.
--
-- On a runner that is not a host runner a Codex bucket still serves one thread at a time,
-- whatever it stores (the lease rule, not this row, decides).
--
-- Run twice in a row, the second run changes nothing (no live Codex bucket has one slot left).
--
-- Down path: the previous release (N-1) clamps a Codex bucket to one slot when it leases, so it
-- runs unchanged with 4 stored. To restore the old value: UPDATE threads.capacity_bucket SET
-- slots = 1 WHERE provider = 'openai' AND slots = 4.
-- Qualify every object with the crate's schema (threads.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

UPDATE threads.capacity_bucket
   SET slots = 4, version = version + 1, updated_at = now()
 WHERE provider = 'openai' AND slots = 1 AND removed_at IS NULL;

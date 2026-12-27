-- restrict_tasks_owed: the persisted obligation to narrow a meeting's derived tasks (CC2a review
-- B4, plan D11). Set in the same transaction as every transition of a meeting with content to
-- effectively private; the `meetings.restrict_tasks` job clears it only when it still holds the
-- value the job read, and the daily retention run enqueues the job again while it is set.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE meetings.meeting
    ADD COLUMN tasks_restrict_due_at timestamptz;

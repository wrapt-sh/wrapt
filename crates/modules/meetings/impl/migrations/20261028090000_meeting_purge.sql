SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- A meeting whose content was purged by retention keeps its row as a tombstone (plan D19).
ALTER TABLE meetings.meeting ADD COLUMN purged_at timestamptz;

-- A purge leaves Tasks owed a withdrawal (suggested tasks) or an excerpt clearing (accepted tasks)
-- that a retry can finish: `action_item.c1_pending = 'clear'`, allowed by the CHECK that
-- 20261027120000_insight_pipeline creates (plan D12).

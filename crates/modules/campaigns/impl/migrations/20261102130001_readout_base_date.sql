-- readout_base_date: a recorded readout (taken or waived) is bound to the date its window
-- counted from when it was recorded (review of PR 187). A window satisfies the close guard only
-- through a readout whose `base_date` is the window's current base date; when the launch or the
-- stop moves (a relaunch, a reopen and a new stop) the old readout stays in history and the window
-- is open again. Rows recorded before this column existed get the epoch, which no window has.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE campaigns.readout ADD COLUMN base_date date NOT NULL DEFAULT '1970-01-01';
-- squawk-ignore ban-drop-default
ALTER TABLE campaigns.readout ALTER COLUMN base_date DROP DEFAULT;

-- squawk-ignore require-concurrent-index-creation
CREATE UNIQUE INDEX readout_window_once_per_base ON campaigns.readout (campaign_id, window_key, base_date)
    WHERE window_key <> 'ad_hoc' AND kind IN ('human', 'waiver');
-- squawk-ignore require-concurrent-index-deletion
DROP INDEX campaigns.readout_window_once;

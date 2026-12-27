-- series_rules_followups_validate: validates the checks added NOT VALID by series_rules_followups.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE meetings.series VALIDATE CONSTRAINT series_import_mode_check;
ALTER TABLE meetings.meeting VALIDATE CONSTRAINT meeting_decision_reason_v2_check;
ALTER TABLE meetings.action_item VALIDATE CONSTRAINT action_item_task_status_check;

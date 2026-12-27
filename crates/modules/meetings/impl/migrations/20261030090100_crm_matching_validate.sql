-- crm_matching_validate: validates the checks added NOT VALID by crm_matching.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE meetings.meeting VALIDATE CONSTRAINT meeting_crm_state_check;
ALTER TABLE meetings.meeting VALIDATE CONSTRAINT meeting_category_crm_check;
ALTER TABLE meetings.calendar_event VALIDATE CONSTRAINT calendar_event_zoom_host_check;

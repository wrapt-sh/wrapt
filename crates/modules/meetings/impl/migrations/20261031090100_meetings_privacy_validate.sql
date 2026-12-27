-- meetings_privacy_validate: validates the check added NOT VALID by meetings_privacy.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE meetings.capture_event VALIDATE CONSTRAINT capture_event_status_v2_check;

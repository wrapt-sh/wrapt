-- calendar_sync: what the Google calendar stream needs of the event cache and the meeting
-- (CC2 plan G6, ADR-0046 "As built (SV3b)"). The join URL is not stored in M0 (nothing uses it);
-- the connection id is, because a series is expanded through the owner's connection.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE meetings.calendar_event
    ADD COLUMN connection_id uuid,
    ADD COLUMN is_master boolean NOT NULL DEFAULT false,
    ADD COLUMN opt_out_marker boolean NOT NULL DEFAULT false,
    ADD COLUMN multiple_links boolean NOT NULL DEFAULT false,
    ADD COLUMN account_email text,
    ADD COLUMN expanded boolean NOT NULL DEFAULT false;

ALTER TABLE meetings.meeting
    ADD COLUMN multiple_links boolean NOT NULL DEFAULT false;

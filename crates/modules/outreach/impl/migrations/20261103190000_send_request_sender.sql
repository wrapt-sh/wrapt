-- send_request_sender: the sender's name and Gmail address as they were when the message was
-- claimed, so the Sent list shows them to an administrator without a lookup (ADR-0110 section 3.2).
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE outreach.send_request
    ADD COLUMN sender_name text NOT NULL DEFAULT '',
    ADD COLUMN sender_address text NOT NULL DEFAULT '';

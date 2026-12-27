-- consent_purpose_mail_send: the `mail_send` consent purpose (ML1a, ADR-0110 §2, ADR-0019 §4): a
-- person granted Harness the right to send mail from their own Gmail (`gmail.send`).
-- Qualify every object with the crate's schema (privacy.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- The replacement CHECK admits every value the old one did and adds `mail_send`, so dropping it
-- removes no guarantee existing rows rely on.
-- squawk-ignore ban-drop-constraint
ALTER TABLE privacy.consent DROP CONSTRAINT consent_purpose_check;
ALTER TABLE privacy.consent
    ADD CONSTRAINT consent_purpose_check
    CHECK (purpose IN ('meeting_recording', 'marketing', 'enrichment', 'mail_send')) NOT VALID;

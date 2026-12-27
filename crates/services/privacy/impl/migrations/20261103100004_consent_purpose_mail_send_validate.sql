-- consent_purpose_mail_send_validate: validates the widened purpose CHECK in its own transaction,
-- so the NOT VALID add never holds a blocking validation (squawk constraint-missing-not-valid).
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE privacy.consent VALIDATE CONSTRAINT consent_purpose_check;

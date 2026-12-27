-- partner_event_mail_sent: the history gains `mail_sent` (Outreach, ML1b) and the receipt that
-- wrote it, so a replayed receipt writes nothing (the unique index is the next migration).
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE campaigns.partner_event ADD COLUMN IF NOT EXISTS receipt_id uuid;

-- squawk-ignore ban-drop-constraint
ALTER TABLE campaigns.partner_event DROP CONSTRAINT IF EXISTS partner_event_kind_check;
-- A small history table: the check is added and validated in one step.
-- squawk-ignore constraint-missing-not-valid
ALTER TABLE campaigns.partner_event ADD CONSTRAINT partner_event_kind_check CHECK (kind IN ('created', 'stage', 'access', 'deliverable', 'reach', 'link', 'feedback', 'updated', 'merged', 'mail_sent'));

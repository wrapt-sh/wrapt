-- squawk-ignore-file prefer-bigint-over-int
-- CM7a: the holdout and A/B link of a campaign (ADR-0105) and the columns of the admin template editor.
-- A campaign carries at most one of an A/B test key (`AB-n`, read through the A/B module's
-- API, never joined) or a holdout definition (free text and two numbers, no personal data).
-- A template gets a version for optimistic concurrency, a funnel emphasis and who edited it last.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE campaigns.campaign ADD COLUMN ab_key text;
ALTER TABLE campaigns.campaign ADD COLUMN holdout jsonb;
ALTER TABLE campaigns.campaign ADD CONSTRAINT campaign_experiment_one CHECK (ab_key IS NULL OR holdout IS NULL) NOT VALID;
-- Not validated: the new columns are NULL for every existing row; NOT VALID still checks new and updated rows.

ALTER TABLE campaigns.template ADD COLUMN version integer NOT NULL DEFAULT 1;
ALTER TABLE campaigns.template ADD COLUMN funnel_emphasis text;
ALTER TABLE campaigns.template ADD COLUMN updated_at timestamptz;
ALTER TABLE campaigns.template ADD COLUMN updated_by uuid;

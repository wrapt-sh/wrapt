-- crm_matching: CRM matching of external participants, the typed company links, the timeline
-- feed's counters and the Zoom host answer (CC3 plan D6, D7, reviews M5, M6).
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE meetings.meeting
    -- Domains the CRM does not know: [{domain, derived_name}].
    ADD COLUMN crm_suggestions jsonb NOT NULL DEFAULT '[]',
    -- pending (never matched), matched, disabled (the CRM is off), failed.
    ADD COLUMN crm_state text NOT NULL DEFAULT 'pending',
    ADD COLUMN crm_matched_at timestamptz,
    -- Bumped in the transaction of every change of a matching input (review M6); the match job
    -- writes its result only for the generation it read.
    ADD COLUMN crm_input_gen bigint NOT NULL DEFAULT 1,
    ADD COLUMN crm_matched_gen bigint NOT NULL DEFAULT 0,
    -- The fingerprint of the inputs the generation was bumped for.
    ADD COLUMN crm_input_hash text,
    -- Bumped in the transaction of every fact-relevant change; the timeline feed sends it as the
    -- fact's version (review M5).
    ADD COLUMN crm_fact_version bigint NOT NULL DEFAULT 1,
    -- The meeting has, or had, companies: the feed sends it from then on.
    ADD COLUMN crm_fed boolean NOT NULL DEFAULT false;

ALTER TABLE meetings.meeting
    ADD CONSTRAINT meeting_crm_state_check CHECK (crm_state IN
        ('pending', 'matched', 'disabled', 'failed')) NOT VALID;

-- External categories come from the primary company's relationship.
ALTER TABLE meetings.meeting
    ADD CONSTRAINT meeting_category_crm_check CHECK (category IN
        ('company_wide', 'one_on_one', 'team', 'candidate', 'unknown',
         'customer', 'prospect', 'partner', 'vendor', 'investor', 'other')) NOT VALID;
-- squawk-ignore ban-drop-constraint
ALTER TABLE meetings.meeting DROP CONSTRAINT meeting_category_check;

ALTER TABLE meetings.participant
    ADD COLUMN person_ref text,
    ADD COLUMN person_name text;

CREATE TABLE meetings.meeting_company (
    meeting_id uuid NOT NULL REFERENCES meetings.meeting (id),
    company_ref text NOT NULL,
    -- Resolved through the platform graph; used for legal holds.
    company_id uuid,
    company_name text NOT NULL,
    relationship text,
    is_primary boolean NOT NULL DEFAULT false,
    -- A count of one meeting's participants, so integer is enough.
    -- squawk-ignore prefer-bigint-over-int
    participants integer NOT NULL DEFAULT 0,
    PRIMARY KEY (meeting_id, company_ref)
);

ALTER TABLE meetings.calendar_event
    ADD COLUMN zoom_host text NOT NULL DEFAULT 'unknown',
    ADD COLUMN zoom_host_checked_at timestamptz;

ALTER TABLE meetings.calendar_event
    ADD CONSTRAINT calendar_event_zoom_host_check CHECK (zoom_host IN
        ('unknown', 'ours', 'foreign')) NOT VALID;

-- squawk-ignore-file prefer-bigint-over-int
-- measurement: the storage CM3a needs to measure a campaign (ADR-0105).
-- A goal gets its lookback; a lead link remembers its first touch; a campaign remembers its
-- launch annotation; pauses are recorded so pacing can leave them out; answers that matched no
-- alias are queued (normalised text and a count, never a person); an erased person is a local
-- tombstone that stops late events; the pacing and guardrail state keeps alerts from repeating.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE campaigns.goal ADD COLUMN lookback_days integer NOT NULL DEFAULT 90 CHECK (lookback_days BETWEEN 1 AND 180);
ALTER TABLE campaigns.lead_link ADD COLUMN first_touch_at timestamptz;
ALTER TABLE campaigns.campaign ADD COLUMN annotation_id uuid;

CREATE TABLE campaigns.pause_period (
    campaign_id uuid NOT NULL REFERENCES campaigns.campaign (id) ON DELETE CASCADE,
    paused_at timestamptz NOT NULL,
    resumed_at timestamptz,
    PRIMARY KEY (campaign_id, paused_at),
    CONSTRAINT pause_period_order CHECK (resumed_at IS NULL OR resumed_at >= paused_at)
);

-- At most one open pause per campaign.
CREATE UNIQUE INDEX pause_period_open ON campaigns.pause_period (campaign_id) WHERE resumed_at IS NULL;

CREATE TABLE campaigns.self_report_unmapped (
    answer text PRIMARY KEY CHECK (char_length(answer) BETWEEN 1 AND 200),
    count bigint NOT NULL DEFAULT 1 CHECK (count >= 1),
    first_seen_at timestamptz NOT NULL,
    last_seen_at timestamptz NOT NULL,
    status text NOT NULL DEFAULT 'open' CHECK (status IN ('open', 'dismissed'))
);

CREATE TABLE campaigns.erased_person (
    person_key text PRIMARY KEY CHECK (person_key ~ '^P-[0-9]+$'),
    erased_at timestamptz NOT NULL
);

CREATE TABLE campaigns.pacing_state (
    campaign_id uuid PRIMARY KEY REFERENCES campaigns.campaign (id) ON DELETE CASCADE,
    label text NOT NULL CHECK (label IN ('ahead', 'on_pace', 'behind', 'no_data')),
    alerted_at timestamptz,
    guardrail jsonb NOT NULL DEFAULT '{}'
);

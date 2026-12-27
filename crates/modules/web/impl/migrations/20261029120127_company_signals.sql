-- company_signals: the state of the company signal jobs (DT5c D9, D10, ADR-0066, ADR-0081).
-- `company_signal_state` is the debounce and the Companies tab's orange dot: one row per
-- property and company (`company` is the CRM company id as text, or the domain of a company the
-- CRM does not hold) with the newest buying signal. `company_visit_day` is the ledger of the
-- daily job: a UTC day is emitted once, in the transaction that records it. `handoff_cursor`
-- is the position of the identification hand-off in analytics' identification records.
-- `property_id` is the analytics property id (see create_web). No personal data is held here.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE web.company_signal_state (
    -- squawk-ignore prefer-bigint-over-smallint
    property_id smallint NOT NULL,
    company text NOT NULL CHECK (char_length(company) BETWEEN 1 AND 255),
    last_signal_at timestamptz NOT NULL,
    rule text NOT NULL CHECK (rule IN ('intent_pages', 'pricing_views')),
    evidence jsonb NOT NULL DEFAULT '{}'::jsonb,
    PRIMARY KEY (property_id, company)
);

CREATE TABLE web.company_visit_day (
    day date PRIMARY KEY,
    -- squawk-ignore prefer-bigint-over-int
    "rows" integer NOT NULL CHECK ("rows" >= 0),
    emitted_at timestamptz NOT NULL
);

CREATE TABLE web.handoff_cursor (
    name text PRIMARY KEY CHECK (char_length(name) BETWEEN 1 AND 100),
    seq bigint NOT NULL CHECK (seq >= 0),
    updated_at timestamptz NOT NULL
);

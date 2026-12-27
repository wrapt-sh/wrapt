-- web_day_asof: the latest source as-of per company and web day, kept apart from the visible
-- timeline item so a retracted (zero) day still rejects an older, delayed fact (DT5c M1, D4).
-- Qualify every object with the crate's schema (crm.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE crm.web_day_asof (
    company_id uuid NOT NULL,
    day date NOT NULL,
    as_of timestamptz NOT NULL,
    PRIMARY KEY (company_id, day)
);

INSERT INTO crm.web_day_asof (company_id, day, as_of)
SELECT company_id, (occurred_at AT TIME ZONE 'UTC')::date, source_as_of
FROM crm.timeline_item
WHERE kind = 'web.day' AND source_as_of IS NOT NULL
ON CONFLICT DO NOTHING;

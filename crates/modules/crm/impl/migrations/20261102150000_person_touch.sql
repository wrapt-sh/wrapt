-- person_touch: the earliest first touch, the newest last touch and the self-reported answer of an identified visitor, per person (CM3a, ADR-0105).
-- Qualify every object with the crate's schema (crm.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- One row per person. `self_reported` is personal text (ADR-0019): erasing the person deletes the row.
CREATE TABLE crm.person_touch (
    person_id uuid PRIMARY KEY REFERENCES crm.person (id),
    first_touch jsonb,
    last_touch jsonb,
    self_reported text,
    updated_at timestamptz NOT NULL DEFAULT now()
);

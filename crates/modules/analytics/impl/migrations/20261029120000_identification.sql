-- identification: the hand-off records of Web Analytics (DT5c D4, ADR-0062 rule 6, WEB-FR-43/44).
-- One row per event that made a visitor known by an email or a sign-up: `form` (an `$identify`
-- carrying the reserved trait `$hx_form` and a valid email) or `signup` (a `signup_completed`
-- event with a user id). Logins and app identifies are not hand-offs and write nothing.
-- Written by the identity job in its transaction, `ON CONFLICT DO NOTHING` on the event uuid, so a
-- replay changes nothing. `seq` is the order the Web hand-off job pages by; `ingested_at` is the
-- ClickHouse `_inserted_at` of the event, compared with the sessions job cursor to know that the
-- identifying session exists. Holds no email or name (those stay on `analytics.person`).
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE analytics.identification (
    seq bigint GENERATED ALWAYS AS IDENTITY UNIQUE,
    event_uuid uuid PRIMARY KEY,
    namespace text NOT NULL CHECK (char_length(namespace) BETWEEN 1 AND 100),
    person_id uuid NOT NULL,
    via text NOT NULL CHECK (via IN ('signup', 'form')),
    occurred_at timestamptz NOT NULL,
    ingested_at timestamptz NOT NULL,
    created_at timestamptz NOT NULL
);

CREATE INDEX identification_person_idx ON analytics.identification (person_id);
CREATE INDEX identification_created_idx ON analytics.identification (created_at);

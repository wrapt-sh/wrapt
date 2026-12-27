-- tracking_alert: the debounce state of `web.tracking_health` (plan DT5 B7, WEB-FR-57). One row
-- per anomaly: opened when a goal or key event falls below 30% of its same-weekday baseline,
-- resolved when it is back at or above it. At most one open row per subject, so a run raises an
-- anomaly once and not again while it stays open. `property_id` is the analytics property id
-- (see create_web); `subject_kind` is `goal` or `event`; `subject_slug` is the goal's slug or
-- the event's name.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE web.tracking_alert (
    id uuid PRIMARY KEY,
    -- squawk-ignore prefer-bigint-over-smallint
    property_id smallint NOT NULL,
    subject_kind text NOT NULL CHECK (subject_kind IN ('goal', 'event')),
    subject_slug text NOT NULL CHECK (char_length(subject_slug) BETWEEN 1 AND 200),
    current_count bigint NOT NULL CHECK (current_count >= 0),
    baseline double precision NOT NULL CHECK (baseline >= 0),
    opened_at timestamptz NOT NULL,
    resolved_at timestamptz
);

CREATE UNIQUE INDEX tracking_alert_open
    ON web.tracking_alert (property_id, subject_kind, subject_slug)
    WHERE resolved_at IS NULL;

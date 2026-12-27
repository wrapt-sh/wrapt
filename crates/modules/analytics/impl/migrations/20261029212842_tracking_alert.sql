-- tracking_alert: the open and past alerts of the tracking-health job (DT6b I4, PA-FR-48). One row
-- is one alert about one key event of one namespace: `volume` (under 30 % of the same-weekday
-- baseline for two hours) or `violations` (over 5 % of the event's messages break its registry
-- entry). An alert stays open, and is not raised again, until a run finds the event healthy;
-- after that it is raised again only once the cooldown since the last raise has passed. Holds
-- counts and event names only; no personal data.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE analytics.tracking_alert (
    id uuid PRIMARY KEY,
    namespace text NOT NULL CHECK (char_length(namespace) BETWEEN 1 AND 100),
    event text NOT NULL CHECK (char_length(event) BETWEEN 1 AND 64),
    kind text NOT NULL CHECK (kind IN ('volume', 'violations')),
    -- Volume: events in the window. Violations: violating events in the window.
    observed bigint NOT NULL CHECK (observed >= 0),
    -- Volume: the baseline mean. Violations: all stored events of the event in the window.
    expected double precision NOT NULL CHECK (expected >= 0),
    opened_at timestamptz NOT NULL,
    resolved_at timestamptz
);

-- At most one open alert per subject.
CREATE UNIQUE INDEX tracking_alert_open_key
    ON analytics.tracking_alert (namespace, event, kind) WHERE resolved_at IS NULL;

-- The cooldown reads the latest raise of a subject.
CREATE INDEX tracking_alert_subject_idx
    ON analytics.tracking_alert (namespace, event, kind, opened_at DESC);

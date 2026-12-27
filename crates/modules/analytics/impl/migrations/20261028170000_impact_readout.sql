-- impact_readout: the stored pre/post readouts of change annotations (ADR-0069 §2, plan DT6 D5).
-- One row per annotation, metric and metric version. Rows are `pending` (asked for, not computed;
-- `requested_at` set) until the readout service or the refresh job computes them. A row is
-- recomputed while its post window is open or its inputs change, and frozen once it was computed
-- at or after `final_at`. `result` holds the readout plus the source entity of each confounder,
-- so a reader without access to a restricted source sees a placeholder (never in an event).
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE analytics.impact_readout (
    id uuid PRIMARY KEY,
    annotation_id uuid NOT NULL REFERENCES analytics.annotation (id),
    metric_key text NOT NULL,
    metric_version bigint NOT NULL,
    inputs_hash text,
    result jsonb,
    status text NOT NULL,
    requested_at timestamptz,
    computed_at timestamptz,
    final_at timestamptz,
    CONSTRAINT impact_readout_unique UNIQUE (annotation_id, metric_key, metric_version),
    CONSTRAINT impact_readout_status_check CHECK (
        status IN ('pending', 'provisional', 'final', 'insufficient_data', 'confounded')
    ),
    CONSTRAINT impact_readout_version_check CHECK (metric_version >= 1),
    -- A computed row has its result and time; a pending one has neither.
    CONSTRAINT impact_readout_computed_check CHECK (
        (status = 'pending' AND result IS NULL AND computed_at IS NULL)
        OR (status <> 'pending' AND result IS NOT NULL AND computed_at IS NOT NULL
            AND inputs_hash IS NOT NULL)
    )
);

CREATE INDEX impact_readout_pending_idx
    ON analytics.impact_readout (requested_at) WHERE status = 'pending';
CREATE INDEX impact_readout_metric_idx ON analytics.impact_readout (metric_key, annotation_id);

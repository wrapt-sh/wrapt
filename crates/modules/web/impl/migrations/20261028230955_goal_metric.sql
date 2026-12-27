-- goal_metric: the mapping from a goal to its two catalog metrics (plan DT5 D2, B4, review M4).
-- `web.goal_metrics_sync` keeps one row per goal and unit: the deterministic catalog metric
-- (`metric_key` is the C3 key such as MET-7, `metric_version` the version the sync last wrote)
-- and the hash of the goal's resolved event match that version was made from. Archiving a goal
-- leaves its row and its metrics. The metric lives in the analytics module, so the key is plain
-- text, not a foreign key (ADR-0003).
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE web.goal_metric (
    goal_id uuid NOT NULL REFERENCES web.goal (id),
    unit text NOT NULL CHECK (unit IN ('visitor', 'session')),
    metric_key text NOT NULL CHECK (metric_key ~ '^MET-[0-9]+$'),
    metric_version bigint NOT NULL CHECK (metric_version >= 1),
    match_hash text NOT NULL CHECK (match_hash ~ '^[0-9a-f]{64}$'),
    created_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL,
    PRIMARY KEY (goal_id, unit)
);

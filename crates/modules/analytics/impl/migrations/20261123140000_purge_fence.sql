-- purge_fence: the quiesce row of the plugin purge (PL7 Analytics, ADR-0115, plan T3). One row.
-- The purge handler sets `purging_since` first (taking the row FOR UPDATE, which waits for
-- in-flight writers); every Analytics write path that runs from a job, consumer or route reads
-- the row FOR SHARE in its own transaction and writes nothing while it is set. `quiesce` tells
-- the collector to stop accepting (the snapshot carries `accepting: false`); `change_counter`
-- grows with every purge attempt so a stale enable cannot clear a later purge's fence. `enable`
-- clears the fence. collector_seen records the collector instances that asked for a snapshot and
-- the state they reported, so a purge waits until each one has flushed and stopped.
-- Expand only: an older release neither reads nor writes the tables (ADR-0003, N-1).
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE analytics.purge_fence (
    id boolean PRIMARY KEY DEFAULT true CHECK (id),
    purging_since timestamptz,
    quiesce boolean NOT NULL DEFAULT false,
    quiesce_at timestamptz,
    change_counter bigint NOT NULL DEFAULT 0
);

INSERT INTO analytics.purge_fence (id, purging_since) VALUES (true, NULL);

CREATE TABLE analytics.collector_seen (
    instance text PRIMARY KEY CHECK (length(instance) BETWEEN 1 AND 200),
    state text NOT NULL CHECK (state IN ('accepting', 'quiesced')),
    seen_at timestamptz NOT NULL
);

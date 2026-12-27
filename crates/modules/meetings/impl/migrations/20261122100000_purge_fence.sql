-- purge_fence: the quiesce row of the plugin purge (PL5, ADR-0115, plan T3 step 0). One row. The
-- purge handler sets `purging_since` first (taking the row FOR UPDATE, which waits for in-flight
-- writers); every Meetings write path that runs from a job, consumer or route reads the row FOR
-- SHARE in its own transaction and writes nothing while it is set. `enable` clears it. Expand
-- only: an older release neither reads nor writes the table (ADR-0003, N-1).
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE meetings.purge_fence (
    id boolean PRIMARY KEY DEFAULT true CHECK (id),
    purging_since timestamptz
);

INSERT INTO meetings.purge_fence (id, purging_since) VALUES (true, NULL);

-- visit: the entities each person opened recently ("visits", plan home-launchpad E8, HL1), so
-- Home's Jump back in and the palette's recents show the same list on every device. One row per
-- person and ref (an upsert moves it to the top); the write keeps the newest 200 per person. The
-- ref is canonical (a key ref such as `T-205` or `L-3/run-42`, never an external ref, no anchor)
-- and `project_id` is the entity's project as the graph had it at the visit (never the client's
-- word). Titles are not stored: the client resolves each ref again, with the reader's access.
-- Times come from the injected clock. Personal data of the person (ADR-0019): deleted on erasure
-- in both modes, included in the export.
-- Qualify every object with the crate's schema (shell.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- Profile P5 (retention plan D7): every visit updates `visited_at`, which is indexed, so HOT is
-- blocked and a lower fillfactor would only waste space.
CREATE TABLE shell.visit (
    user_id uuid NOT NULL REFERENCES identity."user" (id),
    ref text NOT NULL,
    project_id uuid NULL,
    visited_at timestamptz NOT NULL,
    PRIMARY KEY (user_id, ref),
    CONSTRAINT visit_ref_check CHECK (char_length(ref) BETWEEN 3 AND 128)
) WITH (
    autovacuum_vacuum_scale_factor = 0.05,
    autovacuum_analyze_scale_factor = 0.05
);

CREATE INDEX visit_user_project_visited_idx ON shell.visit (user_id, project_id, visited_at DESC);

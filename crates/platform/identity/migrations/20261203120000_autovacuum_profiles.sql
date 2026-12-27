-- Retention plan D7 (owner R9): autovacuum profiles for the identity tables. Metadata only: each
-- ALTER TABLE takes a brief SHARE UPDATE EXCLUSIVE lock and rewrites nothing; fillfactor applies to
-- pages written from now on.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- P3: a session update touches only `last_seen_at` and `idle_expires_at`, and neither is indexed
-- (the only index is the partial `session_user_idx` on `user_id`), so the updates are HOT.
ALTER TABLE identity.session SET (
    fillfactor = 80,
    autovacuum_vacuum_scale_factor = 0.02
);

-- P5 as the plan lists them: token use, ticket consumption and throttle counters are written on
-- every request or attempt and the rows are deleted by prune sweeps. `auth_throttle` sets the
-- indexed `updated_at` on every update, so HOT is blocked there; the other two keep the default
-- fillfactor, since the plan gives them no fillfactor either.
ALTER TABLE identity.pat SET (
    autovacuum_vacuum_scale_factor = 0.05,
    autovacuum_analyze_scale_factor = 0.05
);

ALTER TABLE identity.ticket SET (
    autovacuum_vacuum_scale_factor = 0.05,
    autovacuum_analyze_scale_factor = 0.05
);

ALTER TABLE identity.auth_throttle SET (
    autovacuum_vacuum_scale_factor = 0.05,
    autovacuum_analyze_scale_factor = 0.05
);

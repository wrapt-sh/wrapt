-- Retention plan D7 (owner R9): autovacuum profiles for the campaigns tables. `ad_account`,
-- `platform_object`, `import_run`, `ad_spend_day`, `ad_reach_window` and `task_index` use P5
-- instead of the plan's P1 and P3: their updates set indexed columns or columns in an index
-- predicate.
-- Metadata only: a brief SHARE UPDATE EXCLUSIVE lock per table, nothing rewritten; fillfactor
-- applies to pages written from now on.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE campaigns.agent_request SET (
    fillfactor = 70,
    autovacuum_vacuum_scale_factor = 0.01,
    autovacuum_vacuum_threshold = 100
);

ALTER TABLE campaigns.agent_action SET (
    fillfactor = 70,
    autovacuum_vacuum_scale_factor = 0.01,
    autovacuum_vacuum_threshold = 100
);

ALTER TABLE campaigns.ad_stage_day SET (
    fillfactor = 70,
    autovacuum_vacuum_scale_factor = 0.01,
    autovacuum_vacuum_threshold = 5000
);

ALTER TABLE campaigns.processed_event SET (
    autovacuum_vacuum_scale_factor = 0.02,
    autovacuum_vacuum_insert_scale_factor = 0.05,
    autovacuum_analyze_scale_factor = 0.1
);

ALTER TABLE campaigns.ad_account SET (
    autovacuum_vacuum_scale_factor = 0.05,
    autovacuum_analyze_scale_factor = 0.05
);

ALTER TABLE campaigns.platform_object SET (
    autovacuum_vacuum_scale_factor = 0.05,
    autovacuum_analyze_scale_factor = 0.05
);

ALTER TABLE campaigns.import_run SET (
    autovacuum_vacuum_scale_factor = 0.05,
    autovacuum_analyze_scale_factor = 0.05
);

ALTER TABLE campaigns.ad_spend_day SET (
    autovacuum_vacuum_scale_factor = 0.05,
    autovacuum_analyze_scale_factor = 0.05
);

ALTER TABLE campaigns.ad_reach_window SET (
    autovacuum_vacuum_scale_factor = 0.05,
    autovacuum_analyze_scale_factor = 0.05
);

ALTER TABLE campaigns.task_index SET (
    autovacuum_vacuum_scale_factor = 0.05,
    autovacuum_analyze_scale_factor = 0.05
);


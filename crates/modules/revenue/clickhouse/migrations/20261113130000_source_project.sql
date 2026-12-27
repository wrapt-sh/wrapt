-- Source to project mapping (ADR-0112, PJ7 T7): additive. `revenue_dict.source_project` is pushed
-- from `revenue.source.project_id` by `revenue.dict_push` (a NULL project is the first project)
-- and read through a dictionary by ClickHouse-side joins and exports. Raw Stripe tables, marts and
-- every key order stay as they are: a project move changes this row, never an event row.
CREATE TABLE IF NOT EXISTS ${revenue_dict}.source_project
(
    source_id String,
    project_id UUID,
    version UInt64,
    is_deleted UInt8 DEFAULT 0,
    updated_at DateTime64(3, 'UTC') DEFAULT now64(3)
)
ENGINE = ReplacingMergeTree(version, is_deleted)
ORDER BY source_id;

GRANT SELECT ON ${revenue_dict}.source_project TO harness_revenue_dict;

CREATE DICTIONARY IF NOT EXISTS ${revenue_dict}.source_project_dict
(
    source_id String,
    project_id UUID
)
PRIMARY KEY source_id
SOURCE(CLICKHOUSE(QUERY 'SELECT source_id, project_id FROM ${revenue_dict}.source_project FINAL WHERE is_deleted = 0' USER 'harness_revenue_dict'))
LAYOUT(COMPLEX_KEY_HASHED())
LIFETIME(MIN 60 MAX 300);

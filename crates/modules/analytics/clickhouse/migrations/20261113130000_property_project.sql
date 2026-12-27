-- Property to project mapping (ADR-0112, PJ7 T7): additive. Pushed by `analytics.property_project`
-- from `analytics.property.project_id` (a NULL project is the first project) and read through the
-- dictionary by ClickHouse-side joins and exports. Event and session tables keep their keys
-- (`property_id`); a project move changes this row, never an event row.
CREATE TABLE IF NOT EXISTS ${dim}.property_project (property_id UInt16, project_id UUID, version UInt64, is_deleted UInt8)
  ENGINE = ReplacingMergeTree(version, is_deleted) ORDER BY property_id;

GRANT SELECT ON ${dim}.property_project TO harness_dict;

CREATE DICTIONARY IF NOT EXISTS ${dim}.property_project_dict (property_id UInt16, project_id UUID)
PRIMARY KEY property_id
SOURCE(CLICKHOUSE(QUERY 'SELECT property_id, project_id FROM ${dim}.property_project FINAL WHERE is_deleted = 0' USER 'harness_dict'))
LAYOUT(COMPLEX_KEY_HASHED())
LIFETIME(MIN 60 MAX 300);

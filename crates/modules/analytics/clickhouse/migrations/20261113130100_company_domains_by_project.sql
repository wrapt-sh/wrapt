-- Company domains per project (ADR-0112, PJ7 T7b): the same registrable domain may belong to a
-- company in each project, so the dictionary is keyed (project_id, domain). Pushed by
-- `analytics.crm_sync` from `CrmExports::company_domains_by_project` (no project means the first
-- project). `company_domains` and `company_domains_dict` stay as they are.
CREATE TABLE IF NOT EXISTS ${dim}.company_domains_by_project (project_id UUID, domain String, company_id UUID, company_key String, version UInt64, is_deleted UInt8)
  ENGINE = ReplacingMergeTree(version, is_deleted) ORDER BY (project_id, domain);

GRANT SELECT ON ${dim}.company_domains_by_project TO harness_dict;

CREATE DICTIONARY IF NOT EXISTS ${dim}.company_domains_by_project_dict (project_id UUID, domain String, company_id UUID, company_key String)
PRIMARY KEY project_id, domain
SOURCE(CLICKHOUSE(QUERY 'SELECT project_id, domain, company_id, company_key FROM ${dim}.company_domains_by_project FINAL WHERE is_deleted = 0' USER 'harness_dict'))
LAYOUT(COMPLEX_KEY_HASHED())
LIFETIME(MIN 60 MAX 300);

-- Cross-module mappings (C4), pushed by harness-worker from CRM's CrmExports (ADR-0061, ADR-0062,
-- ADR-0082), and the dictionaries over them. Dictionaries reload in full every lifetime, so their
-- sources drop deleted keys.
CREATE TABLE IF NOT EXISTS ${dim}.account_company (property_id UInt16, namespace LowCardinality(String), account_id String, company_id UUID, company_key String, version UInt64, is_deleted UInt8)
  ENGINE = ReplacingMergeTree(version, is_deleted) ORDER BY (property_id, account_id);   -- keyed as CrmExports::account_companies (ADR-0082)
CREATE TABLE IF NOT EXISTS ${dim}.company_domains (domain String, company_id UUID, company_key String, version UInt64, is_deleted UInt8)
  ENGINE = ReplacingMergeTree(version, is_deleted) ORDER BY domain;
CREATE TABLE IF NOT EXISTS ${dim}.person_email (email_hmac FixedString(64), person_id UUID, person_key String, version UInt64, is_deleted UInt8)   -- V1; HMAC-SHA256 + shared pepper (ADR-0082)
  ENGINE = ReplacingMergeTree(version, is_deleted) ORDER BY email_hmac;
-- Firmographics from CrmExports::company_firmographics (ADR-0082); `removed` -> is_deleted. Revenue joins it for the V1 heatmap (ADR-0073).
CREATE TABLE IF NOT EXISTS ${dim}.crm_company_firmographics (company_id UUID, org_size LowCardinality(String),
    employee_range LowCardinality(String),       -- 1-10, 11-50, 51-200, 201-500, 501-1,000, 1,001-5,000, 5,001+
    industry LowCardinality(String), hq_country LowCardinality(String), founded_year Nullable(UInt16),
    source_kind LowCardinality(String), observed_at DateTime64(3,'UTC'), updated_at DateTime64(3,'UTC'), is_deleted UInt8)
  ENGINE = ReplacingMergeTree(updated_at, is_deleted) ORDER BY company_id;

GRANT SELECT ON ${dim}.account_company TO harness_dict;
GRANT SELECT ON ${dim}.company_domains TO harness_dict;

CREATE DICTIONARY IF NOT EXISTS ${dim}.account_company_dict (property_id UInt16, account_id String, company_id UUID, company_key String)
PRIMARY KEY property_id, account_id
SOURCE(CLICKHOUSE(QUERY 'SELECT property_id, account_id, company_id, company_key FROM ${dim}.account_company FINAL WHERE is_deleted = 0' USER 'harness_dict'))
LAYOUT(COMPLEX_KEY_HASHED())
LIFETIME(MIN 60 MAX 300);

CREATE DICTIONARY IF NOT EXISTS ${dim}.company_domains_dict (domain String, company_id UUID, company_key String)
PRIMARY KEY domain
SOURCE(CLICKHOUSE(QUERY 'SELECT domain, company_id, company_key FROM ${dim}.company_domains FINAL WHERE is_deleted = 0' USER 'harness_dict'))
LAYOUT(COMPLEX_KEY_HASHED())
LIFETIME(MIN 60 MAX 300);

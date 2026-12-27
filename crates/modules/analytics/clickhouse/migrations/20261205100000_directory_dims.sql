-- The Directory sync's dimensions (DR4 task 6, ADR-0126 section 14). `directory_companies` is the
-- base part of an organization (id, key, name, status), written by `analytics.directory_sync`
-- from `DirectoryExports`; `crm_company_facets` holds what only the CRM knows (owner,
-- relationship), written by `analytics.crm_sync` once the Directory sync owns the base dims.
-- `dim.crm_companies` stays a table with today's columns (a previous binary still inserts into it
-- and reads it): after the takeover both syncs re-materialise it as the base joined with the
-- facets. Neither table is a dictionary source, so there is no grant to `harness_dict`.
CREATE TABLE IF NOT EXISTS ${dim}.directory_companies (
    company_id UUID, company_key String, name String, status LowCardinality(String),
    version UInt64, is_deleted UInt8
) ENGINE = ReplacingMergeTree(version, is_deleted) ORDER BY company_id;
CREATE TABLE IF NOT EXISTS ${dim}.crm_company_facets (
    company_id UUID, owner_id Nullable(UUID), relationship LowCardinality(String),
    version UInt64, is_deleted UInt8
) ENGINE = ReplacingMergeTree(version, is_deleted) ORDER BY company_id;

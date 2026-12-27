-- CRM dimensions for the Analytics sync (CC6 D17, ADR-0082, ADR-0062): the company list and the
-- merge redirects, written by the job `analytics.crm_sync` from the CRM's exports. `removed` rows
-- (deleted or merged companies) become `is_deleted`; the sync's full refresh tombstones what the
-- CRM no longer exports.
CREATE TABLE IF NOT EXISTS ${dim}.crm_companies (
    company_id UUID, company_key String, name String,
    status LowCardinality(String), owner_id Nullable(UUID), relationship LowCardinality(String),
    version UInt64, is_deleted UInt8
) ENGINE = ReplacingMergeTree(version, is_deleted) ORDER BY company_id;
CREATE TABLE IF NOT EXISTS ${dim}.company_redirects (
    from_id UUID, from_key String, to_id UUID, to_key String, version UInt64, is_deleted UInt8
) ENGINE = ReplacingMergeTree(version, is_deleted) ORDER BY from_id;

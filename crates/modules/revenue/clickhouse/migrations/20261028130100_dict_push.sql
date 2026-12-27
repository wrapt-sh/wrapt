-- Tables Revenue pushes into `revenue_dict` and the customer link dictionary (DT7c D3, ADR-0075
-- section 1): excluded customers, manual MRR overrides and the Stripe customer to account/company
-- mapping. Versioned like the DT7b settings tables: a newer `version` replaces the row,
-- `is_deleted = 1` removes it. The grant user `harness_revenue_dict` comes from the DT7b migration.

-- Exclusion patterns (a Stripe customer id or an email pattern) per source.
CREATE TABLE IF NOT EXISTS ${revenue_dict}.exclusions
(
    source_id String,
    pattern String,
    version UInt64,
    is_deleted UInt8 DEFAULT 0,
    updated_at DateTime64(3, 'UTC') DEFAULT now64(3)
)
ENGINE = ReplacingMergeTree(version, is_deleted)
ORDER BY (source_id, pattern);

-- Manual MRR corrections (REV-FR-23). No reason or evidence text is stored here.
CREATE TABLE IF NOT EXISTS ${revenue_dict}.subscription_mrr_overrides
(
    source_id String,
    id String,
    stripe_subscription_id String,
    stripe_customer_id String DEFAULT '',
    mrr_cents Int64,
    currency LowCardinality(String) DEFAULT '',
    effective_from DateTime64(3, 'UTC'),
    effective_to Nullable(DateTime64(3, 'UTC')),
    version UInt64,
    is_deleted UInt8 DEFAULT 0,
    updated_at DateTime64(3, 'UTC') DEFAULT now64(3)
)
ENGINE = ReplacingMergeTree(version, is_deleted)
ORDER BY (source_id, id);

-- The Stripe customer to Harness account and company mapping (ADR-0075 section 3).
CREATE TABLE IF NOT EXISTS ${revenue_dict}.customer_links
(
    source_id String,
    stripe_customer_id String,
    account_ref String DEFAULT '',
    company_id String DEFAULT '',
    company_key String DEFAULT '',
    account_method LowCardinality(String) DEFAULT '',
    company_method LowCardinality(String) DEFAULT '',
    account_confidence Float64 DEFAULT 0,
    company_confidence Float64 DEFAULT 0,
    valid_from DateTime64(3, 'UTC') DEFAULT toDateTime64(0, 3, 'UTC'),
    version UInt64,
    is_deleted UInt8 DEFAULT 0,
    updated_at DateTime64(3, 'UTC') DEFAULT now64(3)
)
ENGINE = ReplacingMergeTree(version, is_deleted)
ORDER BY (source_id, stripe_customer_id);

GRANT SELECT ON ${revenue_dict}.exclusions TO harness_revenue_dict;
GRANT SELECT ON ${revenue_dict}.subscription_mrr_overrides TO harness_revenue_dict;
GRANT SELECT ON ${revenue_dict}.customer_links TO harness_revenue_dict;

CREATE DICTIONARY IF NOT EXISTS ${revenue_dict}.customer_links_dict
(
    source_id String,
    stripe_customer_id String,
    account_ref String DEFAULT '',
    company_id String DEFAULT '',
    company_key String DEFAULT '',
    account_method String DEFAULT '',
    company_method String DEFAULT '',
    account_confidence Float64 DEFAULT 0,
    company_confidence Float64 DEFAULT 0
)
PRIMARY KEY source_id, stripe_customer_id
SOURCE(CLICKHOUSE(QUERY 'SELECT source_id, stripe_customer_id, account_ref, company_id, company_key, account_method, company_method, account_confidence, company_confidence FROM ${revenue_dict}.customer_links FINAL WHERE is_deleted = 0' USER 'harness_revenue_dict'))
LAYOUT(COMPLEX_KEY_HASHED())
LIFETIME(MIN 60 MAX 120);

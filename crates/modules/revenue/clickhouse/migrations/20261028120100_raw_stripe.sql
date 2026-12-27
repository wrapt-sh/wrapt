-- Raw Stripe tables (ADR-0074 section 3): one MergeTree table per Stripe object, rows are
-- versions of an object (the newest `_fetched_at` wins in the dbt staging layer, ADR-0073).
-- Every table: `source_id` (the Harness Stripe source, ADR-0075), the object `id`, typed columns
-- for what the dbt models read, the `deleted` flag, the full `payload` JSON and the fetch
-- bookkeeping columns.

-- Customers.
CREATE TABLE IF NOT EXISTS ${revenue_raw}.stripe_customers
(
    source_id LowCardinality(String),
    id String,
    email String DEFAULT '',
    name String DEFAULT '',
    created_ts DateTime DEFAULT toDateTime(0),
    deleted UInt8 DEFAULT 0,
    payload String,
    _fetched_at DateTime64(3),
    _fetch_reason LowCardinality(String),
    _event_id String DEFAULT '',
    _api_version LowCardinality(String)
)
ENGINE = MergeTree
PARTITION BY toYYYYMM(_fetched_at)
ORDER BY (source_id, id, _fetched_at);

-- Products.
CREATE TABLE IF NOT EXISTS ${revenue_raw}.stripe_products
(
    source_id LowCardinality(String),
    id String,
    name String DEFAULT '',
    deleted UInt8 DEFAULT 0,
    payload String,
    _fetched_at DateTime64(3),
    _fetch_reason LowCardinality(String),
    _event_id String DEFAULT '',
    _api_version LowCardinality(String)
)
ENGINE = MergeTree
PARTITION BY toYYYYMM(_fetched_at)
ORDER BY (source_id, id, _fetched_at);

-- Prices.
CREATE TABLE IF NOT EXISTS ${revenue_raw}.stripe_prices
(
    source_id LowCardinality(String),
    id String,
    product_id String DEFAULT '',
    unit_amount Int64 DEFAULT 0,
    currency LowCardinality(String) DEFAULT '',
    recurring_interval String DEFAULT '',
    recurring_interval_count UInt32 DEFAULT 0,
    deleted UInt8 DEFAULT 0,
    payload String,
    _fetched_at DateTime64(3),
    _fetch_reason LowCardinality(String),
    _event_id String DEFAULT '',
    _api_version LowCardinality(String)
)
ENGINE = MergeTree
PARTITION BY toYYYYMM(_fetched_at)
ORDER BY (source_id, id, _fetched_at);

-- Subscriptions.
CREATE TABLE IF NOT EXISTS ${revenue_raw}.stripe_subscriptions
(
    source_id LowCardinality(String),
    id String,
    customer_id String DEFAULT '',
    status LowCardinality(String) DEFAULT '',
    current_period_start DateTime DEFAULT toDateTime(0),
    current_period_end DateTime DEFAULT toDateTime(0),
    cancel_at Nullable(DateTime),
    canceled_at Nullable(DateTime),
    created_ts DateTime DEFAULT toDateTime(0),
    deleted UInt8 DEFAULT 0,
    payload String,
    _fetched_at DateTime64(3),
    _fetch_reason LowCardinality(String),
    _event_id String DEFAULT '',
    _api_version LowCardinality(String)
)
ENGINE = MergeTree
PARTITION BY toYYYYMM(_fetched_at)
ORDER BY (source_id, id, _fetched_at);

-- Subscription items.
CREATE TABLE IF NOT EXISTS ${revenue_raw}.stripe_subscription_items
(
    source_id LowCardinality(String),
    id String,
    subscription_id String DEFAULT '',
    price_id String DEFAULT '',
    quantity UInt32 DEFAULT 0,
    deleted UInt8 DEFAULT 0,
    payload String,
    _fetched_at DateTime64(3),
    _fetch_reason LowCardinality(String),
    _event_id String DEFAULT '',
    _api_version LowCardinality(String)
)
ENGINE = MergeTree
PARTITION BY toYYYYMM(_fetched_at)
ORDER BY (source_id, id, _fetched_at);

-- Invoices.
CREATE TABLE IF NOT EXISTS ${revenue_raw}.stripe_invoices
(
    source_id LowCardinality(String),
    id String,
    customer_id String DEFAULT '',
    subscription_id String DEFAULT '',
    status LowCardinality(String) DEFAULT '',
    total Int64 DEFAULT 0,
    amount_paid Int64 DEFAULT 0,
    amount_due Int64 DEFAULT 0,
    currency LowCardinality(String) DEFAULT '',
    created_ts DateTime DEFAULT toDateTime(0),
    paid_at Nullable(DateTime),
    deleted UInt8 DEFAULT 0,
    payload String,
    _fetched_at DateTime64(3),
    _fetch_reason LowCardinality(String),
    _event_id String DEFAULT '',
    _api_version LowCardinality(String)
)
ENGINE = MergeTree
PARTITION BY toYYYYMM(_fetched_at)
ORDER BY (source_id, id, _fetched_at);

-- Invoice lines (one row per line; ordered by the invoice, not by the line id).
CREATE TABLE IF NOT EXISTS ${revenue_raw}.stripe_invoice_lines
(
    source_id LowCardinality(String),
    id String,
    invoice_id String DEFAULT '',
    customer_id String DEFAULT '',
    subscription_id String DEFAULT '',
    subscription_item_id String DEFAULT '',
    price_id String DEFAULT '',
    amount Int64 DEFAULT 0,
    currency LowCardinality(String) DEFAULT '',
    quantity UInt32 DEFAULT 0,
    period_start DateTime DEFAULT toDateTime(0),
    period_end DateTime DEFAULT toDateTime(0),
    line_order UInt32 DEFAULT 0,
    deleted UInt8 DEFAULT 0,
    payload String,
    _fetched_at DateTime64(3),
    _fetch_reason LowCardinality(String),
    _event_id String DEFAULT '',
    _api_version LowCardinality(String)
)
ENGINE = MergeTree
PARTITION BY toYYYYMM(_fetched_at)
ORDER BY (source_id, invoice_id, line_order, id, _fetched_at);

-- Charges.
CREATE TABLE IF NOT EXISTS ${revenue_raw}.stripe_charges
(
    source_id LowCardinality(String),
    id String,
    invoice_id String DEFAULT '',
    customer_id String DEFAULT '',
    amount Int64 DEFAULT 0,
    amount_refunded Int64 DEFAULT 0,
    currency LowCardinality(String) DEFAULT '',
    status LowCardinality(String) DEFAULT '',
    created_ts DateTime DEFAULT toDateTime(0),
    deleted UInt8 DEFAULT 0,
    payload String,
    _fetched_at DateTime64(3),
    _fetch_reason LowCardinality(String),
    _event_id String DEFAULT '',
    _api_version LowCardinality(String)
)
ENGINE = MergeTree
PARTITION BY toYYYYMM(_fetched_at)
ORDER BY (source_id, id, _fetched_at);

-- Refunds.
CREATE TABLE IF NOT EXISTS ${revenue_raw}.stripe_refunds
(
    source_id LowCardinality(String),
    id String,
    charge_id String DEFAULT '',
    amount Int64 DEFAULT 0,
    currency LowCardinality(String) DEFAULT '',
    status LowCardinality(String) DEFAULT '',
    reason String DEFAULT '',
    balance_transaction_id String DEFAULT '',
    created_ts DateTime DEFAULT toDateTime(0),
    deleted UInt8 DEFAULT 0,
    payload String,
    _fetched_at DateTime64(3),
    _fetch_reason LowCardinality(String),
    _event_id String DEFAULT '',
    _api_version LowCardinality(String)
)
ENGINE = MergeTree
PARTITION BY toYYYYMM(_fetched_at)
ORDER BY (source_id, id, _fetched_at);

-- Balance transactions. `stripe_source_id` is Stripe's own `source` field (the source schema called it `source_id`, which now means the Harness source; plan D4.1).
CREATE TABLE IF NOT EXISTS ${revenue_raw}.stripe_balance_transactions
(
    source_id LowCardinality(String),
    id String,
    stripe_source_id String DEFAULT '',
    type String DEFAULT '',
    amount Int64 DEFAULT 0,
    fee Int64 DEFAULT 0,
    net Int64 DEFAULT 0,
    currency LowCardinality(String) DEFAULT '',
    created_ts DateTime DEFAULT toDateTime(0),
    available_on DateTime DEFAULT toDateTime(0),
    deleted UInt8 DEFAULT 0,
    payload String,
    _fetched_at DateTime64(3),
    _fetch_reason LowCardinality(String),
    _event_id String DEFAULT '',
    _api_version LowCardinality(String)
)
ENGINE = MergeTree
PARTITION BY toYYYYMM(_fetched_at)
ORDER BY (source_id, id, _fetched_at);

-- Credit notes.
CREATE TABLE IF NOT EXISTS ${revenue_raw}.stripe_credit_notes
(
    source_id LowCardinality(String),
    id String,
    invoice_id String DEFAULT '',
    customer_id String DEFAULT '',
    status LowCardinality(String) DEFAULT '',
    type String DEFAULT '',
    reason String DEFAULT '',
    amount Int64 DEFAULT 0,
    total Int64 DEFAULT 0,
    currency LowCardinality(String) DEFAULT '',
    created_ts DateTime DEFAULT toDateTime(0),
    deleted UInt8 DEFAULT 0,
    payload String,
    _fetched_at DateTime64(3),
    _fetch_reason LowCardinality(String),
    _event_id String DEFAULT '',
    _api_version LowCardinality(String)
)
ENGINE = MergeTree
PARTITION BY toYYYYMM(_fetched_at)
ORDER BY (source_id, id, _fetched_at);

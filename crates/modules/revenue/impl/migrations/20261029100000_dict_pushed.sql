-- dict_pushed: what Revenue last pushed to `revenue_dict` (DT7c D10, E1). One row per pushed
-- dictionary row: the version it was written with (a newer push of the same key always gets a
-- higher one, also for a removed row), a hash of its content and the row itself, so a table is
-- pushed by comparing the current Postgres rows with this one, and the six-hourly full push
-- repeats the same versions (ReplacingMergeTree keeps the latest, so a repeat changes nothing).
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE revenue.dict_pushed (
    table_name text NOT NULL CHECK (table_name IN ('seat_settings', 'price_overrides', 'subscription_mrr_overrides', 'exclusions', 'customer_links')),
    key text NOT NULL,
    version bigint NOT NULL CHECK (version > 0),
    hash text NOT NULL,
    deleted boolean NOT NULL DEFAULT false,
    row jsonb NOT NULL,
    pushed_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (table_name, key)
);

-- price_notified: the checkpoint of `revenue.price.changed` (CP0, ADR-0111): for each price of a
-- source, the hash of the state last announced and whether it was active, so a change is announced
-- once, in the transaction that records it. `source.catalog_expanded_at` marks a source whose
-- prices were re-fetched with `currency_options` and nested tiers (the one-time catalog re-fetch).
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE revenue.price_notified (
    source_id uuid NOT NULL REFERENCES revenue.source (id),
    price_id text NOT NULL,
    notified_hash text NOT NULL,
    notified_active boolean NOT NULL DEFAULT true,
    notified_at timestamptz NOT NULL,
    PRIMARY KEY (source_id, price_id)
);

ALTER TABLE revenue.source ADD COLUMN catalog_expanded_at timestamptz NULL;

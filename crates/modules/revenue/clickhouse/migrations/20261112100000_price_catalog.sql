-- The price catalog (ADR-0111 amendment, CP0): the current state of every Stripe price with its
-- product, read straight from the raw tables. It is a view over raw only (no build database, no
-- cutoff), so a price written a second ago is visible without a build. The latest raw row of an
-- object wins (`argMax` by `_fetched_at`); an object whose latest row is a tombstone is hidden.
-- The wide objects (tiers, currency options, transform quantity, custom amount) stay JSON strings
-- for the module to parse.
CREATE VIEW IF NOT EXISTS ${revenue_raw}.price_catalog AS
SELECT
    p.source_id AS source_id,
    p.id AS price_id,
    JSONExtractString(p.latest, 'product') AS product_id,
    JSONExtractBool(p.latest, 'active') AS active,
    JSONExtractString(p.latest, 'billing_scheme') AS billing_scheme,
    JSONExtractString(p.latest, 'tiers_mode') AS tiers_mode,
    JSONExtractString(p.latest, 'unit_amount_decimal') AS unit_amount_decimal,
    JSONExtractString(p.latest, 'currency') AS currency,
    JSONExtractString(p.latest, 'recurring', 'interval') AS recurring_interval,
    JSONExtractUInt(p.latest, 'recurring', 'interval_count') AS recurring_interval_count,
    JSONExtractString(p.latest, 'type') AS price_type,
    JSONExtractString(p.latest, 'recurring', 'usage_type') AS usage_type,
    JSONExtractString(p.latest, 'nickname') AS nickname,
    JSONExtractString(p.latest, 'lookup_key') AS lookup_key,
    JSONExtractRaw(p.latest, 'tiers') AS tiers,
    JSONExtractRaw(p.latest, 'currency_options') AS currency_options,
    JSONExtractRaw(p.latest, 'transform_quantity') AS transform_quantity,
    JSONExtractRaw(p.latest, 'custom_unit_amount') AS custom_unit_amount,
    pr.id != '' AS product_known,
    pr.product_name AS product_name,
    JSONExtractBool(pr.latest, 'active') AS product_active,
    JSONExtractString(pr.latest, 'unit_label') AS product_unit_label
FROM
(
    SELECT
        source_id,
        id,
        argMax(payload, _fetched_at) AS latest,
        argMax(deleted, _fetched_at) AS last_deleted
    FROM ${revenue_raw}.stripe_prices
    GROUP BY source_id, id
    HAVING last_deleted = 0
) AS p
LEFT JOIN
(
    SELECT
        source_id,
        id,
        argMax(payload, _fetched_at) AS latest,
        JSONExtractString(argMax(payload, _fetched_at), 'name') AS product_name,
        argMax(deleted, _fetched_at) AS last_deleted
    FROM ${revenue_raw}.stripe_products
    GROUP BY source_id, id
    HAVING last_deleted = 0
) AS pr ON pr.source_id = p.source_id AND pr.id = JSONExtractString(p.latest, 'product');

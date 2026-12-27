-- Synthetic seed loader for ${revenue_raw}.stripe_prices. The data (ndjson envelopes) arrives on stdin.
-- Mirrors what DT7c's Stripe ingestion writer must produce for the typed columns of this table.
INSERT INTO ${revenue_raw}.stripe_prices (source_id, id, product_id, unit_amount, currency, recurring_interval, recurring_interval_count, deleted, payload, _fetched_at, _fetch_reason, _event_id, _api_version)
SELECT
    if(JSONHas(line, 'source_id'), JSONExtractString(line, 'source_id'), 'demo') AS source_id,
    JSONExtractString(payload, 'id') AS id,
    JSONExtractString(payload, 'product') AS product_id,
    JSONExtractInt(payload, 'unit_amount') AS unit_amount,
    JSONExtractString(payload, 'currency') AS currency,
    JSONExtractString(payload, 'recurring', 'interval') AS recurring_interval,
    toUInt32(JSONExtractUInt(payload, 'recurring', 'interval_count')) AS recurring_interval_count,
    toUInt8(JSONExtractBool(line, 'deleted')) AS deleted,
    JSONExtractRaw(line, 'object') AS payload,
    parseDateTime64BestEffort(JSONExtractString(line, 'fetched_at'), 3, 'UTC') AS _fetched_at,
    'backfill' AS _fetch_reason,
    '' AS _event_id,
    '2024-11-20.acacia' AS _api_version
FROM input('line String')
FORMAT JSONAsString

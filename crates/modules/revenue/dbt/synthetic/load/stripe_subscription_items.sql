-- Synthetic seed loader for ${revenue_raw}.stripe_subscription_items. The data (ndjson envelopes) arrives on stdin.
-- Mirrors what DT7c's Stripe ingestion writer must produce for the typed columns of this table.
INSERT INTO ${revenue_raw}.stripe_subscription_items (source_id, id, subscription_id, price_id, quantity, deleted, payload, _fetched_at, _fetch_reason, _event_id, _api_version)
SELECT
    if(JSONHas(line, 'source_id'), JSONExtractString(line, 'source_id'), 'demo') AS source_id,
    JSONExtractString(payload, 'id') AS id,
    JSONExtractString(payload, 'subscription') AS subscription_id,
    JSONExtractString(payload, 'price', 'id') AS price_id,
    toUInt32(JSONExtractUInt(payload, 'quantity')) AS quantity,
    toUInt8(JSONExtractBool(line, 'deleted')) AS deleted,
    JSONExtractRaw(line, 'object') AS payload,
    parseDateTime64BestEffort(JSONExtractString(line, 'fetched_at'), 3, 'UTC') AS _fetched_at,
    'backfill' AS _fetch_reason,
    '' AS _event_id,
    '2024-11-20.acacia' AS _api_version
FROM input('line String')
FORMAT JSONAsString

-- Synthetic seed loader for ${revenue_raw}.stripe_subscriptions. The data (ndjson envelopes) arrives on stdin.
-- Mirrors what DT7c's Stripe ingestion writer must produce for the typed columns of this table.
INSERT INTO ${revenue_raw}.stripe_subscriptions (source_id, id, customer_id, status, current_period_start, current_period_end, cancel_at, canceled_at, created_ts, deleted, payload, _fetched_at, _fetch_reason, _event_id, _api_version)
SELECT
    if(JSONHas(line, 'source_id'), JSONExtractString(line, 'source_id'), 'demo') AS source_id,
    JSONExtractString(payload, 'id') AS id,
    JSONExtractString(payload, 'customer') AS customer_id,
    JSONExtractString(payload, 'status') AS status,
    toDateTime(JSONExtractUInt(payload, 'current_period_start')) AS current_period_start,
    toDateTime(JSONExtractUInt(payload, 'current_period_end')) AS current_period_end,
    toDateTime(nullIf(JSONExtractUInt(payload, 'cancel_at'), 0)) AS cancel_at,
    toDateTime(nullIf(JSONExtractUInt(payload, 'canceled_at'), 0)) AS canceled_at,
    toDateTime(JSONExtractUInt(payload, 'created')) AS created_ts,
    toUInt8(JSONExtractBool(line, 'deleted')) AS deleted,
    JSONExtractRaw(line, 'object') AS payload,
    parseDateTime64BestEffort(JSONExtractString(line, 'fetched_at'), 3, 'UTC') AS _fetched_at,
    'backfill' AS _fetch_reason,
    '' AS _event_id,
    '2024-11-20.acacia' AS _api_version
FROM input('line String')
FORMAT JSONAsString

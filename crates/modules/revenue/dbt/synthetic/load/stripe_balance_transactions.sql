-- Synthetic seed loader for ${revenue_raw}.stripe_balance_transactions. The data (ndjson envelopes) arrives on stdin.
-- Mirrors what DT7c's Stripe ingestion writer must produce for the typed columns of this table.
INSERT INTO ${revenue_raw}.stripe_balance_transactions (source_id, id, stripe_source_id, type, amount, fee, net, currency, created_ts, available_on, deleted, payload, _fetched_at, _fetch_reason, _event_id, _api_version)
SELECT
    if(JSONHas(line, 'source_id'), JSONExtractString(line, 'source_id'), 'demo') AS source_id,
    JSONExtractString(payload, 'id') AS id,
    JSONExtractString(payload, 'source') AS stripe_source_id,
    JSONExtractString(payload, 'type') AS type,
    JSONExtractInt(payload, 'amount') AS amount,
    JSONExtractInt(payload, 'fee') AS fee,
    JSONExtractInt(payload, 'net') AS net,
    JSONExtractString(payload, 'currency') AS currency,
    toDateTime(JSONExtractUInt(payload, 'created')) AS created_ts,
    toDateTime(JSONExtractUInt(payload, 'available_on')) AS available_on,
    toUInt8(JSONExtractBool(line, 'deleted')) AS deleted,
    JSONExtractRaw(line, 'object') AS payload,
    parseDateTime64BestEffort(JSONExtractString(line, 'fetched_at'), 3, 'UTC') AS _fetched_at,
    'backfill' AS _fetch_reason,
    '' AS _event_id,
    '2024-11-20.acacia' AS _api_version
FROM input('line String')
FORMAT JSONAsString

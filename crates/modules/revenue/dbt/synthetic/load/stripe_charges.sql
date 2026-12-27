-- Synthetic seed loader for ${revenue_raw}.stripe_charges. The data (ndjson envelopes) arrives on stdin.
-- Mirrors what DT7c's Stripe ingestion writer must produce for the typed columns of this table.
INSERT INTO ${revenue_raw}.stripe_charges (source_id, id, invoice_id, customer_id, amount, amount_refunded, currency, status, created_ts, deleted, payload, _fetched_at, _fetch_reason, _event_id, _api_version)
SELECT
    if(JSONHas(line, 'source_id'), JSONExtractString(line, 'source_id'), 'demo') AS source_id,
    JSONExtractString(payload, 'id') AS id,
    JSONExtractString(payload, 'invoice') AS invoice_id,
    JSONExtractString(payload, 'customer') AS customer_id,
    JSONExtractInt(payload, 'amount') AS amount,
    JSONExtractInt(payload, 'amount_refunded') AS amount_refunded,
    JSONExtractString(payload, 'currency') AS currency,
    JSONExtractString(payload, 'status') AS status,
    toDateTime(JSONExtractUInt(payload, 'created')) AS created_ts,
    toUInt8(JSONExtractBool(line, 'deleted')) AS deleted,
    JSONExtractRaw(line, 'object') AS payload,
    parseDateTime64BestEffort(JSONExtractString(line, 'fetched_at'), 3, 'UTC') AS _fetched_at,
    'backfill' AS _fetch_reason,
    '' AS _event_id,
    '2024-11-20.acacia' AS _api_version
FROM input('line String')
FORMAT JSONAsString

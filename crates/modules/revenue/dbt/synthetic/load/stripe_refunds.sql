-- Synthetic seed loader for ${revenue_raw}.stripe_refunds. The data (ndjson envelopes) arrives on stdin.
-- Mirrors what DT7c's Stripe ingestion writer must produce for the typed columns of this table.
INSERT INTO ${revenue_raw}.stripe_refunds (source_id, id, charge_id, amount, currency, status, reason, balance_transaction_id, created_ts, deleted, payload, _fetched_at, _fetch_reason, _event_id, _api_version)
SELECT
    if(JSONHas(line, 'source_id'), JSONExtractString(line, 'source_id'), 'demo') AS source_id,
    JSONExtractString(payload, 'id') AS id,
    JSONExtractString(payload, 'charge') AS charge_id,
    JSONExtractInt(payload, 'amount') AS amount,
    JSONExtractString(payload, 'currency') AS currency,
    JSONExtractString(payload, 'status') AS status,
    JSONExtractString(payload, 'reason') AS reason,
    JSONExtractString(payload, 'balance_transaction') AS balance_transaction_id,
    toDateTime(JSONExtractUInt(payload, 'created')) AS created_ts,
    toUInt8(JSONExtractBool(line, 'deleted')) AS deleted,
    JSONExtractRaw(line, 'object') AS payload,
    parseDateTime64BestEffort(JSONExtractString(line, 'fetched_at'), 3, 'UTC') AS _fetched_at,
    'backfill' AS _fetch_reason,
    '' AS _event_id,
    '2024-11-20.acacia' AS _api_version
FROM input('line String')
FORMAT JSONAsString

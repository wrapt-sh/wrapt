-- Synthetic seed loader for ${revenue_raw}.stripe_invoices. The data (ndjson envelopes) arrives on stdin.
-- Mirrors what DT7c's Stripe ingestion writer must produce for the typed columns of this table.
INSERT INTO ${revenue_raw}.stripe_invoices (source_id, id, customer_id, subscription_id, status, total, amount_paid, amount_due, currency, created_ts, paid_at, deleted, payload, _fetched_at, _fetch_reason, _event_id, _api_version)
SELECT
    if(JSONHas(line, 'source_id'), JSONExtractString(line, 'source_id'), 'demo') AS source_id,
    JSONExtractString(payload, 'id') AS id,
    JSONExtractString(payload, 'customer') AS customer_id,
    JSONExtractString(payload, 'subscription') AS subscription_id,
    JSONExtractString(payload, 'status') AS status,
    JSONExtractInt(payload, 'total') AS total,
    JSONExtractInt(payload, 'amount_paid') AS amount_paid,
    JSONExtractInt(payload, 'amount_due') AS amount_due,
    JSONExtractString(payload, 'currency') AS currency,
    toDateTime(JSONExtractUInt(payload, 'created')) AS created_ts,
    toDateTime(nullIf(JSONExtractUInt(payload, 'status_transitions', 'paid_at'), 0)) AS paid_at,
    toUInt8(JSONExtractBool(line, 'deleted')) AS deleted,
    JSONExtractRaw(line, 'object') AS payload,
    parseDateTime64BestEffort(JSONExtractString(line, 'fetched_at'), 3, 'UTC') AS _fetched_at,
    'backfill' AS _fetch_reason,
    '' AS _event_id,
    '2024-11-20.acacia' AS _api_version
FROM input('line String')
FORMAT JSONAsString

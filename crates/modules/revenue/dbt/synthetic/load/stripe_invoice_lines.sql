-- Synthetic seed loader for ${revenue_raw}.stripe_invoice_lines. The data (ndjson envelopes) arrives on stdin.
-- Mirrors what DT7c's Stripe ingestion writer must produce for the typed columns of this table.
INSERT INTO ${revenue_raw}.stripe_invoice_lines (source_id, id, invoice_id, customer_id, subscription_id, subscription_item_id, price_id, amount, currency, quantity, period_start, period_end, line_order, deleted, payload, _fetched_at, _fetch_reason, _event_id, _api_version)
SELECT
    if(JSONHas(line, 'source_id'), JSONExtractString(line, 'source_id'), 'demo') AS source_id,
    JSONExtractString(payload, 'id') AS id,
    JSONExtractString(line, 'invoice_id') AS invoice_id,
    JSONExtractString(line, 'customer_id') AS customer_id,
    JSONExtractString(payload, 'subscription') AS subscription_id,
    JSONExtractString(payload, 'subscription_item') AS subscription_item_id,
    JSONExtractString(payload, 'price', 'id') AS price_id,
    JSONExtractInt(payload, 'amount') AS amount,
    JSONExtractString(payload, 'currency') AS currency,
    toUInt32(JSONExtractUInt(payload, 'quantity')) AS quantity,
    toDateTime(JSONExtractUInt(payload, 'period', 'start')) AS period_start,
    toDateTime(JSONExtractUInt(payload, 'period', 'end')) AS period_end,
    toUInt32(JSONExtractUInt(line, 'line_order')) AS line_order,
    toUInt8(JSONExtractBool(line, 'deleted')) AS deleted,
    JSONExtractRaw(line, 'object') AS payload,
    parseDateTime64BestEffort(JSONExtractString(line, 'fetched_at'), 3, 'UTC') AS _fetched_at,
    'backfill' AS _fetch_reason,
    '' AS _event_id,
    '2024-11-20.acacia' AS _api_version
FROM input('line String')
FORMAT JSONAsString

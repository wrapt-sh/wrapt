-- Cash per day over a period; prepayments are the paid annual and quarterly invoice lines of the
-- day. Parameters: source, from, to. Placeholder: ${build}.
SELECT
    CAST(d.date AS String) AS date,
    CAST(d.gross AS Int64) AS gross,
    CAST(ifNull(pre.amount, 0) AS Int64) AS prepayments,
    CAST(d.refunds AS Int64) AS refunds,
    CAST(d.fees AS Int64) AS fees
FROM
(
    SELECT date, sum(gross_cash_in) AS gross, sum(refunds) AS refunds, sum(transaction_fees) AS fees
    FROM ${build}.cashflow_daily
    WHERE ({source:String} = 'all' OR source_id = {source:String}) AND date >= {from:Date} AND date <= {to:Date}
    GROUP BY date
) AS d
LEFT JOIN
(
    SELECT toDate(invoice_created_ts, {tz:String}) AS date, sum(amount) AS amount
    FROM ${build}.stg_stripe__invoice_lines
    WHERE ({source:String} = 'all' OR source_id = {source:String}) AND invoice_status = 'paid' AND line_type = 'subscription'
        AND (line_recurring_interval = 'year' OR line_recurring_interval_count >= 3)
        AND toDate(invoice_created_ts, {tz:String}) >= {from:Date} AND toDate(invoice_created_ts, {tz:String}) <= {to:Date}
    GROUP BY date
) AS pre
    ON pre.date = d.date
ORDER BY d.date

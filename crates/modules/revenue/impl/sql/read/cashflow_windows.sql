-- Cash collected in the five windows ending on `as_of`: today, the 7 days and the 30 days up to it,
-- the 30 days before those, all time. Parameters: source, as_of. One row. Placeholder: ${build}.
SELECT
    CAST(sumIf(gross_cash_in, date = {as_of:Date}) AS Int64) AS today_gross,
    CAST(sumIf(refunds, date = {as_of:Date}) AS Int64) AS today_refunds,
    CAST(sumIf(transaction_fees, date = {as_of:Date}) AS Int64) AS today_fees,
    CAST(sumIf(gross_cash_in, date > {as_of:Date} - 7) AS Int64) AS d7_gross,
    CAST(sumIf(refunds, date > {as_of:Date} - 7) AS Int64) AS d7_refunds,
    CAST(sumIf(transaction_fees, date > {as_of:Date} - 7) AS Int64) AS d7_fees,
    CAST(sumIf(gross_cash_in, date > {as_of:Date} - 30) AS Int64) AS d30_gross,
    CAST(sumIf(refunds, date > {as_of:Date} - 30) AS Int64) AS d30_refunds,
    CAST(sumIf(transaction_fees, date > {as_of:Date} - 30) AS Int64) AS d30_fees,
    CAST(sumIf(gross_cash_in, date <= {as_of:Date} - 30 AND date > {as_of:Date} - 60) AS Int64) AS prev30_gross,
    CAST(sumIf(refunds, date <= {as_of:Date} - 30 AND date > {as_of:Date} - 60) AS Int64) AS prev30_refunds,
    CAST(sumIf(transaction_fees, date <= {as_of:Date} - 30 AND date > {as_of:Date} - 60) AS Int64) AS prev30_fees,
    CAST(sum(gross_cash_in) AS Int64) AS all_gross,
    CAST(sum(refunds) AS Int64) AS all_refunds,
    CAST(sum(transaction_fees) AS Int64) AS all_fees
FROM ${build}.cashflow_daily
WHERE ({source:String} = 'all' OR source_id = {source:String}) AND date <= {as_of:Date}

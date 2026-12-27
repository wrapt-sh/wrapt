-- Seats of the paying customers of a source (or all): paid, free, customers with an unlimited
-- line, and the customers without one (for the average). Parameters: source. Placeholder: ${build}.
SELECT
    CAST(sum(paid_seats) AS Int64) AS paid,
    CAST(sum(free_seats) AS Int64) AS free,
    CAST(countIf(unlimited > 0) AS Int64) AS unlimited_customers,
    CAST(sumIf(paid_seats, unlimited = 0) AS Int64) AS paid_without_unlimited,
    CAST(countIf(unlimited = 0) AS Int64) AS customers_without_unlimited
FROM
(
    SELECT source_id, customer_id, sum(paid_seats) AS paid_seats, sum(free_seats) AS free_seats, sum(unlimited_lines) AS unlimited
    FROM ${build}.subscription_mrr
    WHERE mrr > 0 AND ({source:String} = 'all' OR source_id = {source:String})
    GROUP BY source_id, customer_id
)

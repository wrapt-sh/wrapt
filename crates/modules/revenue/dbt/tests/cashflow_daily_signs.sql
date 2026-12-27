-- Deducted columns (discounts, taxes, transaction_fees, refunds) are stored
-- as non-negative amounts; the UI renders them as negative. Violations here
-- would flip signs in the downstream Gross/Net math.
--
-- `balance` is intentionally signed — it can be negative (chargebacks,
-- dispute reserves) — so it is not checked here.
select source_id, date, currency,
       discounts, taxes, transaction_fees, refunds
from {{ ref('cashflow_daily') }}
where discounts < 0
   or taxes < 0
   or transaction_fees < 0
   or refunds < 0

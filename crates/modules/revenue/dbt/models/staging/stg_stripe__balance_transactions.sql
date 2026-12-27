-- Stripe balance transactions are the authoritative record of money movements
-- affecting the Stripe balance: gross amounts, per-event fees, payouts, and
-- adjustments (chargebacks, disputes, manual corrections).
--
-- The cashflow mart uses this table for two pieces:
--   - transaction_fees: fee column, summed for type IN ('charge','refund',
--                       'application_fee','stripe_fee')
--   - balance:          amount column, summed for type = 'adjustment'
-- Payout + transfer types are INTENTIONALLY EXCLUDED from cash flow — those
-- move money from Stripe to bank, not new inflows. Including them would
-- double-count the underlying charges.
select
    source_id,
    id as balance_transaction_id,
    stripe_source_id,
    type,
    amount,
    fee,
    net,
    currency,
    created_ts,
    available_on,
    payload
from (
    select *
    from {{ stripe_source('stripe_balance_transactions') }}
    order by _fetched_at desc
    limit 1 by source_id, id
)
where deleted = 0

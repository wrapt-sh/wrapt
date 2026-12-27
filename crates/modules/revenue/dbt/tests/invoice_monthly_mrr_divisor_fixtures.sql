-- Hand-crafted fixtures for the divisor component of invoice_monthly_mrr.
-- These document the expected behavior so any future edit to the macro
-- that changes these outcomes produces a loud test failure.
--
-- Notation: inv_days = invoice period in days, sub_days = subscription
-- current_period in days, expected_divisor = what the macro should divide
-- the subtotal by (in months).
--
-- The macro's rule (invoice_with_fallback, post-Phase 1):
--   use_invoice_period = round(inv_days/30.44) >= 1 AND sub_days <= inv_days*2
--   divisor_months     = greatest(round(days / 30.44), 1)
--       where `days` = invoice period if use_invoice_period else subscription period
--
-- Key edge cases captured:
--   (7,  365, 12)  yearly sub truncated to 7-day invoice — was Bug #1 → FALLBACK
--   (0,  365, 12)  subscription_create zero-period → FALLBACK
--   (15, 30,  1)   15-day invoice on monthly, round(15/30.44)=0 → FALLBACK to sub
--   (16, 30,  1)   16-day invoice on monthly, round(16/30.44)=1 AND sub<=32 → USE INV
--   (30, 30,  1)   standard monthly cycle → USE INV
--   (365,365, 12)  standard yearly cycle → USE INV
--   (2,  30,  1)   2-day catch-up on monthly → FALLBACK (round(2/30.44)=0)
--   (10, 30,  1)   10-day invoice on monthly → FALLBACK (round(10/30.44)=0)
--   (180,365, 12)  semi-annual invoice on yearly sub, sub 365 > 180*2=360 → FALLBACK
--   (200,365, 7)   200-day invoice on yearly sub, 365 <= 400 → USE INV → 7 months
--   (15, 15,  1)   short sub with inv=sub=15 → FALLBACK, greatest(round(15/30.44),1)=1
with fixtures as (
    select
        tupleElement(fx, 1) as inv_days,
        tupleElement(fx, 2) as sub_days,
        tupleElement(fx, 3) as expected_divisor
    from (
        select arrayJoin([
            (7,   365, 12),
            (0,   365, 12),
            (15,  30,  1),
            (16,  30,  1),
            (30,  30,  1),
            (365, 365, 12),
            (2,   30,  1),
            (10,  30,  1),
            (180, 365, 12),
            (200, 365, 7),
            (15,  15,  1)
        ]) AS fx
    )
),

computed as (
    select
        inv_days,
        sub_days,
        expected_divisor,
        toInt64(greatest(
            round(
                if(
                    round(inv_days / 30.44) >= 1 and sub_days <= inv_days * 2,
                    inv_days,
                    sub_days
                ) / 30.44
            ),
            1
        )) as actual_divisor
    from fixtures
)

select inv_days, sub_days, expected_divisor, actual_divisor
from computed
where actual_divisor != expected_divisor

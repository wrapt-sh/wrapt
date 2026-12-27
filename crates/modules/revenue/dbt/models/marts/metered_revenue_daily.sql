-- Metered (usage-based) revenue per day, broken down by plan.
--
-- Filters to invoice lines whose price is `usage_type = 'metered'` on invoices
-- in status `paid` or `open` (excludes draft/void/uncollectible). Date
-- attribution uses the line's `period_end` (= when the metered usage window
-- closes / when we actually billed for it).
--
-- Paid and open amounts are kept as separate columns so the UI can stack
-- them. `plan_key` uses the same seat_category resolution chain as
-- subscription_item_classified (price_overrides_dict → price metadata →
-- product metadata → product_name → 'unclassified') so per-tenant overrides
-- stay consistent across pages.
--
-- Invariants:
--   paid_amount_cents  >= 0 (metered line amounts can't be negative)
--   open_amount_cents  >= 0
--   line_count         >= 1

{{ config(
    materialized='table',
    order_by='(source_id, date, plan_key)'
) }}

with metered_lines as (
    select
        il.source_id                                    as source_id,
        toDate(il.period_end)                           as date,
        il.price_id                                     as price_id,
        il.amount                                       as amount,
        il.invoice_status                               as invoice_status,
        il.currency                                     as currency,
        pr.product_id                                   as product_id
    from {{ ref('stg_stripe__invoice_lines') }} il
    inner join {{ ref('stg_stripe__prices') }} pr
        on il.source_id = pr.source_id
       and il.price_id = pr.price_id
    where pr.usage_type = 'metered'
      and il.invoice_status in ('paid', 'open')
),

enriched as (
    select
        ml.source_id                                    as source_id,
        ml.date                                         as date,
        ml.price_id                                     as price_id,
        ml.product_id                                   as product_id,
        ml.amount                                       as amount,
        ml.invoice_status                               as invoice_status,
        ml.currency                                     as currency,
        pd.product_name                                 as product_name,
        -- Per-tenant seat-category metadata key (defaults to 'product_name').
        -- Override applied last via price_overrides_dict.override_category.
        -- Same resolution chain as subscription_item_classified so plan labels
        -- stay consistent across pages.
        coalesce(
            nullIf(
                dictGetOrDefault(
                    'revenue_dict.price_overrides_dict',
                    'override_category',
                    (ml.source_id, ml.price_id),
                    ''
                ),
                ''
            ),
            nullIf(
                pr.price_metadata[
                    dictGetOrDefault(
                        'revenue_dict.seat_settings_dict',
                        'seat_metadata_key',
                        tuple(ml.source_id),
                        'product_name'
                    )
                ],
                ''
            ),
            nullIf(
                pd.product_metadata[
                    dictGetOrDefault(
                        'revenue_dict.seat_settings_dict',
                        'seat_metadata_key',
                        tuple(ml.source_id),
                        'product_name'
                    )
                ],
                ''
            ),
            nullIf(pd.product_name, ''),
            'unclassified'
        )                                               as plan_key
    from metered_lines ml
    left join {{ ref('stg_stripe__prices') }} pr
        on ml.source_id = pr.source_id
       and ml.price_id = pr.price_id
    left join {{ ref('stg_stripe__products') }} pd
        on pr.source_id = pd.source_id
       and pr.product_id = pd.product_id
)

select
    source_id,
    date,
    plan_key,
    product_id,
    product_name,
    currency,
    toInt64(sum(if(invoice_status = 'paid', amount, 0))) as paid_amount_cents,
    toInt64(sum(if(invoice_status = 'open', amount, 0))) as open_amount_cents,
    count(*)                                             as line_count
from enriched
group by source_id, date, plan_key, product_id, product_name, currency

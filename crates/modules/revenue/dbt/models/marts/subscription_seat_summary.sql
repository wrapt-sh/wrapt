-- Per-subscription seat breakdown. One row per (source_id, subscription_id)
-- with paid/free/unlimited counts split by item_kind, plus per-category maps.
-- Feeds subscription_mrr and customer_snapshot.

{{ config(
    materialized='table',
    order_by='(source_id, subscription_id)'
) }}

with paid_by_cat as (
    select
        source_id, subscription_id, seat_category,
        toUInt64(sum(quantity)) as q
    from {{ ref('subscription_item_classified') }}
    where item_kind = 'paid_seat'
    group by source_id, subscription_id, seat_category
),

free_finite_by_cat as (
    select
        source_id, subscription_id, seat_category,
        toUInt64(sum(quantity)) as q
    from {{ ref('subscription_item_classified') }}
    where item_kind = 'free_seat' and is_unlimited = 0
    group by source_id, subscription_id, seat_category
),

paid_maps as (
    select
        source_id, subscription_id,
        CAST(
            (groupArray(seat_category), groupArray(q)) AS Map(String, UInt64)
        ) as paid_by_category
    from paid_by_cat
    group by source_id, subscription_id
),

free_maps as (
    select
        source_id, subscription_id,
        CAST(
            (groupArray(seat_category), groupArray(q)) AS Map(String, UInt64)
        ) as free_by_category
    from free_finite_by_cat
    group by source_id, subscription_id
),

unlimited_cats as (
    select
        source_id, subscription_id,
        groupUniqArray(seat_category) as unlimited_categories,
        toUInt64(count())              as unlimited_lines
    from {{ ref('subscription_item_classified') }}
    where item_kind = 'free_seat' and is_unlimited = 1
    group by source_id, subscription_id
),

metered_counts as (
    select
        source_id, subscription_id,
        toUInt64(count()) as metered_items
    from {{ ref('subscription_item_classified') }}
    where item_kind = 'metered'
    group by source_id, subscription_id
),

totals as (
    select
        source_id, subscription_id,
        toUInt64(sumIf(quantity, item_kind = 'paid_seat'))                          as paid_seats,
        toUInt64(sumIf(quantity, item_kind = 'free_seat' and is_unlimited = 0))     as free_seats,
        toUInt64(sum(toUInt64(quantity)))                                           as raw_quantity
    from {{ ref('subscription_item_classified') }}
    group by source_id, subscription_id
)

select
    t.source_id                                                    as source_id,
    t.subscription_id                                              as subscription_id,
    t.paid_seats                                                   as paid_seats,
    t.free_seats                                                   as free_seats,
    t.raw_quantity                                                 as raw_quantity,
    coalesce(u.unlimited_lines, toUInt64(0))                       as unlimited_lines,
    coalesce(u.unlimited_categories, emptyArrayString())           as unlimited_categories,
    coalesce(m.metered_items, toUInt64(0))                         as metered_items,
    coalesce(p.paid_by_category, CAST((emptyArrayString(), emptyArrayUInt64()) AS Map(String, UInt64))) as paid_by_category,
    coalesce(f.free_by_category, CAST((emptyArrayString(), emptyArrayUInt64()) AS Map(String, UInt64))) as free_by_category
from totals t
left join paid_maps p
    on t.source_id = p.source_id and t.subscription_id = p.subscription_id
left join free_maps f
    on t.source_id = f.source_id and t.subscription_id = f.subscription_id
left join unlimited_cats u
    on t.source_id = u.source_id and t.subscription_id = u.subscription_id
left join metered_counts m
    on t.source_id = m.source_id and t.subscription_id = m.subscription_id

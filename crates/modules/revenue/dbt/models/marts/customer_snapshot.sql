with customers as (
    select * from {{ ref('stg_stripe__customers') }}
),

sub_mrr as (
    select * from {{ ref('subscription_mrr') }}
),

customer_agg as (
    select
        source_id,
        customer_id,
        any(currency) as currency,
        sum(mrr) as current_mrr,
        sum(arr) as current_arr,
        -- total_quantity now = sum of paid_seats (post Phase B semantic shift);
        -- raw_total_quantity preserves the naive SUM for segments that use it.
        toUInt64(sum(toUInt64(paid_seats))) as total_quantity,
        toUInt64(sum(raw_quantity)) as raw_total_quantity,
        toUInt64(sum(toUInt64(free_seats))) as total_free_seats,
        toUInt64(sum(toUInt64(unlimited_lines))) as total_unlimited_lines,
        toUInt64(sum(toUInt64(metered_items))) as total_metered_items,
        min(subscription_created_at) as first_subscription_at,
        max(current_period_end) as current_period_end,
        count() as active_subscription_count
    from sub_mrr
    group by source_id, customer_id
)

select
    c.source_id,
    c.customer_id,
    c.email,
    c.customer_name,
    c.created_ts as customer_created_at,
    if(a.active_subscription_count > 0, 'active', 'churned') as status,
    coalesce(a.current_mrr, 0) as current_mrr,
    coalesce(a.current_arr, 0) as current_arr,
    toUInt32(coalesce(a.total_quantity, toUInt64(0))) as total_quantity,
    coalesce(a.raw_total_quantity, toUInt64(0)) as raw_total_quantity,
    coalesce(a.total_free_seats, toUInt64(0)) as total_free_seats,
    coalesce(a.total_unlimited_lines, toUInt64(0)) as total_unlimited_lines,
    coalesce(a.total_metered_items, toUInt64(0)) as total_metered_items,
    coalesce(a.currency, '{{ var("default_currency") }}') as currency,
    a.first_subscription_at,
    a.current_period_end as last_period_end,
    coalesce(a.active_subscription_count, 0) as active_subscription_count
from customers c
left join customer_agg a
    on c.source_id = a.source_id and c.customer_id = a.customer_id

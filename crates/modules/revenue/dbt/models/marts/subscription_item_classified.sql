-- One row per subscription item, enriched with derived classification flags.
-- Single source of truth for what each item is (paid seat, free seat, metered,
-- one-off, etc.). Drives subscription_seat_summary and, transitively,
-- subscription_mrr and customer_snapshot.

{{ config(
    materialized='table',
    order_by='(source_id, subscription_id, item_id)'
) }}

with active_sub_ids as (
    select source_id, subscription_id
    from {{ ref('stg_stripe__subscriptions') }}
    where status in ('active', 'trialing', 'past_due')
)

select
    ai.source_id                                    as source_id,
    ai.item_id                                      as item_id,
    ai.subscription_id                              as subscription_id,
    ai.price_id                                     as price_id,
    pr.product_id                                   as product_id,
    ai.quantity                                     as quantity,
    pr.unit_amount                                  as unit_amount,
    pr.currency                                     as currency,
    pr.recurring_interval                           as recurring_interval,
    pr.usage_type                                   as usage_type,
    pr.billing_scheme                               as billing_scheme,
    pr.price_type                                   as price_type,
    pd.product_name                                 as product_name,
    -- Per-tenant seat-category metadata key (defaults to 'product_name').
    -- Override applied last via price_overrides_dict.override_category.
    coalesce(
        nullIf(
            dictGetOrDefault(
                'revenue_dict.price_overrides_dict',
                'override_category',
                (ai.source_id, ai.price_id),
                ''
            ),
            ''
        ),
        nullIf(
            pr.price_metadata[
                dictGetOrDefault(
                    'revenue_dict.seat_settings_dict',
                    'seat_metadata_key',
                    tuple(ai.source_id),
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
                    tuple(ai.source_id),
                    'product_name'
                )
            ],
            ''
        ),
        nullIf(pd.product_name, ''),
        'unclassified'
    )                                               as seat_category,
    -- override_kind from price_overrides_dict takes precedence; '' = no override
    coalesce(
        nullIf(
            dictGetOrDefault(
                'revenue_dict.price_overrides_dict',
                'override_kind',
                (ai.source_id, ai.price_id),
                ''
            ),
            ''
        ),
        multiIf(
            pr.usage_type = '' and pr.billing_scheme = '' and pr.unit_amount = 0, 'other',
            pr.usage_type = 'metered', 'metered',
            pr.price_type = 'one_time', 'other',
            pr.usage_type = 'licensed' and pr.billing_scheme = 'tiered', 'paid_seat',
            pr.usage_type = 'licensed' and pr.unit_amount > 0, 'paid_seat',
            pr.usage_type = 'licensed' and pr.unit_amount = 0, 'free_seat',
            'other'
        )
    )                                               as item_kind,
    -- override_unlimited: -1 = no override, 0 = false, 1 = true
    toUInt8(
        multiIf(
            dictGetOrDefault(
                'revenue_dict.price_overrides_dict',
                'override_unlimited',
                (ai.source_id, ai.price_id),
                toInt8(-1)
            ) = 1,
            1,
            dictGetOrDefault(
                'revenue_dict.price_overrides_dict',
                'override_unlimited',
                (ai.source_id, ai.price_id),
                toInt8(-1)
            ) = 0,
            0,
            (multiIf(
                pr.usage_type = 'licensed' and pr.unit_amount = 0 and pr.billing_scheme = 'per_unit', 1,
                pr.usage_type = 'licensed' and pr.unit_amount = 0 and pr.billing_scheme = '', 1,
                0
            ) = 1)
            and ai.quantity >= dictGetOrDefault(
                'revenue_dict.seat_settings_dict',
                'unlimited_free_threshold',
                tuple(ai.source_id),
                toUInt64({{ var('unlimited_free_threshold') }})
            ),
            1,
            0
        )
    )                                               as is_unlimited
from {{ ref('stg_stripe__subscription_items') }} ai
inner join active_sub_ids a
    on ai.source_id = a.source_id
   and ai.subscription_id = a.subscription_id
left join {{ ref('stg_stripe__prices') }} pr
    on ai.source_id = pr.source_id
   and ai.price_id = pr.price_id
left join {{ ref('stg_stripe__products') }} pd
    on pr.source_id = pd.source_id
   and pr.product_id = pd.product_id

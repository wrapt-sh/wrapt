{{
    config(
        order_by='(source_id, customer_id, event_ts)'
    )
}}

-- ClickHouse 24.10 uses lagInFrame() not LAG().
-- lagInFrame returns the type default ('' for String, 0 for Int) on the first row,
-- so we use row_number() > 1 to skip the first-in-partition row.
-- All CTEs must be at top level (ClickHouse does not support WITH inside a UNION ALL branch).
-- event_ts must be non-nullable for the MergeTree ORDER BY; nullable dates are coalesced to epoch.

WITH

-- B. Status changes: raw webhook rows with window lag
sub_versions AS (
    SELECT
        source_id,
        id,
        customer_id,
        status,
        _fetched_at,
        row_number() OVER (PARTITION BY source_id, id ORDER BY _fetched_at)       AS rn,
        lagInFrame(status) OVER (PARTITION BY source_id, id ORDER BY _fetched_at) AS prev_status
    FROM {{ stripe_source('stripe_subscriptions') }}
),

status_changes AS (
    SELECT *
    FROM sub_versions
    WHERE rn > 1               -- skip the first row (no previous state)
      AND status != prev_status -- skip duplicate inserts / no-op webhooks
),

-- C. Quantity changes: raw webhook rows with window lag
item_versions AS (
    SELECT
        source_id,
        id,
        subscription_id,
        price_id,
        quantity,
        _fetched_at,
        row_number() OVER (PARTITION BY source_id, id ORDER BY _fetched_at)          AS rn,
        lagInFrame(quantity) OVER (PARTITION BY source_id, id ORDER BY _fetched_at)  AS prev_quantity
    FROM {{ stripe_source('stripe_subscription_items') }}
),

qty_changes AS (
    SELECT
        iv.source_id        AS source_id,
        iv.id               AS id,
        iv.subscription_id  AS subscription_id,
        iv.quantity         AS quantity,
        iv.prev_quantity    AS prev_quantity,
        iv._fetched_at     AS _fetched_at,
        s.customer_id       AS customer_id,
        -- Is the price a "free seat" (licensed + unit_amount=0)? Promoted/demoted
        -- semantics only apply to these — paid seat changes always render as
        -- normal seats_added / seats_removed regardless of crossing the threshold.
        toUInt8(coalesce(p.usage_type, '') = 'licensed' AND coalesce(p.unit_amount, 0) = 0) AS is_free_seat
    FROM item_versions iv
    INNER JOIN {{ ref('stg_stripe__subscriptions') }} s
        ON iv.source_id = s.source_id AND iv.subscription_id = s.subscription_id
    LEFT JOIN {{ ref('stg_stripe__prices') }} p
        ON iv.source_id = p.source_id AND iv.price_id = p.price_id
    WHERE iv.rn > 1 AND iv.quantity != iv.prev_quantity
),

-- E. MRR movement: consecutive RECURRING invoice normalized-MRR changes per subscription.
-- Billing cycle derived from the subscription (authoritative), amount via invoice_monthly_mrr macro.
invoice_seq AS (
    SELECT
        i.source_id                                 AS source_id,
        i.customer_id                               AS customer_id,
        i.subscription_id                           AS subscription_id,
        i.currency                                  AS currency,
        coalesce(i.paid_at, i.created_ts)           AS event_ts,
        {{ invoice_monthly_mrr('i', 's') }}         AS monthly_mrr,
        row_number() OVER (
            PARTITION BY i.source_id, i.subscription_id
            ORDER BY coalesce(i.paid_at, i.created_ts)
        )                                           AS rn,
        lagInFrame({{ invoice_monthly_mrr('i', 's') }}) OVER (
            PARTITION BY i.source_id, i.subscription_id
            ORDER BY coalesce(i.paid_at, i.created_ts)
        )                                           AS prev_monthly_mrr
    FROM {{ ref('stg_stripe__invoices') }} i
    INNER JOIN {{ ref('stg_stripe__subscriptions') }} s
        ON i.source_id = s.source_id AND i.subscription_id = s.subscription_id
    LEFT JOIN {{ ref('stg_stripe__invoice_plan_rates') }} il_rates
        ON i.source_id = il_rates.source_id AND i.invoice_id = il_rates.invoice_id
    WHERE i.status = 'paid'
      AND i.subscription_id != ''
      AND i.billing_reason IN ('subscription_cycle', 'subscription_create')
      AND s.current_period_end > s.current_period_start
),

mrr_changes AS (
    SELECT *
    FROM invoice_seq
    WHERE rn > 1 AND monthly_mrr != prev_monthly_mrr
)

-- A1. Subscription created
SELECT
    source_id,
    created_ts                          AS event_ts,
    customer_id,
    subscription_id,
    'subscription_created'              AS event_type,
    toInt64(0)                          AS amount,
    ''                                  AS currency,
    toInt32(0)                          AS quantity_change,
    'New subscription'                  AS description
FROM {{ ref('stg_stripe__subscriptions') }}

UNION ALL

-- A2. Subscription canceled (canceled_at is Nullable — coalesce to epoch as sentinel)
SELECT
    source_id,
    coalesce(canceled_at, toDateTime(0)) AS event_ts,
    customer_id,
    subscription_id,
    'subscription_canceled'             AS event_type,
    toInt64(0)                          AS amount,
    ''                                  AS currency,
    toInt32(0)                          AS quantity_change,
    'Subscription canceled'             AS description
FROM {{ ref('stg_stripe__subscriptions') }}
WHERE status = 'canceled' AND canceled_at IS NOT NULL

UNION ALL

-- B. Status changes from webhook diffs
SELECT
    source_id,
    _fetched_at                        AS event_ts,
    customer_id,
    id                                  AS subscription_id,
    CASE
        WHEN status = 'canceled'                             THEN 'subscription_canceled'
        WHEN status = 'active' AND prev_status = 'trialing' THEN 'trial_converted'
        WHEN status = 'active' AND prev_status = 'past_due' THEN 'payment_recovered'
        WHEN status = 'past_due'                            THEN 'payment_overdue'
        WHEN status = 'paused'                              THEN 'subscription_paused'
        WHEN prev_status = 'paused' AND status = 'active'  THEN 'subscription_resumed'
        ELSE 'status_changed'
    END                                 AS event_type,
    toInt64(0)                          AS amount,
    ''                                  AS currency,
    toInt32(0)                          AS quantity_change,
    concat('Status: ', prev_status, ' → ', status) AS description
FROM status_changes

UNION ALL

-- C. Quantity/seat changes from subscription_items webhook diffs.
-- For free_seat items crossing the unlimited threshold, emit
-- seats_promoted_to_unlimited / seats_demoted_from_unlimited (with
-- quantity_change=0) instead of a +999_994 nonsense delta.
SELECT
    qc.source_id                        AS source_id,
    qc._fetched_at                     AS event_ts,
    qc.customer_id                      AS customer_id,
    qc.subscription_id                  AS subscription_id,
    multiIf(
        qc.is_free_seat = 1
            AND qc.prev_quantity < {{ var('unlimited_free_threshold') }}
            AND qc.quantity      >= {{ var('unlimited_free_threshold') }},
            'seats_promoted_to_unlimited',
        qc.is_free_seat = 1
            AND qc.prev_quantity >= {{ var('unlimited_free_threshold') }}
            AND qc.quantity      < {{ var('unlimited_free_threshold') }},
            'seats_demoted_from_unlimited',
        qc.quantity > qc.prev_quantity, 'seats_added',
        'seats_removed'
    )                                   AS event_type,
    toInt64(0)                          AS amount,
    ''                                  AS currency,
    multiIf(
        qc.is_free_seat = 1
            AND ((qc.prev_quantity < {{ var('unlimited_free_threshold') }}
                  AND qc.quantity      >= {{ var('unlimited_free_threshold') }})
                 OR (qc.prev_quantity >= {{ var('unlimited_free_threshold') }}
                     AND qc.quantity      < {{ var('unlimited_free_threshold') }})),
            toInt32(0),
        toInt32(qc.quantity - qc.prev_quantity)
    )                                   AS quantity_change,
    multiIf(
        qc.is_free_seat = 1
            AND qc.prev_quantity < {{ var('unlimited_free_threshold') }}
            AND qc.quantity      >= {{ var('unlimited_free_threshold') }},
            concat('Promoted to unlimited (was ', toString(qc.prev_quantity), ')'),
        qc.is_free_seat = 1
            AND qc.prev_quantity >= {{ var('unlimited_free_threshold') }}
            AND qc.quantity      < {{ var('unlimited_free_threshold') }},
            concat('Demoted from unlimited (now ', toString(qc.quantity), ')'),
        concat('Seats: ', toString(qc.prev_quantity), ' → ', toString(qc.quantity))
    )                                   AS description
FROM qty_changes qc

UNION ALL

-- D1. Recurring invoice paid (subscription_cycle or subscription_create)
SELECT
    source_id,
    coalesce(paid_at, created_ts)       AS event_ts,
    customer_id,
    subscription_id,
    'invoice_paid'                      AS event_type,
    toInt64(amount_paid)                AS amount,
    currency,
    toInt32(0)                          AS quantity_change,
    concat('Payment: $', toString(round(amount_paid / 100, 2)), ' ', upper(currency)) AS description
FROM {{ ref('stg_stripe__invoices') }}
WHERE status = 'paid'
  AND billing_reason IN ('subscription_cycle', 'subscription_create')

UNION ALL

-- D2. Proration invoice (mid-cycle upgrade or downgrade)
SELECT
    source_id,
    coalesce(paid_at, created_ts)       AS event_ts,
    customer_id,
    subscription_id,
    if(total >= 0, 'subscription_upgraded', 'subscription_downgraded') AS event_type,
    toInt64(total)                      AS amount,
    currency,
    toInt32(0)                          AS quantity_change,
    concat(
        'Prorated ', if(total >= 0, 'upgrade', 'downgrade'),
        ': $', toString(round(total / 100, 2)), ' ', upper(currency)
    )                                   AS description
FROM {{ ref('stg_stripe__invoices') }}
WHERE status = 'paid'
  AND billing_reason = 'subscription_update'

UNION ALL

-- D2. Invoice payment failed
SELECT
    source_id,
    created_ts                          AS event_ts,
    customer_id,
    subscription_id,
    'invoice_payment_failed'            AS event_type,
    toInt64(amount_due)                 AS amount,
    currency,
    toInt32(0)                          AS quantity_change,
    concat('Payment failed: $', toString(round(amount_due / 100, 2)), ' ', upper(currency)) AS description
FROM {{ ref('stg_stripe__invoices') }}
WHERE status IN ('uncollectible', 'void') AND amount_due > 0

UNION ALL

-- E. MRR movements from normalized monthly MRR changes (recurring invoices only)
SELECT
    source_id,
    event_ts,
    customer_id,
    subscription_id,
    if(monthly_mrr > prev_monthly_mrr, 'mrr_expansion', 'mrr_contraction') AS event_type,
    toInt64(monthly_mrr - prev_monthly_mrr) AS amount,
    currency,
    toInt32(0)                          AS quantity_change,
    concat(
        if(monthly_mrr > prev_monthly_mrr, 'Expansion', 'Contraction'),
        ': $', toString(round(prev_monthly_mrr / 100, 2)),
        ' → $', toString(round(monthly_mrr / 100, 2)), ' ', upper(currency)
    )                                   AS description
FROM mrr_changes

UNION ALL

-- F. Refund events
SELECT
    source_id,
    created_ts                          AS event_ts,
    customer_id,
    ''                                  AS subscription_id,
    'refund'                            AS event_type,
    toInt64(amount_refunded)            AS amount,
    currency,
    toInt32(0)                          AS quantity_change,
    concat('Refund: $', toString(round(amount_refunded / 100, 2)), ' ', upper(currency)) AS description
FROM {{ ref('stg_stripe__charges') }}
WHERE amount_refunded > 0 AND status = 'succeeded'

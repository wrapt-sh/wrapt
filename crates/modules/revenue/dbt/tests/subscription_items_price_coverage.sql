-- Fail if any subscription_item.price_id is missing from stg_stripe__prices.
--
-- Catches the class of bug where a `price.created` webhook was missed (or a
-- backfill race skipped a price), leaving subscriptions pointing at a price
-- our marts can't resolve. Phase 1c adds self-healing auto-fetch to prevent
-- recurrence; this test is the guardrail that makes any regression visible.
with known_prices as (
    select source_id, price_id
    from {{ ref('stg_stripe__prices') }}
)

select
    si.source_id,
    si.subscription_id,
    si.item_id,
    si.price_id
from {{ ref('stg_stripe__subscription_items') }} si
left join known_prices p
    on si.source_id = p.source_id and si.price_id = p.price_id
where si.price_id != ''
  and p.price_id is null

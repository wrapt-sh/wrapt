-- Detect webhook-corruption of stripe_prices: the typed `unit_amount`
-- column is 0, but the raw payload says otherwise. A mismatch means the
-- webhook handler inserted a row without extracting the typed column —
-- the class of bug the 2026-04-19-webhook-ingestion-fix plan fixes.
--
-- Compares against the payload rather than using a naive `unit_amount = 0`
-- filter, so that legitimate $0 plans (tiered pricing, free tiers, custom
-- per-request pricing) don't false-positive.
with latest_raw as (
    select
        source_id,
        id as price_id,
        argMax(JSONExtractUInt(payload, 'unit_amount'), _fetched_at) as payload_unit_amount
    from {{ stripe_source('stripe_prices') }}
    group by source_id, id
)
select
    p.source_id,
    p.price_id,
    p.unit_amount as staged_unit_amount,
    r.payload_unit_amount
from {{ ref('stg_stripe__prices') }} p
inner join latest_raw r
    on p.source_id = r.source_id and p.price_id = r.price_id
where p.unit_amount = 0
  and r.payload_unit_amount > 0

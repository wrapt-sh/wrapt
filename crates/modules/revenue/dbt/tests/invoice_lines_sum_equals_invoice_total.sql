-- For every paid invoice whose embedded line page is complete, the sum of
-- `amount` across stg_stripe__invoice_lines should match the sum of amounts
-- present in raw payload.lines.data[].
--
-- We compare against the raw payload (not against invoice.subtotal) so this
-- check is insensitive to discount/tax accounting that varies by invoice.
-- Invoices with payload.lines.has_more=true are checked separately: after the
-- normalized invoice-line repair, staged sums are expected to be larger than
-- the embedded first-page sum because we now include the full Stripe line list.
with extracted as (
    select
        source_id,
        invoice_id,
        sum(amount) as extracted_sum
    from {{ ref('stg_stripe__invoice_lines') }}
    where invoice_status = 'paid'
    group by source_id, invoice_id
),

raw_payload as (
    select
        source_id,
        id as invoice_id,
        arraySum(
            arrayMap(
                x -> JSONExtractInt(x, 'amount'),
                JSONExtractArrayRaw(payload, 'lines', 'data')
            )
        ) as raw_sum,
        length(JSONExtractArrayRaw(payload, 'lines', 'data')) as raw_line_count
    from {{ stripe_source('stripe_invoices') }}
    where JSONExtractString(payload, 'status') = 'paid'
      and not JSONExtractBool(payload, 'lines', 'has_more')
      and length(JSONExtractArrayRaw(payload, 'lines', 'data')) > 0
    order by _fetched_at desc
    limit 1 by source_id, id
)

select
    r.source_id,
    r.invoice_id,
    r.raw_sum,
    coalesce(e.extracted_sum, 0) as extracted_sum,
    r.raw_line_count
from raw_payload r
left join extracted e
    on r.source_id = e.source_id
   and r.invoice_id = e.invoice_id
where r.raw_sum != coalesce(e.extracted_sum, 0)

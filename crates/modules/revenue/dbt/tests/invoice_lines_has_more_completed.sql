-- Invoices whose embedded Stripe invoice payload has lines.has_more=true must
-- have more staged invoice lines than the embedded first page. Otherwise the
-- invoice-lines endpoint repair has not completed and historical movement
-- replay can miss proration rows.

with raw_has_more as (
    select
        source_id,
        id as invoice_id,
        length(JSONExtractArrayRaw(payload, 'lines', 'data')) as embedded_line_count
    from {{ stripe_source('stripe_invoices') }}
    where JSONExtractString(payload, 'status') = 'paid'
      and JSONExtractBool(payload, 'lines', 'has_more')
    order by _fetched_at desc
    limit 1 by source_id, id
),

staged as (
    select
        source_id,
        invoice_id,
        count() as staged_line_count
    from {{ ref('stg_stripe__invoice_lines') }}
    group by source_id, invoice_id
)

select
    r.source_id,
    r.invoice_id,
    r.embedded_line_count,
    coalesce(s.staged_line_count, 0) as staged_line_count
from raw_has_more r
left join staged s
    on r.source_id = s.source_id
   and r.invoice_id = s.invoice_id
where coalesce(s.staged_line_count, 0) <= r.embedded_line_count

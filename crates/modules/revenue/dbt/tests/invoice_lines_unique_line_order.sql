-- The replay stream needs one source order position per invoice line.

select
    source_id,
    invoice_id,
    line_order,
    count() as rows_at_order
from {{ ref('stg_stripe__invoice_lines') }}
group by source_id, invoice_id, line_order
having count() > 1

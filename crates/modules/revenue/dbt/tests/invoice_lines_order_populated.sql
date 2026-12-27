-- Every staged invoice line must carry a deterministic 1-based order so
-- invoice-line replay can preserve same-timestamp proration chains.

select
    source_id,
    invoice_id,
    line_id,
    line_order
from {{ ref('stg_stripe__invoice_lines') }}
where line_order <= 0

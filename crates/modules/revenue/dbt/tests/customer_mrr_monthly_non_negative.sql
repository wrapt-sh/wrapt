-- Month-end customer MRR and active item balances must not be negative.
select source_id, customer_id, snapshot_month, mrr, active_items
from {{ ref('customer_mrr_monthly') }}
where mrr < 0
   or active_items < 0

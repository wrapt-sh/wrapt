-- Every active/trialing sub with positive MRR must have a non-empty currency.
select
    source_id,
    subscription_id,
    status,
    mrr,
    currency
from {{ ref('subscription_mrr') }}
where mrr > 0
  and (currency = '' or currency is null)

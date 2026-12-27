-- Fail if arr diverges from mrr * 12 by more than 12¢ rounding.
select
    source_id,
    subscription_id,
    mrr,
    arr,
    arr - mrr * 12 as diff
from {{ ref('subscription_mrr') }}
where abs(arr - mrr * 12) > 12

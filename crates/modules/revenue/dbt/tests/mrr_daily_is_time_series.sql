-- mrr_daily must have more than one distinct date per tenant. If it ever
-- collapses to a single date, the time-series reconstruction is broken —
-- the exact regression we fixed.
select source_id, count(distinct date) as n_dates
from {{ ref('mrr_daily') }}
group by source_id
having n_dates < 2

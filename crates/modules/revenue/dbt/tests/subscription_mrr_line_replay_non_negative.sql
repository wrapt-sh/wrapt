-- Item replay should never declare a negative current MRR state.

select
    source_id,
    subscription_id,
    subscription_item_id,
    event_ts,
    line_id,
    current_item_mrr_cents
from {{ ref('subscription_mrr_line_replay_events') }}
where current_item_mrr_cents < 0

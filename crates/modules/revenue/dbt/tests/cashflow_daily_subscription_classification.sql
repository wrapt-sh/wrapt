-- Assert that any tenant with paid subscription invoices has non-zero
-- gross_subscription_cash. If this returns rows, something in the
-- charge → invoice → subscription_id join has broken and all subscription
-- revenue is being misclassified as non-recurring.
--
-- This catches the regression class where the LEFT JOIN to stg_stripe__invoices
-- silently returns empty subscription_id for all rows (e.g. because of a
-- source_id mismatch or changed column name).
with tenant_has_sub_invoices as (
    select distinct source_id
    from {{ ref('stg_stripe__invoices') }}
    where subscription_id != '' and status = 'paid'
),

tenant_cashflow as (
    select source_id, sum(gross_subscription_cash) as total_sub_cash
    from {{ ref('cashflow_daily') }}
    group by source_id
)

select t.source_id, coalesce(c.total_sub_cash, 0) as total_sub_cash
from tenant_has_sub_invoices t
left join tenant_cashflow c using (source_id)
where coalesce(c.total_sub_cash, 0) = 0

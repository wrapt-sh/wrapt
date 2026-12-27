{#
  Customers left out of the MRR marts (plan DT7c D12, source-aware exclusions). A customer is
  excluded when its e-mail matches
    - a repository default pattern (var `excluded_email_patterns`, applied to every source), or
    - a pattern of a live row of revenue_dict.exclusions with the SAME source_id.
  Patterns use ClickHouse LIKE syntax. Returns `select source_id, customer_id`.
#}
{% macro excluded_customers() -%}
select distinct c.source_id as source_id, c.customer_id as customer_id
from {{ ref('stg_stripe__customers') }} c
left join (
    select source_id, groupArray(pattern) as patterns
    from revenue_dict.exclusions final
    where is_deleted = 0
    group by source_id
) x on c.source_id = x.source_id
where 0
  {%- for pattern in var('excluded_email_patterns', []) %}
  or c.email like '{{ pattern }}'
  {%- endfor %}
  or arrayExists(p -> c.email like p, x.patterns)
{%- endmacro %}

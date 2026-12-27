{#
  Every raw Stripe read of the project goes through this macro instead of `source()` (plan DT7c D11,
  frozen inputs). Rows fetched after `raw_cutoff` are invisible, so every model of one build sees
  the same raw set while the ingestion keeps writing. `raw_cutoff` defaults to a date far in the
  future (dbt_project.yml); the build job passes `data_through` of the build.
  The cutoff is compared as an instant: the literal is a DateTime64(3) in UTC.
#}
{% macro stripe_source(table) -%}
(select * from {{ source('stripe_raw', table) }} where _fetched_at <= toDateTime64('{{ var("raw_cutoff") }}', 3, 'UTC'))
{%- endmacro %}

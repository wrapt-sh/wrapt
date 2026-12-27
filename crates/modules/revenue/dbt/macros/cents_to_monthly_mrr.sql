{% macro cents_to_monthly_mrr(unit_amount, interval, interval_count) %}
    case
        when {{ interval }} = 'month' then ({{ unit_amount }} / {{ interval_count }})
        when {{ interval }} = 'year'  then ({{ unit_amount }} / ({{ interval_count }} * 12))
        when {{ interval }} = 'week'  then ({{ unit_amount }} * (52.0 / 12.0) / {{ interval_count }})
        when {{ interval }} = 'day'   then ({{ unit_amount }} * (365.0 / 12.0) / {{ interval_count }})
        else 0
    end
{% endmacro %}

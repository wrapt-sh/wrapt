{#
    Extract the domain portion of an email address (lowercased).
    Returns empty string for malformed inputs so downstream marts can filter
    with `where email_domain != ''` without losing type safety.
#}
{% macro email_domain(email_col) %}
    if(
        position({{ email_col }}, '@') > 0,
        lower(splitByChar('@', {{ email_col }})[2]),
        ''
    )
{% endmacro %}

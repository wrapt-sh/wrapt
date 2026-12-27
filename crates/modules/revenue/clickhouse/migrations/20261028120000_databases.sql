-- The two ClickHouse databases of the revenue module (ADR-0073, ADR-0074): `revenue_raw` for the
-- raw Stripe tables and the migration ledger, `revenue_dict` for the settings tables and
-- dictionaries the dbt models read (ADR-0075).
CREATE DATABASE IF NOT EXISTS ${revenue_raw};
CREATE DATABASE IF NOT EXISTS ${revenue_dict};

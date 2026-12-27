-- The two ClickHouse databases of the analytics module (ADR-0061): `analytics` for events and
-- derived tables, `dim` for the cross-module mappings pushed from CRM (ADR-0082).
CREATE DATABASE IF NOT EXISTS ${analytics};
CREATE DATABASE IF NOT EXISTS ${dim};

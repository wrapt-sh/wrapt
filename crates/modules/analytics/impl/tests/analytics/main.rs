//! wrapt-analytics integration tests: analytics. Each module is a former test binary.

#[allow(clippy::needless_pass_by_value, clippy::too_many_lines)]
#[path = "../golden/attribution.rs"]
mod attr;
#[allow(clippy::too_many_lines)]
#[path = "../golden/fixture.rs"]
mod fixture;
#[allow(clippy::too_many_lines)]
#[path = "../golden/reference.rs"]
mod reference;
#[allow(clippy::too_many_lines)]
#[path = "../golden/revenue_fixture.rs"]
mod revenue_fixture;

mod adhoc_funnel;
mod adhoc_retention;
mod adhoc_trend;
mod adhoc_validate;
mod adhoc_web;
mod attribution_annotations;
mod attribution_readouts;
mod attribution_sources;
mod audit_database_indexes;
mod catalog;
mod catalog_immutability;
mod catalog_schema;
mod channel_rules;
mod company_resolution;
mod compile_sql;
mod executor;
mod experiments;
mod exposure_context;
mod first_touch;
mod formula;
mod identity_statements;
mod ingest_rows;
mod matrix;
mod metric_series;
mod metric_shape;
mod project_schema;
mod purge_schema;
mod query_service;
mod registry;
mod retention_logs;
mod revenue;
mod subject_conversion;
mod usage_statements;

//! wrapt-app integration tests: modules. Each module is a former test binary.

#[allow(clippy::expect_used, clippy::unwrap_used)]
#[path = "../support/ai_fixture.rs"]
mod fixture;
#[allow(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    clippy::type_complexity
)]
#[path = "../support/mod.rs"]
mod support;

mod ab_metric_source;
mod actor;
mod ai;
mod ai_live;
mod ask;
mod audit;
mod identity_events;
mod multi_class;
mod projects;
mod projects_data;
mod projects_data_ab;
mod projects_data_dicts;
mod projects_data_product;
mod projects_data_revenue;
mod projects_default_on;
mod projects_readiness;
mod replay;
mod revenue;
mod revenue_chips;
mod tasks_github;
mod workflows;

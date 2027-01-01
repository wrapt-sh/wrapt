//! wrapt-app integration tests: modules. Each module is a former test binary.

// Without the plugins some helpers have no caller: their tests are not compiled.
#![cfg_attr(not(feature = "bundled-plugins"), allow(dead_code, unused_imports))]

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
#[cfg(feature = "bundled-plugins")]
#[path = "../support/tasks_form.rs"]
mod tasks_form;

#[cfg(feature = "bundled-plugins")]
mod ab_metric_source;
mod actor;
mod ai;
mod ai_live;
mod ask;
#[cfg(feature = "bundled-plugins")]
mod ask_tasks;
mod audit;
mod identity_events;
mod multi_class;
mod projects;
#[cfg(feature = "bundled-plugins")]
mod projects_data;
#[cfg(feature = "bundled-plugins")]
mod projects_data_ab;
#[cfg(feature = "bundled-plugins")]
mod projects_data_dicts;
#[cfg(feature = "bundled-plugins")]
mod projects_data_product;
#[cfg(feature = "bundled-plugins")]
mod projects_data_revenue;
mod projects_default_on;
mod projects_readiness;
#[cfg(feature = "bundled-plugins")]
mod replay;
#[cfg(feature = "bundled-plugins")]
mod revenue;
#[cfg(feature = "bundled-plugins")]
mod revenue_chips;
#[cfg(feature = "bundled-plugins")]
mod tasks_github;
mod workflows;

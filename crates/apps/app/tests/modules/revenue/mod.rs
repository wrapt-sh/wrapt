//! Revenue composed-app tests, linked as one binary (CI disk: each wrapt-app test target links the whole app).
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod api_revenue;
mod integrations_stripe;
mod mcp_revenue;
mod revenue_archive;
mod revenue_build_docker;
mod revenue_build_service;
mod revenue_crm;
mod revenue_inbox;
mod revenue_ingest;
mod revenue_metrics;
mod revenue_seed;

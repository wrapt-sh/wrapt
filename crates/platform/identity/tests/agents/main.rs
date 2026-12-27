//! wrapt-identity integration tests: agents. Each module is a former test binary.

#[path = "../support/mod.rs"]
mod support;

mod agent_alarm;
mod agent_amend;
mod agent_authn;
mod agent_jobs;
mod agent_tools;
mod agent_worker;
mod agents;
mod credentials_shape;
mod gate_issuance;
mod grants;
mod service_accounts;
mod token_prune;
mod tokens;

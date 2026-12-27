//! wrapt-integrations integration tests: integrations. Each module is a former test binary.

#[allow(clippy::too_many_lines)]
#[path = "../support/mod.rs"]
mod support;

mod action_receipt;
mod ad_connectors;
mod config;
mod connections;
mod credentials;
mod crypto;
mod ensure;
mod events;
mod gate;
mod http;
mod ingress;
mod issued_tokens;
mod lifecycle_sync;
mod lock_order;
mod mail_secrets;
mod move_probe;
mod oauth;
mod oauth_features;
mod oauth_http;
mod origin_bindings;
mod poll;
mod privacy;
mod processing;
mod project_routing;
mod provider_gate;
mod refresh;
mod runner_secrets;
mod stream_owners;
mod sync;
mod sync_resting;
mod token_shaped_api_key;

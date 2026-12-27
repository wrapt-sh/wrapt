//! wrapt-ai integration tests: ai. Each module is a former test binary.

#[path = "../g3_support/mod.rs"]
mod g3_support;
#[path = "../pipeline_support/mod.rs"]
mod pipeline_support;
#[path = "../support/mod.rs"]
mod support;

mod agent_loop;
mod batch_collection;
mod overrides_routes;
mod pipeline_gate;
mod pipeline_http;
mod pipeline_lane;
mod pipeline_logic;
mod pipeline_stream;
mod privacy;
mod prompts_render;
mod provider_batches;
mod provider_config;
mod provider_errors;
mod provider_fake;
mod provider_messages;
mod provider_stream;
mod record_schema;
mod registry_routes;
mod request_build;
mod schema_transform;
mod snooze_workflow;
mod web_search_backend;

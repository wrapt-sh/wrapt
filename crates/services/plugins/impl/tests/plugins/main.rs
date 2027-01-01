//! wrapt-plugins integration tests: plugins. Each module is a former test binary.

#[path = "../support/mod.rs"]
mod support;

mod catalog;
mod daily_check;
mod foundation;
mod http;
mod http_marketplace;
mod http_service;
mod index_number;
mod install;
mod install_content;
mod marketplace;
mod matrix;
mod migration;
mod move_probe;
mod newer_index;
mod official;
mod service;
mod service_client;
mod service_data;
mod service_events;
mod service_install;
mod service_panels;
mod service_tools;
mod service_webhooks;

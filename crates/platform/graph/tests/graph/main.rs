//! wrapt-graph integration tests: graph. Each module is a former test binary.

#[path = "../support/mod.rs"]
mod support;

mod activity_shared;
mod activity_visible;
mod batch;
mod classes;
mod consistency;
mod delegated;
mod directory_group;
mod entity;
mod entity_acl;
mod filter_visible;
mod grants;
mod identity_fks;
mod keys;
mod linked_to;
mod links;
mod mentions;
mod merge;
mod openers;
mod outbox;
mod owner_group;
mod plugin_login;
mod plugin_reads;
mod predicate;
mod privacy;
mod project_events;
mod project_id;
mod project_visibility;
mod read;
mod readable_join;
mod registry;
mod resolve;
mod schema;
mod shared_projects;
mod source;
mod startup;
mod statement_capture;
mod unmerge;

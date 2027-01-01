//! Wrapt link graph (ADR-0008): human keys, the entity registry, links and mentions, called
//! inside a module's own transaction.
//!
//! * [`GraphRegistry`] and [`ModuleGraph`]: the prefixes, namespaces and link kinds each module
//!   registers in code.
//! * [`Graph`]: the handle modules clone at composition. [`Graph::sync_registry`] and
//!   [`Graph::check_database`] are the startup functions.
//! * [`grants::required_grants`]: the privileges a module role needs on the graph schema.
//! * [`events`]: the hook for the event outbox (KR5).

use std::sync::Arc;

use wrapt_db::Schema;
use wrapt_db::migrate::MigratorSpec;

mod acl;
mod apart;
mod classes;
mod consistency;
mod entity;
mod entity_acl;
mod error;
pub mod events;
pub mod grants;
mod keys;
mod lifecycle;
mod links;
mod lookup;
mod maintenance;
mod mentions;
mod merge;
mod model;
mod outbox;
pub mod privacy;
mod read;
mod records;
mod registry;
mod resolve;
mod source;
pub mod sql;
mod startup;
mod unmerge;
mod visible;

pub use acl::{Access, Acl};
pub use apart::{AskWrapt, Shown};
pub use consistency::{ConsistencyReport, Mismatch, MismatchField, ModuleConsistency};
pub use entity_acl::{EntityAcl, EntityName, openers_before_merge};
pub use error::{GraphError, RegistryError, StartupCheckError, StartupProblem};
pub use events::{GraphEvent, GraphEventSink, TracingSink};
pub use maintenance::{
    BACKFILL_BATCH, CONSISTENCY_KIND, MENTIONS_REDERIVE_KIND, QUEUE as MAINTENANCE_QUEUE,
    consistency_job, consistency_schedule, mentions_rederive_job,
};
pub use mentions::{MentionDiff, UserMentionDiff};
pub use merge::{AliasReason, MergeOutcome, MergeRecorded};
pub use model::{
    EntityKey, EntityMeta, EntityMetaPatch, EntityState, LinkKey, LinkSource, NewChild, NewEntity,
    NewExternal, NewLink,
};
pub use outbox::OutboxSink;
pub use read::{EntitySummary, LinkCursor, LinkDirection, LinkItem, LinksPage, LinksQuery};
pub use records::{
    HiddenModules, MOST_REFS, Records, RecordsError, RemoteRecords, records, serve_records,
};
pub use registry::{
    ChildSpec, GraphRegistry, LinkKindSpec, ModuleGraph, NamespaceSpec, PLATFORM_LINK_KINDS,
    PrefixSpec, RegistryBuilder, Subject,
};
pub use resolve::{Resolution, ResolveState};
pub use source::RegistrySource;
pub use unmerge::{MergeTrail, TrailLink, TrailMention, TrailRepointed, Unmerge, UnmergeOutcome};
pub use wrapt_authz::{Visibility, Visible};
pub use wrapt_core::principal::Principal;

/// The schema this crate owns.
pub const SCHEMA: Schema = Schema::new("graph");

/// The embedded migrations.
pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

/// The migrator as `wrapt-db` registers it.
#[must_use]
pub fn migrator_spec() -> MigratorSpec {
    MigratorSpec::new(SCHEMA, env!("CARGO_PKG_NAME"), &MIGRATOR)
}

/// The graph handle: the registry and the event sink. Cloning is cheap; each module gets a clone
/// at composition and passes its own transaction to every call.
#[derive(Clone)]
pub struct Graph {
    registry: Arc<GraphRegistry>,
    sink: Arc<dyn GraphEventSink>,
    /// Set in the program of a plugin, whose database login may not read the graph's tables.
    wrapt: Option<AskWrapt>,
    /// Where its lists of links ended early.
    places: Arc<apart::Places>,
}

impl std::fmt::Debug for Graph {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Graph")
            .field("registry", &self.registry)
            .finish_non_exhaustive()
    }
}

impl Graph {
    /// A graph whose events are only traced ([`TracingSink`]).
    #[must_use]
    pub fn new(registry: GraphRegistry) -> Graph {
        Self::with_sink(registry, Arc::new(TracingSink))
    }

    /// A graph that records events in `sink`.
    #[must_use]
    pub fn with_sink(registry: GraphRegistry, sink: Arc<dyn GraphEventSink>) -> Graph {
        Graph {
            registry: Arc::new(registry),
            sink,
            wrapt: None,
            places: Arc::default(),
        }
    }

    /// The graph of a plugin that is a program of its own: it reads through the interface for
    /// plugins, and gets the titles of other modules' records from Wrapt. `registry` has what the
    /// plugin itself registers. The functions of the interface write the events.
    #[must_use]
    pub fn of_plugin(registry: GraphRegistry, wrapt: AskWrapt) -> Graph {
        Graph {
            wrapt: Some(wrapt),
            ..Self::with_sink(registry, Arc::new(OutboxSink))
        }
    }

    /// The registry.
    #[must_use]
    pub fn registry(&self) -> &GraphRegistry {
        &self.registry
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_clone<T: Clone + Send + Sync>() {}

    #[test]
    fn graph_is_clone_send_and_sync() {
        assert_clone::<Graph>();
    }

    #[test]
    fn clones_share_the_registry() {
        let g = Graph::new(GraphRegistry::builder().build().unwrap());
        let h = g.clone();
        assert!(std::ptr::eq(g.registry(), h.registry()));
    }
}

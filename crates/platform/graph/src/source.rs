//! [`RegistrySource`]: how a module tells the platform what its own tables say about its
//! entities (plan D7). Only the trait lives here; the consistency job (KR6) and the registry
//! rebuild after an import are its consumers.

use futures_core::stream::BoxStream;
use wrapt_core::time::Timestamp;

use crate::{EntityMeta, GraphError};

/// A module's view of its own entities, in the registry's terms.
pub trait RegistrySource: Send + Sync {
    /// The module name, as registered in its [`ModuleGraph`](crate::ModuleGraph).
    fn module(&self) -> &str;

    /// Streams the module's entities, changed since `since` when given, with the title, chip
    /// state, ACL and state `graph.entity` should hold for each.
    fn registry_rows(
        &self,
        since: Option<Timestamp>,
    ) -> BoxStream<'_, Result<EntityMeta, GraphError>>;
}

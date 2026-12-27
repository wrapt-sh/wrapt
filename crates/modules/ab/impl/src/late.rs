//! A/B dependencies for registrations built before the composition root exists (consumers,
//! Inbox condition checks, MCP tools, proposal handlers).

use std::fmt;
use std::sync::{Arc, OnceLock};

use wrapt_shell_api::ProposalService;

use crate::AbDeps;

/// A cell the shell adapter fills once its services exist; reads before then fail closed.
pub struct Late<T: ?Sized>(Arc<OnceLock<Arc<T>>>);

impl<T: ?Sized> Late<T> {
    /// An unfilled cell.
    #[must_use]
    pub fn new() -> Self {
        Self(Arc::new(OnceLock::new()))
    }

    /// Installs the value once; the first value wins.
    pub fn set(&self, value: Arc<T>) -> bool {
        self.0.set(value).is_ok()
    }

    /// The value, once installed.
    #[must_use]
    pub fn get(&self) -> Option<&Arc<T>> {
        self.0.get()
    }
}

impl<T: ?Sized> Clone for Late<T> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<T: ?Sized> Default for Late<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: ?Sized> fmt::Debug for Late<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Late")
            .field("filled", &self.0.get().is_some())
            .finish()
    }
}

/// The module's dependencies, filled once by an app factory in every process role, and the
/// shell's proposal gate, bound by the shell adapter; reads before then fail closed.
#[derive(Debug, Clone, Default)]
pub struct LateAb {
    deps: Arc<OnceLock<AbDeps>>,
    gate: Late<dyn ProposalService>,
}

impl LateAb {
    /// An empty handle, safe to give to consumers and checks before the app exists.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Installs the dependencies once. Returns whether this value was installed.
    pub fn set(&self, deps: AbDeps) -> bool {
        self.deps.set(deps).is_ok()
    }

    /// The dependencies, once installed.
    #[must_use]
    pub fn deps(&self) -> Option<&AbDeps> {
        self.deps.get()
    }

    /// The shell's proposal service, bound by the shell adapter.
    #[must_use]
    pub fn gate(&self) -> Late<dyn ProposalService> {
        self.gate.clone()
    }
}

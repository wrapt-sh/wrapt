//! Handles for registrations made before the composition root exists: the shell's Inbox service
//! (bound by the shell adapter) and the module's own dependencies, which the task consumer and
//! the Inbox condition checks read once an app factory has filled them.

use std::fmt;
use std::sync::{Arc, OnceLock};

use wrapt_shell_api::{InboxService, ProposalService};

use crate::CampaignsDeps;

/// A cell filled once; reads before then fail closed.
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

/// The module's dependencies, the shell's Inbox service and proposal gate, filled by app factories that run in
/// every process role.
#[derive(Debug, Clone, Default)]
pub struct LateCampaigns {
    deps: Arc<OnceLock<CampaignsDeps>>,
    inbox: Late<dyn InboxService>,
    gate: Late<dyn ProposalService>,
}

impl LateCampaigns {
    /// An empty handle, safe to give to consumers and condition checks before the app exists.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Installs the dependencies once; true when this value was installed.
    pub fn set(&self, deps: CampaignsDeps) -> bool {
        self.deps.set(deps).is_ok()
    }

    /// The dependencies, once installed.
    #[must_use]
    pub fn deps(&self) -> Option<&CampaignsDeps> {
        self.deps.get()
    }

    /// The shell's Inbox service, bound by the shell adapter.
    #[must_use]
    pub fn inbox(&self) -> Late<dyn InboxService> {
        self.inbox.clone()
    }

    /// The shell's proposal service, bound by the shell adapter; agent commitments go through it.
    #[must_use]
    pub fn gate(&self) -> Late<dyn ProposalService> {
        self.gate.clone()
    }
}

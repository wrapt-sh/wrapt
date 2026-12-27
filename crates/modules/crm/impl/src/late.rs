//! Platform handles for registrations constructed before the composition root exists.

use std::fmt;
use std::sync::{Arc, OnceLock};

use wrapt_directory_api::DirectoryReads;
use wrapt_revenue_api::RevenueCatalog;
use wrapt_shell_api::{InboxService, ProposalService};

use crate::CrmDeps;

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

/// CRM dependencies, the proposal gate and the Inbox service, filled once by an app factory in
/// both server and worker roles.
#[derive(Debug, Clone, Default)]
pub struct LateCrm {
    deps: Arc<OnceLock<CrmDeps>>,
    gate: Late<dyn ProposalService>,
    inbox: Late<dyn InboxService>,
    revenue: Late<dyn RevenueCatalog>,
    directory_reads: Late<dyn DirectoryReads>,
}

impl LateCrm {
    /// An empty handle, safe to give to consumers, handlers and condition checks before the app exists.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
    /// Installs the dependencies once. Returns whether this value was installed.
    pub fn set(&self, deps: CrmDeps) -> bool {
        self.deps.set(deps).is_ok()
    }
    /// The dependencies, once installed.
    #[must_use]
    pub fn deps(&self) -> Option<&CrmDeps> {
        self.deps.get()
    }
    /// The shell's proposal service, bound by the shell adapter.
    #[must_use]
    pub fn gate(&self) -> Late<dyn ProposalService> {
        self.gate.clone()
    }
    /// The shell's Inbox service, bound by the shell adapter.
    #[must_use]
    pub fn inbox(&self) -> Late<dyn InboxService> {
        self.inbox.clone()
    }
    /// The Revenue price catalog, bound by the composition root.
    #[must_use]
    pub fn revenue(&self) -> Late<dyn RevenueCatalog> {
        self.revenue.clone()
    }
    /// The Directory's read handle, bound by the composition root: the merge consumer asks it
    /// whether a merge is already undone.
    #[must_use]
    pub fn directory_reads(&self) -> Late<dyn DirectoryReads> {
        self.directory_reads.clone()
    }
}

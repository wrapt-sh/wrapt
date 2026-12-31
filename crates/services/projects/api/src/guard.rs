//! The currency guard contract (ADR-0112 "Currency"). A module that stores amounts (Campaigns for
//! spend and budget rows, the CRM for priced deals) registers a guard; `:changeCurrency` refuses
//! while any guard blocks, unless the request acknowledges the relabel. Modules never read each
//! other's tables (ADR-0002), so the guard is the only way the registry learns about amounts.

use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// The name of the advisory lock that orders a project's currency change against the writers of
/// its amounts (PJ6 M6). A writer takes `pg_advisory_xact_lock_shared(hashtextextended(name, 0))`
/// at the start of its transaction, before it reads the project's currency or writes an amount;
/// the registry takes the exclusive lock of the same name while it runs the guards and commits.
/// A writer therefore either commits before the guards run (and is counted) or waits and then
/// sees the new currency. Advisory locks need no privilege on the registry's tables, which a
/// module's role does not have.
#[must_use]
pub fn currency_lock_name(project: Uuid) -> String {
    format!("projects.currency:{project}")
}

/// Why a guard blocks a currency change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuardReason {
    /// The module that holds the amounts.
    pub module: String,
    /// A short explanation without content, such as `12 priced deals`.
    pub detail: String,
}

/// A module's check that no amounts would be silently relabelled.
#[wrapt_core::contract]
#[async_trait]
pub trait CurrencyGuard: Send + Sync {
    /// The module id this guard speaks for.
    fn module(&self) -> &str;

    /// `Some(reason)` while the module holds amounts in `project` that a currency change would
    /// relabel; `None` when it holds none.
    ///
    /// # Errors
    /// A failure to count; the change is refused until the guard answers.
    async fn blocks_change(&self, project: Uuid) -> Result<Option<GuardReason>, String>;
}

/// The guards registered so far and the modules that must register one. Cheap to clone; every
/// clone shares the list.
#[derive(Clone, Default)]
pub struct CurrencyGuards {
    inner: Arc<RwLock<Vec<Arc<dyn CurrencyGuard>>>>,
    required: Arc<Vec<String>>,
}

impl std::fmt::Debug for CurrencyGuards {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CurrencyGuards")
            .field("registered", &self.registered())
            .field("required", &self.required)
            .finish()
    }
}

impl CurrencyGuards {
    /// A registry in which every module of `required` (the registered modules that store
    /// amounts) must have a guard before a currency can change.
    #[must_use]
    pub fn requiring(required: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self {
            inner: Arc::default(),
            required: Arc::new(required.into_iter().map(Into::into).collect()),
        }
    }

    /// Registers a guard; a second guard for the same module replaces the first.
    pub fn register(&self, guard: Arc<dyn CurrencyGuard>) {
        let mut list = self
            .inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        list.retain(|g| g.module() != guard.module());
        list.push(guard);
    }

    /// The modules that must register a guard and have not.
    #[must_use]
    pub fn missing(&self) -> Vec<String> {
        let have = self.registered();
        let mut out: Vec<String> = self
            .required
            .iter()
            .filter(|m| !have.contains(m))
            .cloned()
            .collect();
        out.sort();
        out
    }

    /// The module ids with a guard.
    #[must_use]
    pub fn registered(&self) -> Vec<String> {
        self.inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .map(|g| g.module().to_owned())
            .collect()
    }

    /// Every guard, in registration order.
    #[must_use]
    pub fn all(&self) -> Vec<Arc<dyn CurrencyGuard>> {
        self.inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

/// A module's check on a resource binding (ADR-0112 "Integrations per project", PJ7 decision 15):
/// Revenue refuses to unbind or rebind a `stripe_account` while a source exists on it, so the
/// binding, the source and the events stamped from deliveries never disagree.
#[wrapt_core::contract]
#[async_trait]
pub trait BindingGuard: Send + Sync {
    /// The resource kind this guard speaks for, such as `stripe_account`.
    fn kind(&self) -> &str;

    /// `Some(reason)` while `external_id` must not be bound to `project`: a source of the module
    /// lives on it in another project.
    ///
    /// # Errors
    /// A failure to check; the change is refused until the guard answers.
    async fn blocks_bind(&self, project: Uuid, external_id: &str)
    -> Result<Option<String>, String>;

    /// `Some(reason)` while the binding of `external_id` in `project` must stay: a source of the
    /// module lives on it in that project.
    ///
    /// # Errors
    /// A failure to check; the change is refused until the guard answers.
    async fn blocks_unbind(
        &self,
        project: Uuid,
        external_id: &str,
    ) -> Result<Option<String>, String>;
}

/// The binding guards registered so far. Cheap to clone; every clone shares the list.
#[derive(Clone, Default)]
pub struct BindingGuards {
    inner: Arc<RwLock<Vec<Arc<dyn BindingGuard>>>>,
}

impl std::fmt::Debug for BindingGuards {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BindingGuards").finish_non_exhaustive()
    }
}

impl BindingGuards {
    /// Registers a guard; a second guard for the same kind replaces the first.
    pub fn register(&self, guard: Arc<dyn BindingGuard>) {
        let mut list = self
            .inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        list.retain(|g| g.kind() != guard.kind());
        list.push(guard);
    }

    /// The guards of `kind`.
    #[must_use]
    pub fn of_kind(&self, kind: &str) -> Vec<Arc<dyn BindingGuard>> {
        self.inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .filter(|g| g.kind() == kind)
            .cloned()
            .collect()
    }
}

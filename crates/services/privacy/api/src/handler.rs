//! The C15 handler trait and what it receives (ADR-0019 §3).

use std::collections::BTreeSet;
use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use wrapt_core::{Ctx, time::Clock};

use crate::report::{Cutoffs, EraseMode, EraseReport, ExpireReport, ExportBundle, Finding};
use crate::subject::SubjectIdentifiers;

/// A privacy operation failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrivacyError {
    /// A store or dependency is unavailable; the job retries.
    #[error("privacy store unavailable: {0}")]
    Unavailable(String),
    /// The request cannot be served as given; a retry will not help.
    #[error("invalid privacy operation: {0}")]
    Invalid(String),
    /// The caller is not the system.
    #[error("forbidden")]
    Forbidden,
}

/// A snapshot of the entities under legal hold, taken at the start of a task or expire job
/// (ADR-0019 §2, plan D6). Entity-backed handlers skip held entities.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct LegalHolds(BTreeSet<Uuid>);

impl LegalHolds {
    /// No holds.
    #[must_use]
    pub fn empty() -> Self {
        Self::default()
    }

    /// Holds on exactly these entity ids.
    #[must_use]
    pub fn new(ids: impl IntoIterator<Item = Uuid>) -> Self {
        Self(ids.into_iter().collect())
    }

    /// Every held entity id.
    pub fn ids(&self) -> impl Iterator<Item = Uuid> + '_ {
        self.0.iter().copied()
    }

    /// True when the entity is held.
    #[must_use]
    pub fn is_held(&self, id: Uuid) -> bool {
        self.0.contains(&id)
    }

    /// The held ids among `ids`, in the order given.
    #[must_use]
    pub fn held_among(&self, ids: &[Uuid]) -> Vec<Uuid> {
        ids.iter()
            .copied()
            .filter(|id| self.0.contains(id))
            .collect()
    }

    /// The number of held entities.
    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// True when nothing is held.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Every held id, ascending.
    pub fn iter(&self) -> impl Iterator<Item = Uuid> + '_ {
        self.0.iter().copied()
    }
}

/// What a handler receives: the system context, the legal-hold snapshot and the request being
/// served (`None` for a sweep).
#[derive(Debug, Clone)]
pub struct PrivacyCtx {
    /// A system context named `privacy.<module>`.
    pub ctx: Ctx,
    /// The entities under legal hold.
    pub holds: LegalHolds,
    /// The privacy request being served.
    pub request: Option<Uuid>,
}

impl PrivacyCtx {
    /// A context for `module`'s handler: `Ctx::system("privacy.<module>", clock)`.
    #[must_use]
    pub fn system(
        module: &str,
        clock: Arc<dyn Clock>,
        holds: LegalHolds,
        request: Option<Uuid>,
    ) -> Self {
        Self {
            ctx: Ctx::system(format!("privacy.{module}"), clock),
            holds,
            request,
        }
    }
}

/// The C15 privacy handler of one module or service.
///
/// Every method authorizes `cx.ctx.principal().is_system()` and is idempotent: a re-run after a
/// crash or retry finds nothing left to do and reports zeros (a re-run reports what is still
/// `pending`). `export` never includes a secret. Erasure never runs through an event
/// subscription.
#[wrapt_core::contract]
#[async_trait]
pub trait PrivacyHandler: Send + Sync {
    /// The module name; equals the registry entry's module.
    fn module(&self) -> &'static str;

    /// Counts what the module holds about the subject, by store and relation.
    async fn find(
        &self,
        #[in_process = "carries the caller"] cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
    ) -> Result<Vec<Finding>, PrivacyError>;

    /// Everything the module holds about the subject, for an access request.
    async fn export(
        &self,
        #[in_process = "carries the caller"] cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
    ) -> Result<ExportBundle, PrivacyError>;

    /// Deletes, pseudonymizes or redacts the subject's data.
    async fn erase(
        &self,
        #[in_process = "carries the caller"] cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
        mode: EraseMode,
    ) -> Result<EraseReport, PrivacyError>;

    /// Deletes data older than the cutoffs of the module's `Sweeper` rules.
    async fn expire(
        &self,
        #[in_process = "carries the caller"] cx: &PrivacyCtx,
        cutoffs: &Cutoffs,
    ) -> Result<ExpireReport, PrivacyError>;
}

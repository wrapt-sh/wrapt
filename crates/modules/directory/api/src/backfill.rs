//! The earlier records of a creation source (ADR-0126 section 6). Switching a source on affects
//! only new arrivals; an administrator can then ask, once and explicitly, for the ones that
//! existed before. The plugin that declares the source lists them, the Directory counts them for
//! the administrator and creates them.

use serde::{Deserialize, Serialize};
use wrapt_core::Ctx;

use crate::{DirectoryError, EnsureOrganization, EnsurePerson};

/// One earlier record: what the plugin would ask for if it arrived now, with
/// [`SourceArrival::Backfill`](crate::SourceArrival::Backfill).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum BackfillRequest {
    /// A person.
    Person(EnsurePerson),
    /// An organization.
    Organization(EnsureOrganization),
}

/// An earlier record and its place in the list.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BackfillCandidate {
    /// The place in the plugin's list: a run that stops here goes on after it. It is stored, so
    /// it holds ids only, never an address or a name.
    pub cursor: String,
    /// What to create.
    pub request: BackfillRequest,
}

/// A page of the plugin's list.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct BackfillPage {
    /// The candidates, in the order of the list.
    pub candidates: Vec<BackfillCandidate>,
    /// How many records of this page are older than the plugin may keep them: they wait for its
    /// retention sweep and are never offered.
    pub outside_retention: u64,
    /// Where the next page starts; `None` at the end. A page can be empty and not the last.
    pub next: Option<String>,
}

/// The earlier records a plugin has for one of its creation sources.
#[wrapt_core::contract]
#[async_trait::async_trait]
pub trait BackfillCandidates: Send + Sync {
    /// The records after `after` in a stable order, about `limit` of them. Only what the source
    /// would create from a new arrival, and only within the plugin's retention. `cx` is the
    /// platform's, for the counts of a preview too.
    async fn page(
        &self,
        cx: &Ctx,
        after: Option<&str>,
        limit: u32,
    ) -> Result<BackfillPage, DirectoryError>;

    /// Whether the list still has `candidate`: since it was read, the record may have become
    /// private, or was deleted, purged or erased. The Directory asks in `tx`, the transaction in
    /// the plugin's schema that creates the record next, before it takes a lock of its own there.
    /// The answer has to hold until `tx` ends: take the lock the plugin's erasure takes, or lock
    /// the rows. `false` counts the record as kept out and creates nothing.
    #[in_process = "works in the caller's transaction, and its locks last as long as that"]
    async fn still_listed(
        &self,
        cx: &Ctx,
        tx: &mut (dyn std::any::Any + Send),
        candidate: &BackfillCandidate,
    ) -> Result<bool, DirectoryError>;
}

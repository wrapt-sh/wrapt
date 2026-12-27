//! The CRM's copy of its base rows in the Directory (ADR-0126 section 4, plan DR3 task 6).
//!
//! Until the Directory takes over, the CRM stays the writer of people, companies, emails,
//! domains, affiliations, account links and product accounts. Every path that writes one of
//! those rows calls a helper of [`mirror`] in the same transaction, after its own writes, so the
//! Directory's rows commit or roll back with the CRM's. The helpers read the CRM's current state
//! of the entity through [`snapshot`] and push the whole of it through the handle, which writes
//! only what changed. The back-fill and the drift checker use the same snapshots.
//!
//! `value_norm` of an identifier is the value the CRM stores in `person_email.email` and
//! `company_domain.domain` (both normalised on the way in), so the Directory's uniqueness is the
//! CRM's and a mirror write never reports a conflict the CRM does not have.

pub(crate) mod adopt;
pub(crate) mod backfill;
pub(crate) mod merged;
pub(crate) mod mirror;
pub(crate) mod rules;
pub(crate) mod snapshot;
pub(crate) mod source;
pub(crate) mod unmerged;

use wrapt_directory_api::DirectoryWrites;

use crate::service::Service;

impl Service {
    /// The Directory handle the mirror helpers write through.
    pub(crate) fn dir(&self) -> &dyn DirectoryWrites {
        self.deps.directory.as_ref()
    }
}

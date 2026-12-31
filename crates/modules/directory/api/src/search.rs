//! The port the Directory's search provider reads the CRM's facets through (ADR-0126 section 12,
//! plan DR5b task 6). The Directory indexes people and organizations from its own rows; what a
//! person's or a company's palette line also shows (a role at a company, the stage of its first
//! open deal, whose account it is) is the CRM's, so the CRM implements this trait and the
//! composition root hands it to the provider. Without an implementation the provider builds the
//! documents from the Directory's rows alone.

use serde::{Deserialize, Serialize};
use uuid::Uuid;
use wrapt_core::Ctx;

use crate::DirectoryError;

/// What the CRM adds to a person's document.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersonSearchFacets {
    /// The title the subtitle shows: the role at the person's first current affiliation (the
    /// primary contact first, then the oldest), or the person's own title when that has none.
    pub title: Option<String>,
    /// The name of the company of that affiliation.
    pub company_name: Option<String>,
}

/// What the CRM adds to an organization's document.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrganizationSearchFacets {
    /// The stage name of the organization's first open deal (the oldest).
    pub stage_name: Option<String>,
    /// The stage key of that deal.
    pub stage_key: Option<String>,
    /// The account owner the document is "theirs" for.
    pub owner: Option<Uuid>,
}

/// The CRM's facets of people and organizations for the Directory's search documents. A read in
/// a transaction of the implementer's own; it does not depend on the CRM being enabled (the
/// indexer reconciles while a plugin is off).
#[wrapt_core::contract]
#[async_trait::async_trait]
pub trait SearchFacets: Send + Sync {
    /// Whether a purge of the CRM runs or ran: nothing the CRM asserts is indexed then, so a
    /// delayed index operation cannot rebuild the documents the purge deleted (ADR-0115). The
    /// fence is the CRM's own and is cleared when the CRM is enabled again.
    ///
    /// # Errors
    /// [`DirectoryError::Unavailable`] while the CRM's fence cannot be read.
    async fn purging(&self, cx: &Ctx) -> Result<bool, DirectoryError>;

    /// The facets of the person `id`; empty for a person the CRM does not know.
    ///
    /// # Errors
    /// [`DirectoryError::Unavailable`] while the CRM's rows cannot be read.
    async fn person(&self, cx: &Ctx, id: Uuid) -> Result<PersonSearchFacets, DirectoryError>;

    /// The facets of the organization `id`; empty for an organization the CRM does not know.
    ///
    /// # Errors
    /// [`DirectoryError::Unavailable`] while the CRM's rows cannot be read.
    async fn organization(
        &self,
        cx: &Ctx,
        id: Uuid,
    ) -> Result<OrganizationSearchFacets, DirectoryError>;

    /// The organization a CRM deal belongs to, whether or not the deal is deleted; `None` for a
    /// deal the CRM does not know. The organization's document names the stage of its first open
    /// deal, so a change of a deal re-indexes it.
    ///
    /// # Errors
    /// [`DirectoryError::Unavailable`] while the CRM's rows cannot be read.
    async fn deal_organization(
        &self,
        cx: &Ctx,
        deal_id: Uuid,
    ) -> Result<Option<Uuid>, DirectoryError>;
}

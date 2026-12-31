//! The port the drift checker reads the CRM's side through (ADR-0126 section 4, design D7). The
//! CRM implements it over the same snapshots its write paths and its back-fill use, in a read
//! transaction of its own; the Directory compares the result with its rows and never repairs.

use serde::{Deserialize, Serialize};
use uuid::Uuid;
use wrapt_core::Ctx;

use crate::{
    AccountUpsert, AssertIdentifier, AssertRelation, DirectoryError, OrganizationUpsert,
    PersonUpsert, RuleSet,
};

/// Which entities a read of the source returns.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MirrorSelect {
    /// Up to `limit` entities with an id above `after`, in id order.
    After {
        /// The last id of the previous page; `None` starts at the beginning.
        after: Option<Uuid>,
        /// The page size.
        limit: i64,
    },
    /// These entities (a recheck of the ones that differed).
    Ids(Vec<Uuid>),
}

/// A person as the source asserts it: the row, the addresses and the current affiliations.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PersonMirror {
    /// The row.
    pub upsert: PersonUpsert,
    /// The addresses it asserts.
    pub emails: Vec<AssertIdentifier>,
    /// The current `works_at` relations it asserts.
    pub works_at: Vec<AssertRelation>,
}

/// A product account linked to an organization.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MirroredLink {
    /// The account.
    pub account: AccountUpsert,
    /// Whether the link is current (`billed_as` is asserted) or closed.
    pub linked: bool,
}

/// An organization as the source asserts it: the row, the domains and the account links.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OrganizationMirror {
    /// The row.
    pub upsert: OrganizationUpsert,
    /// The domains it asserts.
    pub domains: Vec<AssertIdentifier>,
    /// Its account links.
    pub links: Vec<MirroredLink>,
}

/// The source's current rows, for comparison with the Directory's copy.
#[wrapt_core::contract]
#[async_trait::async_trait]
pub trait MirrorSource: Send + Sync {
    /// The plugin whose assertions the source stands for (`source_plugin` of the Directory's
    /// assertions): the checker compares only the Directory's assertions of this plugin.
    fn plugin(&self) -> &'static str;

    /// People with what the source asserts about them.
    ///
    /// # Errors
    /// [`DirectoryError::Unavailable`] while the source cannot be read.
    async fn people(
        &self,
        cx: &Ctx,
        select: MirrorSelect,
    ) -> Result<Vec<PersonMirror>, DirectoryError>;

    /// Organizations with what the source asserts about them.
    ///
    /// # Errors
    /// [`DirectoryError::Unavailable`] while the source cannot be read.
    async fn organizations(
        &self,
        cx: &Ctx,
        select: MirrorSelect,
    ) -> Result<Vec<OrganizationMirror>, DirectoryError>;

    /// Product accounts: up to `limit` after the `(namespace, account_id)` cursor, in key order.
    ///
    /// # Errors
    /// [`DirectoryError::Unavailable`] while the source cannot be read.
    async fn accounts(
        &self,
        cx: &Ctx,
        after: Option<(String, String)>,
        limit: i64,
    ) -> Result<Vec<AccountUpsert>, DirectoryError>;

    /// The source's domain rules and match overrides, for comparison; `None` when the source
    /// keeps none (the default: nothing to compare).
    ///
    /// # Errors
    /// [`DirectoryError::Unavailable`] while the source cannot be read.
    async fn rules(&self, _cx: &Ctx) -> Result<Option<RuleSet>, DirectoryError> {
        Ok(None)
    }
}

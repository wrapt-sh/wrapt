//! The CRM's privacy handler (C15, ADR-0019), interim until SV7: the trait mirrors
//! `PrivacyHandler` with local types so the privacy service can adapt it without changing the
//! CRM. Every method runs as the system actor.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::ToSchema;
use uuid::Uuid;
use wrapt_core::{Ctx, Timestamp};

use crate::CrmError;

/// Who the request is about.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SubjectIdentifiers {
    /// Email addresses.
    pub emails: Vec<String>,
    /// CRM person keys, `P-n`.
    pub person_refs: Vec<String>,
}

/// Something the CRM holds about the subject.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Finding {
    /// The table or store.
    pub store: String,
    /// The entity or row reference.
    pub reference: String,
    /// What it is.
    pub description: String,
}

/// Everything the CRM holds about the subject.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ExportBundle {
    /// One JSON document per store.
    pub documents: Vec<Value>,
}

/// How to erase.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum EraseMode {
    /// Delete the subject's own records.
    Delete,
    /// Replace shared records with "External participant".
    Pseudonymize,
}

/// What an erasure did; lists the subjects so SV7 can re-index search and redact activity.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct EraseReport {
    /// The erased person keys.
    pub subjects: Vec<String>,
}

/// Retention cutoffs per ADR-0019.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Cutoffs {
    /// Persons last seen before this instant are review candidates.
    pub persons_last_seen_before: Timestamp,
}

/// The result of `expire`: it erases nothing, it only proposes review candidates (ADR-0019 section 2).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ExpireReport {
    /// Persons without a deal and without a customer affiliation whose `last_seen_at` is past the cutoff.
    pub review_candidates: Vec<String>,
}

/// The C15 handler of the CRM.
#[wrapt_core::contract]
#[async_trait]
pub trait CrmPrivacy: Send + Sync {
    /// The module id.
    fn module(&self) -> &'static str;

    /// Finds what the CRM holds about the subject.
    ///
    /// # Errors
    /// `Unavailable` when the store fails.
    async fn find(&self, cx: &Ctx, subject: &SubjectIdentifiers) -> Result<Vec<Finding>, CrmError>;

    /// Exports what the CRM holds about the subject.
    ///
    /// # Errors
    /// `Unavailable` when the store fails.
    async fn export(
        &self,
        cx: &Ctx,
        subject: &SubjectIdentifiers,
    ) -> Result<ExportBundle, CrmError>;

    /// Erases the subject: the person row stays as a tombstone and its identifier is remembered
    /// so matching never recreates it.
    ///
    /// # Errors
    /// `Unavailable` when the store fails.
    async fn erase(
        &self,
        cx: &Ctx,
        subject: &SubjectIdentifiers,
        mode: EraseMode,
    ) -> Result<EraseReport, CrmError>;

    /// Reports retention review candidates; never destructive.
    ///
    /// # Errors
    /// `Unavailable` when the store fails.
    async fn expire(&self, cx: &Ctx, cutoffs: &Cutoffs) -> Result<ExpireReport, CrmError>;

    /// Hard-deletes the people who sat in the trash since before `before`, with their emails,
    /// touch row, affiliations, field sources, merge records, match overrides and the people
    /// merged into them. Text that names them in retained timeline payloads, apply-ledger and
    /// tool-request results and company merge snapshots is redacted as an erasure would, without
    /// remembering an erased identifier, so they can be created again. Company timeline items
    /// that linked them stay, unlinked.
    ///
    /// Skipped: people whose entity is in `held` (legal hold), people with a merged-away record
    /// in `held`, people affiliated with a held company, that is a company in `held` or one that a
    /// company in `held` was merged into (the affiliation counts whether or not it has ended, and
    /// so does one of a merged-away person; the person and the affiliation stay until the hold
    /// ends, then the next sweep purges them),
    /// erased people (the erased row is the CRM's tombstone) and merged-away people themselves
    /// (they go with their survivor). Runs while the plugin is off or in maintenance.
    /// Returns how many people were purged.
    ///
    /// # Errors
    /// `Unavailable` when the store fails.
    async fn purge_person_trash(
        &self,
        cx: &Ctx,
        before: Timestamp,
        held: &[Uuid],
    ) -> Result<u64, CrmError>;

    /// Hard-deletes the deals and companies that sat in the trash since before `before`, deals
    /// first, with what hangs off them: timeline items, field sources, linked tasks, stage
    /// entries, the price, domains, affiliations, the summary, signal and account rows, and the
    /// deals and companies merged into them with their merge records. Graph entities go to
    /// `purged`; revenue customers and company suggestions stay, unlinked.
    ///
    /// Skipped while a legal hold applies. A trashed deal stays when the deal, its company or a
    /// person or company linked by a timeline item the purge deletes is in `held` (or has a
    /// merged-away record in `held`). A trashed company stays when it, a person affiliated to it
    /// or a person linked by one of its timeline items is held, and while any deal of it exists.
    /// Runs while the plugin is off or in maintenance. Returns how many of each were purged.
    ///
    /// # Errors
    /// `Disabled` while the CRM is switched off; `Unavailable` when the store fails.
    async fn purge_trash(
        &self,
        cx: &Ctx,
        before: Timestamp,
        held: &[Uuid],
    ) -> Result<TrashPurged, CrmError>;
}

/// What [`CrmPrivacy::purge_trash`] deleted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrashPurged {
    /// Deals purged.
    pub deals: u64,
    /// Companies purged.
    pub companies: u64,
}

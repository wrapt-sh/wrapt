//! The mail feed (ML1b, plan Task 13): a mail a person sent from Wrapt becomes an `email.sent`
//! item on the timeline of each company it concerns. Outreach consumes
//! `integrations.action.executed`, maps it to [`MailFact`] and calls [`MailFeed`]; the CRM stays
//! free of the mail module.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;
use wrapt_core::{Ctx, Timestamp};

use crate::{CrmError, FeedOutcome};

/// Who sent the mail.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct MailSender {
    /// The person's key.
    pub user_key: String,
    /// The person's name.
    pub name: String,
}

/// What the mail was written from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct MailSource {
    /// `crm_person`, `crm_company`, `campaign_partner`, `proposal`, `meeting` or `loop_run`.
    pub kind: String,
    /// The source reference: `P-12`, `C-4`, a partner id, `PC-7`, `M-41` or `L-9/run-14`.
    #[serde(rename = "ref")]
    pub reference: String,
    /// The campaign (`MC-n`) of a partner source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub campaign_ref: Option<String>,
}

/// One mail that was sent. Facts are idempotent on `receipt_id`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct MailFact {
    /// The action receipt; the dedupe key.
    pub receipt_id: Uuid,
    /// When the mail left.
    pub sent_at: Timestamp,
    /// Who sent it.
    pub sender: MailSender,
    /// The subject.
    pub subject: String,
    /// The recipients (addresses).
    pub to: Vec<String>,
    /// The copied recipients (addresses).
    #[serde(default)]
    pub cc: Vec<String>,
    /// What it was written from; absent for a mail sent by hand from nowhere in particular.
    #[serde(default)]
    pub source: Option<MailSource>,
    /// CRM keys (`P-12`, `C-4`) the person sent from; resolved before the recipients.
    #[serde(default)]
    pub subject_refs: Vec<String>,
    /// The reference whose access decides who may read the subject and recipients. Without one
    /// (a mail with no source) the item follows the access of its company.
    #[serde(default)]
    pub visibility_ref: Option<String>,
    /// The same entity's id.
    #[serde(default)]
    pub visibility_entity_id: Option<Uuid>,
    /// The data classes of the source.
    #[serde(default)]
    pub data_classes: Vec<String>,
}

/// The CRM side of the mail feed. Runs as the system actor; it records also while the module is
/// off and never creates people or companies.
#[wrapt_core::contract]
#[async_trait]
pub trait MailFeed: Send + Sync {
    /// Applies one fact in a CRM transaction: one `email.sent` item per company the mail
    /// concerns, or [`FeedOutcome::Unmatched`] (nothing written) when there is none.
    ///
    /// # Errors
    /// `Unavailable` when the store fails; the caller retries (the fact is idempotent).
    async fn apply(&self, cx: &Ctx, fact: MailFact) -> Result<FeedOutcome, CrmError>;

    /// [`apply`](Self::apply) inside one project: the companies the fact names are looked up
    /// there only. `None` is the Default project while isolation is off. An implementation that
    /// does not know projects answers `Unavailable` to a `Some`.
    ///
    /// # Errors
    /// As `apply`.
    async fn apply_in(
        &self,
        cx: &Ctx,
        fact: MailFact,
        project: Option<uuid::Uuid>,
    ) -> Result<FeedOutcome, CrmError> {
        match project {
            None => self.apply(cx, fact).await,
            Some(_) => Err(CrmError::Unavailable),
        }
    }
}

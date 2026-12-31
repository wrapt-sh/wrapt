//! The two in-process ports Web uses (DT5c D7, ADR-0066, ADR-0082 "Callers"): a read-only
//! company directory that applies the CRM's own visibility, and the intake of identified
//! visitors. Both answer `Disabled` while `crm.enabled` is off.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;
use wrapt_core::{Ctx, Timestamp};

use crate::{CrmError, EntityRef, MatchRule, Relationship};

/// Most ids one [`CompanyDirectory::company_briefs`] call takes.
pub const MAX_COMPANY_BRIEFS: usize = 500;

/// A stage of the default pipeline, for display.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct StageBrief {
    /// The stage key, for example `demo`.
    pub key: String,
    /// The stage label shown in the CRM.
    pub label: String,
}

/// A company as Web names it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CompanyBrief {
    /// The company id (the survivor's id when the asked id was merged).
    pub id: Uuid,
    /// The key, `C-n`.
    pub key: String,
    /// The name.
    pub name: String,
    /// The stage of the company's open deal in the default pipeline, if it has one.
    pub stage: Option<StageBrief>,
    /// The relationship: the hand-set value, else prospect while a deal is open.
    pub relationship: Option<Relationship>,
    /// The key that was asked for when it was merged and this is its survivor (as
    /// `Company::redirected_from`); `None` otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redirected_from: Option<String>,
}

/// Company names and stages for Web's reports (DT5c D7).
#[wrapt_core::contract]
#[async_trait]
pub trait CompanyDirectory: Send + Sync {
    /// The briefs of the companies among `ids` that the caller may read, in the order of the
    /// first asked id that names each; a merged id is answered by its survivor. A company the
    /// caller cannot read is omitted without a trace. A principal that may not read the CRM at
    /// all (a guest, a token without `crm:read`) gets an empty list.
    ///
    /// # Errors
    /// `Invalid` for more than [`MAX_COMPANY_BRIEFS`] ids, `Disabled` while the CRM is off,
    /// `Unavailable` when the store fails.
    async fn company_briefs(&self, cx: &Ctx, ids: &[Uuid]) -> Result<Vec<CompanyBrief>, CrmError>;
}

/// How the visitor identified themselves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum IntakeVia {
    /// A form on a tracked site.
    Form,
    /// A product sign-up.
    Signup,
}

/// The channel, source, medium and campaign of a visitor's touch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct TouchSummary {
    /// The channel, for example `Paid Search`.
    pub channel: String,
    /// The source, for example `google`.
    #[serde(default)]
    pub source: Option<String>,
    /// The medium.
    #[serde(default)]
    pub medium: Option<String>,
    /// The campaign.
    #[serde(default)]
    pub campaign: Option<String>,
    /// When the touch happened (the Web tracker's time).
    #[serde(default)]
    pub at: Option<Timestamp>,
}

/// An identified visitor, as Web hands it over (personal data; never logged or put in events).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct VisitorIdentified {
    /// The `web.visitor.identified` event id; a second call with it writes nothing.
    pub event_id: Uuid,
    /// The Web namespace the visitor belongs to (a property's namespace).
    pub namespace: String,
    /// The email address.
    pub email: String,
    /// The name given, if any.
    #[serde(default)]
    pub name: Option<String>,
    /// How the visitor identified themselves.
    pub via: IntakeVia,
    /// A company hint from the form (not used for matching).
    #[serde(default)]
    pub company_hint: Option<String>,
    /// The first touch, for the optional lead source.
    #[serde(default)]
    pub first_touch: Option<TouchSummary>,
    /// The last touch, for campaign measurement.
    #[serde(default)]
    pub last_touch: Option<TouchSummary>,
    /// The "how did you hear about us" answer from the visitor's card (personal text; read by
    /// the intake job from `PersonDirectory`, never carried by an event).
    #[serde(default)]
    pub self_reported: Option<String>,
}

/// What an intake did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct IntakeOutcome {
    /// The person matched or created, if any.
    pub person: Option<EntityRef>,
    /// The person's company, if the address's domain resolved to one the caller can read.
    pub company: Option<EntityRef>,
    /// True when this call created the person.
    pub created: bool,
    /// The rule that decided.
    pub rule: MatchRule,
    /// True when the `event_id` was handled before and this call wrote nothing.
    pub duplicate: bool,
}

/// The CRM side of Web's identification hand-over (ADR-0082 "Callers": Web, Phase 4).
#[wrapt_core::contract]
#[async_trait]
pub trait WebIntake: Send + Sync {
    /// Creates or matches the person of an identified visitor. A form creates a person for any
    /// address except `internal`, `ignored` and `disposable` domains and an erased address, and
    /// affiliates it only to a company whose domain the CRM knows; a sign-up creates a person
    /// only for a known company with an open deal or a paying status, and matches an existing
    /// one otherwise. Every decision is recorded with caller `web`.
    ///
    /// # Errors
    /// `Invalid` for a malformed address, `Disabled` while the CRM is off, `Unavailable` when
    /// the store fails (the call is idempotent by `event_id`; retry).
    async fn visitor_identified(
        &self,
        cx: &Ctx,
        visitor: VisitorIdentified,
    ) -> Result<IntakeOutcome, CrmError>;

    /// [`visitor_identified`](Self::visitor_identified) inside one project (`None`: the Default
    /// project while isolation is off). An implementation that does not know projects answers
    /// `Unavailable` to a `Some`.
    ///
    /// # Errors
    /// As `visitor_identified`.
    async fn visitor_identified_in(
        &self,
        cx: &Ctx,
        visitor: VisitorIdentified,
        project: Option<uuid::Uuid>,
    ) -> Result<IntakeOutcome, CrmError> {
        match project {
            None => self.visitor_identified(cx, visitor).await,
            Some(_) => Err(CrmError::Unavailable),
        }
    }
}

//! Persons for the Web module (DT5c D5, ADR-0062, ADR-0066): the identity graph's person with
//! contact details and touches, and the hand-off records of visitors who identified themselves by
//! a form or a sign-up.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use wrapt_core::{Ctx, Timestamp};

use crate::AnalyticsError;

/// A marketing touch: the traffic source of one session (WEB-FR-33).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Touch {
    /// The channel (`Direct`, `Organic Search`, `Paid Search`, ...).
    pub channel: String,
    /// The source (`google`, a referrer domain), empty when unknown.
    pub source: String,
    /// The medium, empty when unknown.
    pub medium: String,
    /// The campaign, empty when none.
    pub campaign: String,
    /// The landing page path.
    pub landing_path: String,
    /// The click-id type (`gclid`, ...), empty when none.
    pub click_id_type: String,
    /// When the session started.
    pub at: Timestamp,
}

/// A person of the identity graph as Web shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersonCard {
    /// The canonical person id (a merged person is answered by its survivor).
    pub person_id: Uuid,
    /// The identity namespace.
    pub namespace: String,
    /// The canonical email, when known.
    pub email: Option<String>,
    /// The name, when known.
    pub name: Option<String>,
    /// The domain of the email.
    pub email_domain: Option<String>,
    /// The `company` trait the person gave, as written.
    pub company_hint: Option<String>,
    /// The answer to "how did you hear about us", as the person wrote it, from the reserved
    /// trait `$hx_how_heard` of the Postgres person. Personal text: a card is only answered to
    /// callers with `dc:analytics.pii`, the same gate as `email`.
    #[serde(default)]
    pub self_reported: Option<String>,
    /// The CRM person key (`P-n`) of the person with this email, read from `dim.person_email`.
    /// `None` without a ClickHouse store or when the CRM holds no such person.
    pub crm_person_key: Option<String>,
    /// When the person was first seen.
    pub first_seen: Timestamp,
    /// The first touch; `None` without a ClickHouse store or without a counted session.
    pub first_touch: Option<Touch>,
    /// The last non-direct touch; the same rules.
    pub last_touch: Option<Touch>,
}

/// How a visitor became known.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IdentifiedVia {
    /// A `signup_completed` event with a user id (the app backend's server SDK).
    Signup,
    /// A form with `data-hx-identify` (the tracker's reserved trait `$hx_form`).
    Form,
}

impl IdentifiedVia {
    /// The stored name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Signup => "signup",
            Self::Form => "form",
        }
    }
}

/// One hand-off record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Identification {
    /// The order the records are paged by.
    pub seq: i64,
    /// The event that identified the visitor.
    pub event_uuid: Uuid,
    /// The identity namespace.
    pub namespace: String,
    /// The canonical person at the time of the record.
    pub person_id: Uuid,
    /// How the visitor became known.
    pub via: IdentifiedVia,
    /// When the event happened.
    pub occurred_at: Timestamp,
}

/// The most records one `identifications` page returns.
pub const IDENTIFICATIONS_MAX: u32 = 500;

/// Reads persons and hand-off records for the Web module.
///
/// `persons` and `person_by_email` need `dc:analytics.pii` or the system principal and answer
/// [`AnalyticsError::Forbidden`] otherwise; `identifications` is the system principal only. The
/// `analytics.enabled` gate applies to all three.
#[async_trait]
pub trait PersonDirectory: Send + Sync {
    /// Persons by id (merged persons are answered by their survivor, once).
    ///
    /// # Errors
    /// Disabled, forbidden or a store failure.
    async fn persons(
        &self,
        cx: &Ctx,
        namespace: &str,
        ids: &[Uuid],
    ) -> Result<Vec<PersonCard>, AnalyticsError>;

    /// The person with this email (any spelling; the canonical form is matched).
    ///
    /// # Errors
    /// Disabled, forbidden or a store failure.
    async fn person_by_email(
        &self,
        cx: &Ctx,
        namespace: &str,
        email: &str,
    ) -> Result<Option<PersonCard>, AnalyticsError>;

    /// Hand-off records after `after_seq` in `seq` order, at most `limit` (clamped to
    /// [`IDENTIFICATIONS_MAX`]): the contiguous ready prefix only. A record is ready once the
    /// sessions job's cursor has passed its `ingested_at` (so the identifying session exists) or
    /// it is older than two hours; the page stops at the first record that is not ready, so a
    /// caller that advances its cursor to the last record it got never skips one.
    ///
    /// # Errors
    /// Disabled, forbidden (not the system principal) or a store failure.
    async fn identifications(
        &self,
        cx: &Ctx,
        after_seq: i64,
        limit: u32,
    ) -> Result<Vec<Identification>, AnalyticsError>;
}

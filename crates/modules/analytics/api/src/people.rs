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

/// A person with the time they became one: when they signed up, or when their address became
/// known.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArrivedPerson {
    /// The person.
    pub card: PersonCard,
    /// When.
    pub arrived: Timestamp,
}

/// A page of [`PersonDirectory::known_by_email`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct KnownPersons {
    /// The persons, in the order they changed.
    pub persons: Vec<ArrivedPerson>,
    /// Where the next page starts: every person up to here was looked at.
    pub through: i64,
    /// Whether persons after `through` can be read now.
    pub more: bool,
}

/// Which persons of the past [`PersonDirectory::earlier`] lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EarlierPersons {
    /// Those who signed up.
    SignedUp,
    /// Those who gave their address on a website, without signing up or using a form. Whether it was
    /// on a website is kept with the address. For one from before it was kept, the events that are
    /// still there decide: all identifications have to come from websites.
    KnownByEmail,
}

/// A page of [`PersonDirectory::earlier`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EarlierPage {
    /// The persons, by id.
    pub persons: Vec<ArrivedPerson>,
    /// Persons of this page past the retention period, who wait for the sweeper.
    pub outside_retention: u64,
    /// Where the next page starts; `None` at the end. A page can be empty and not the last.
    pub next: Option<Uuid>,
}

/// An address Analytics keeps, and a person that has it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeptAddress {
    /// The address as the caller wrote it.
    pub email: String,
    /// The person, a merged one too.
    pub person_id: Uuid,
}

/// The most records one `identifications` page returns.
pub const IDENTIFICATIONS_MAX: u32 = 500;

/// Reads persons and hand-off records for the Web module.
///
/// `persons` and `person_by_email` need `dc:analytics.pii` or the system principal and answer
/// [`AnalyticsError::Forbidden`] otherwise; `identifications` is the system principal only. The
/// `analytics.enabled` gate applies to all of them but `kept_addresses`.
#[wrapt_core::contract]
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

    /// Persons who gave their address on a website, did not sign up and used no form, in the order
    /// they changed: the persons after `after_seq` that have not changed for ten minutes. In that
    /// time a form or a sign-up of the same visit is recorded, and then the person is not listed.
    /// Only those whose address became known at `since` or later, by the time of the event that
    /// told it: not when the person was first seen, and not when Analytics read the event. A
    /// person is listed again after a change.
    ///
    /// # Errors
    /// Disabled, forbidden (not the system principal) or a store failure.
    async fn known_by_email(
        &self,
        cx: &Ctx,
        since: Timestamp,
        after_seq: i64,
        limit: u32,
    ) -> Result<KnownPersons, AnalyticsError>;

    /// The persons with an email that Analytics has from before, by id, `limit` of them looked at
    /// per page. A sign-up counts while its event is kept.
    ///
    /// # Errors
    /// Disabled, forbidden (not the system principal) or a store failure.
    async fn earlier(
        &self,
        cx: &Ctx,
        which: EarlierPersons,
        after: Option<Uuid>,
        limit: u32,
    ) -> Result<EarlierPage, AnalyticsError>;

    /// Which of `emails` a person still has, in any namespace. An address that is not answered is
    /// not kept any more, by whatever ended it: the retention rule with its exceptions, an
    /// erasure or a purge. Answers while Analytics is off too, because its retention goes on.
    ///
    /// # Errors
    /// Forbidden (not the system principal) or a store failure.
    async fn kept_addresses(
        &self,
        cx: &Ctx,
        emails: &[String],
    ) -> Result<Vec<KeptAddress>, AnalyticsError>;
}

//! Company visits and the visitor view (DT5c D12, PRD-06 §9, ADR-0066): what
//! `GET /web/properties/{property}/companies`, `.../companies/{company}` and
//! `.../visitors/{person_id}` return.
//!
//! A company the caller may read in the CRM appears with its key, name and stage; one the caller
//! may not read is never named, counted per company or given an id. Contact details
//! (names, emails) come only with `dc:analytics.pii`.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;
use wrapt_core::{Date, Timestamp};

use crate::ReportRange;

/// The stage of a company's open deal, as the CRM labels it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CompanyStage {
    /// The stage key.
    pub key: String,
    /// The label the CRM shows.
    pub label: String,
}

/// A CRM company the caller may read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CompanyRef {
    /// The company id.
    pub id: Uuid,
    /// The key, `C-n`.
    pub key: String,
    /// The name.
    pub name: String,
    /// The stage of its open deal; null without one.
    pub stage: Option<CompanyStage>,
}

/// A page and how many times it was viewed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CompanyPageViews {
    /// The path.
    pub path: String,
    /// Pageviews.
    pub views: u64,
}

/// The buying signal of a company: the newest detection (filled by the signal job).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct BuyingSignalRef {
    /// When the rule fired.
    pub at: Timestamp,
    /// The rule: `intent_pages` or `pricing_views`.
    pub rule: String,
}

/// One company, or one unknown business domain, in a range.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CompanyVisitRow {
    /// The CRM company; null for an unknown business domain.
    pub company: Option<CompanyRef>,
    /// The domain that matched; empty for a company found only by its account.
    pub domain: String,
    /// Distinct people.
    pub people: u64,
    /// Pageviews.
    pub pageviews: u64,
    /// Distinct sessions.
    pub sessions: u64,
    /// The most viewed pages.
    pub top_pages: Vec<CompanyPageViews>,
    /// The last activity in the range.
    pub last_seen: Timestamp,
    /// How the people were found: `identified` (email domain), `account`.
    pub identified_by: Vec<String>,
    /// The newest buying signal; null while none was detected.
    pub buying_signal: Option<BuyingSignalRef>,
}

/// `GET /web/properties/{property}/companies`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct CompanyVisits {
    /// The property's slug.
    pub property: String,
    /// The range, in the property's time zone.
    pub range: ReportRange,
    /// Most people first, then pageviews (at most `limit`).
    pub rows: Vec<CompanyVisitRow>,
    /// Rows of CRM companies the caller may not read; they are dropped and only counted.
    pub hidden_count: u64,
    /// False while the property never received an event; the screen keeps its empty state.
    pub has_data: bool,
}

/// One day of a company.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CompanyDay {
    /// The day, in the property's time zone.
    pub day: Date,
    /// Distinct people that day.
    pub people: u64,
    /// Pageviews that day.
    pub pageviews: u64,
}

/// A person of a company (with `dc:analytics.pii`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CompanyPerson {
    /// The person; `GET .../visitors/{person_id}` opens it.
    pub person_id: Uuid,
    /// The name, when known.
    pub name: Option<String>,
    /// The email, when known.
    pub email: Option<String>,
    /// The CRM person key, `P-n`, when the CRM holds this email.
    pub crm_person_key: Option<String>,
    /// Sessions in the range; null when the company has no CRM record to read sessions by.
    pub sessions: Option<u64>,
    /// The end of the newest session in the range; null as above.
    pub last_seen: Option<Timestamp>,
}

/// `GET /web/properties/{property}/companies/{company}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct CompanyDetail {
    /// The property's slug.
    pub property: String,
    /// The range, in the property's time zone.
    pub range: ReportRange,
    /// The company's numbers and top pages.
    pub row: CompanyVisitRow,
    /// People and pageviews per day.
    pub series: Vec<CompanyDay>,
    /// Its people (at most 50, most recent first); empty without `dc:analytics.pii`.
    pub people: Vec<CompanyPerson>,
    /// True when the caller lacks `dc:analytics.pii`: only `row.people` (the count) is given.
    pub people_hidden: bool,
}

/// A marketing touch of a visitor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct VisitorTouch {
    /// The channel.
    pub channel: String,
    /// The source; empty when unknown.
    pub source: String,
    /// The medium; empty when unknown.
    pub medium: String,
    /// The campaign; empty when none.
    pub campaign: String,
    /// The landing page.
    pub landing_path: String,
    /// When the session started.
    pub at: Timestamp,
}

/// The person behind a visitor view.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct VisitorPerson {
    /// The canonical person id.
    pub person_id: Uuid,
    /// The name, when known.
    pub name: Option<String>,
    /// The email, when known.
    pub email: Option<String>,
    /// The domain of the email.
    pub email_domain: Option<String>,
    /// The company the person gave, as written.
    pub company_hint: Option<String>,
    /// The CRM person key, `P-n`, when the CRM holds this email.
    pub crm_person_key: Option<String>,
    /// When the person was first seen.
    pub first_seen: Timestamp,
    /// The first touch.
    pub first_touch: Option<VisitorTouch>,
    /// The last non-direct touch.
    pub last_touch: Option<VisitorTouch>,
}

/// A page viewed in a session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct VisitorPage {
    /// The path.
    pub path: String,
    /// When.
    pub at: Timestamp,
}

/// An event of a session that is not a pageview.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct VisitorEvent {
    /// The event name.
    pub event: String,
    /// When.
    pub at: Timestamp,
    /// The path it happened on.
    pub path: String,
}

/// One session of a journey.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct VisitorSession {
    /// The session key.
    pub session_key: String,
    /// The property's slug.
    pub property: String,
    /// The person of the session.
    pub person_id: Uuid,
    /// Start.
    pub started_at: Timestamp,
    /// End.
    pub ended_at: Timestamp,
    /// The channel.
    pub channel: String,
    /// `utm_source`.
    pub utm_source: String,
    /// `utm_medium`.
    pub utm_medium: String,
    /// `utm_campaign`.
    pub utm_campaign: String,
    /// The referrer domain.
    pub referrer_domain: String,
    /// The click-id type (`gclid`, ...), empty when none.
    pub click_id_type: String,
    /// The landing page.
    pub entry_path: String,
    /// Pageviews.
    pub pageviews: u32,
    /// The goals the session reached.
    pub goals: Vec<String>,
    /// The session's CRM company when the caller may read it.
    pub company: Option<CompanyRef>,
    /// True when the session has a CRM company the caller may not read: it is shown without id,
    /// key or name.
    pub company_hidden: bool,
    /// How the company was found: `identified`, `account` or empty.
    pub company_source: String,
    /// The pages viewed, oldest first.
    pub pages: Vec<VisitorPage>,
    /// The other events, oldest first.
    pub events: Vec<VisitorEvent>,
}

/// `GET /web/properties/{property}/visitors/{person_id}` (needs `dc:analytics.pii`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct VisitorView {
    /// The property's slug.
    pub property: String,
    /// The range of the journey, in the property's time zone.
    pub range: ReportRange,
    /// The person.
    pub person: VisitorPerson,
    /// The company of the newest session whose company the caller may read.
    pub company: Option<CompanyRef>,
    /// Sessions, newest first (at most 50), with the anonymous history merged in.
    pub sessions: Vec<VisitorSession>,
}

//! Company activity for the Web module (DT5c D6, ADR-0066, ADR-0065): what the companies that
//! visited a property did, and the journey of a person or a company.
//!
//! This is an analytics **port**, not a C3 kind: C3's REST route and cache cannot apply the CRM's
//! company visibility, so only `wrapt-web` calls it and filters every company
//! through the CRM's `CompanyDirectory` as the caller. Neither read has a REST route or a cache.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use wrapt_core::{Ctx, Timestamp};

use crate::{AnalyticsError, TimeRange};

/// The most rows one `companies` page has.
pub const COMPANIES_PAGE_MAX: u32 = 500;
/// The default page size of `companies`.
pub const COMPANIES_PAGE_DEFAULT: u32 = 100;
/// The most `paths` patterns a request has.
pub const PATHS_MAX: usize = 20;
/// The most `top_pages` a row has.
pub const TOP_PAGES_MAX: u32 = 10;
/// The most person ids a row carries with `include_people`.
pub const PEOPLE_IDS_MAX: usize = 50;
/// The longest range, in days (25 months, the retention of the events).
pub const RANGE_MAX_DAYS: i64 = 762;
/// The most sessions a journey has.
pub const JOURNEY_SESSIONS_MAX: u32 = 100;
/// The most pages (and, separately, events) a journey session lists.
pub const JOURNEY_EVENTS_MAX: u32 = 50;
/// The default length of a journey range.
pub const JOURNEY_DEFAULT_DAYS: u64 = 90;

/// How a company was found (ADR-0066 resolution order).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompanySource {
    /// The email domain of an identified person.
    Identified,
    /// The account of the visitor.
    Account,
}

impl CompanySource {
    /// The stored name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Identified => "identified",
            Self::Account => "account",
        }
    }

    /// The source named `name`.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "identified" => Some(Self::Identified),
            "account" => Some(Self::Account),
            _ => None,
        }
    }
}

/// A company to read: by CRM company id or by domain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum CompanySel {
    /// A CRM company.
    Id {
        /// The company id (a merged company is answered by its survivor).
        id: Uuid,
    },
    /// A domain: the CRM company that holds it, or an unknown business domain.
    Domain {
        /// The registrable domain.
        domain: String,
    },
}

/// A page path: exact (`/pricing`) or a prefix (`/docs/*`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PathPattern(pub String);

impl PathPattern {
    /// The prefix when the pattern ends with `*`, else `None` (an exact path).
    #[must_use]
    pub fn prefix(&self) -> Option<&str> {
        self.0.strip_suffix('*')
    }
}

/// The time zone the days of a `by_day` answer are cut in.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DayZone {
    /// Each property's own time zone.
    #[default]
    Property,
    /// UTC.
    Utc,
}

/// Keyset paging: the opaque cursor of the previous page and the page size.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompaniesPage {
    /// `next` of the previous page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<String>,
    /// At most 500 rows (default 100).
    #[serde(default = "default_page_limit")]
    pub limit: u32,
}

const fn default_page_limit() -> u32 {
    COMPANIES_PAGE_DEFAULT
}

impl Default for CompaniesPage {
    fn default() -> Self {
        Self {
            after: None,
            limit: COMPANIES_PAGE_DEFAULT,
        }
    }
}

/// What `companies` reads.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompaniesRequest {
    /// Property slugs; empty means every property.
    #[serde(default)]
    pub properties: Vec<String>,
    /// The range (at most 25 months).
    pub range: TimeRange,
    /// One row per company and day instead of one per company.
    #[serde(default)]
    pub by_day: bool,
    /// The zone of the days of `by_day`.
    #[serde(default)]
    pub tz: DayZone,
    /// Only these companies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub companies: Option<Vec<CompanySel>>,
    /// Only activity on these paths (at most 20).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paths: Option<Vec<PathPattern>>,
    /// Only people found this way.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identified_by: Option<CompanySource>,
    /// Rows with at least this many people.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_people: Option<u32>,
    /// Rows with at least this many pageviews.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_pageviews: Option<u32>,
    /// Lists up to 50 person ids per row; needs `dc:analytics.pii`.
    #[serde(default)]
    pub include_people: bool,
    /// Pages per row, at most 10 (default 5).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub top_pages: Option<u32>,
    /// Paging.
    #[serde(default)]
    pub page: CompaniesPage,
}

/// A page and how many times it was viewed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageViews {
    /// The path.
    pub path: String,
    /// Pageviews.
    pub views: u64,
}

/// One row of `companies`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompanyActivityRow {
    /// The CRM company; `None` for an unknown business domain.
    pub company_id: Option<Uuid>,
    /// The CRM company key (`C-7`); `None` when there is no company or it is deleted.
    pub company_key: Option<String>,
    /// The CRM domain that matched, or the registrable domain of an unknown business domain;
    /// empty for a company found only by account.
    pub company_domain: String,
    /// The day (`YYYY-MM-DD`) with `by_day`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub day: Option<String>,
    /// How the people were found.
    pub sources: Vec<CompanySource>,
    /// Distinct resolved persons.
    pub people: u64,
    /// Pageviews.
    pub pageviews: u64,
    /// Distinct sessions.
    pub sessions: u64,
    /// The most viewed paths.
    pub top_pages: Vec<PageViews>,
    /// First activity in the range.
    pub first_seen: Timestamp,
    /// Last activity in the range.
    pub last_seen: Timestamp,
    /// Up to 50 person ids, only with `include_people`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub people_ids: Vec<Uuid>,
}

/// A page of `companies`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompaniesPageResult {
    /// The rows in `(day, company)` order.
    pub rows: Vec<CompanyActivityRow>,
    /// The cursor of the next page; `None` after the last.
    pub next: Option<String>,
}

/// Whose journey to read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JourneyTarget {
    /// One person, with the anonymous history merged into it.
    Person(Uuid),
    /// The sessions of the persons who resolve to this company at read time.
    Company(Uuid),
}

/// What `journey` reads.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JourneyRequest {
    /// The identity namespace.
    pub namespace: String,
    /// The person or company.
    #[serde(flatten)]
    pub target: JourneyTarget,
    /// The range (default the last 90 days, at most 25 months).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub range: Option<TimeRange>,
    /// At most 100 sessions (default 50).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// At most 50 pages and 50 other events per session (default 20).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub events_per_session: Option<u32>,
}

/// A page viewed in a journey session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JourneyPage {
    /// The path.
    pub path: String,
    /// When.
    pub at: Timestamp,
}

/// An event of a journey session that is not a pageview.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JourneyEvent {
    /// The event name.
    pub event: String,
    /// When.
    pub at: Timestamp,
    /// The path it happened on.
    pub path: String,
}

/// One session of a journey.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JourneySession {
    /// The session key.
    pub session_key: String,
    /// The property slug.
    pub property: String,
    /// Start.
    pub started_at: Timestamp,
    /// End.
    pub ended_at: Timestamp,
    /// The canonical person.
    pub person_id: Uuid,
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
    /// Pageviews of the session.
    pub pageviews: u32,
    /// The goals the session reached.
    pub goals: Vec<String>,
    /// The company as of the session's last write.
    pub company_id: Option<Uuid>,
    /// How that company was found.
    pub company_source: String,
    /// The pages viewed, oldest first.
    pub pages: Vec<JourneyPage>,
    /// The other events, oldest first.
    pub events: Vec<JourneyEvent>,
}

/// Company activity and journeys for the Web module. Both reads need the analytics module on, a
/// principal that may read web or product data, and ClickHouse; without a configured store they
/// answer empty results.
#[wrapt_core::contract]
#[async_trait]
pub trait CompanyActivity: Send + Sync {
    /// Companies and their activity, keyset-paged by `(day, company)`.
    ///
    /// # Errors
    /// Disabled, forbidden (`include_people` needs `dc:analytics.pii`), invalid input or a store
    /// failure.
    async fn companies(
        &self,
        cx: &Ctx,
        request: CompaniesRequest,
    ) -> Result<CompaniesPageResult, AnalyticsError>;

    /// The sessions of a person or a company, newest first. Always needs `dc:analytics.pii`.
    ///
    /// # Errors
    /// Disabled, forbidden, invalid input or a store failure.
    async fn journey(
        &self,
        cx: &Ctx,
        #[samples(
            JourneyRequest {
                namespace: "web".to_owned(),
                target: JourneyTarget::Person(Uuid::nil()),
                range: None,
                limit: Some(1),
                events_per_session: None,
            },
            JourneyRequest {
                namespace: "web".to_owned(),
                target: JourneyTarget::Company(Uuid::nil()),
                range: None,
                limit: None,
                events_per_session: Some(1),
            }
        )]
        request: JourneyRequest,
    ) -> Result<Vec<JourneySession>, AnalyticsError>;
}

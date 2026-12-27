//! Soft dependencies behind ports (plan section 2): production adapters live in the app adapter,
//! fakes in [`testing`]. A port failure is `PortError`, which the service reports as
//! `Unavailable` without echoing content.

use std::collections::BTreeMap;

use async_trait::async_trait;
use uuid::Uuid;
use wrapt_campaigns_api::{GoalModel, Money};
use wrapt_core::{Ctx, Timestamp};

/// A dependency failed or is not wired.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a campaigns dependency failed")]
pub struct PortError;

/// The projects registry's currency change (ADR-0112), implemented in the app over the registry
/// service so the currency guards apply.
#[async_trait]
pub trait ProjectCurrencyChange: Send + Sync {
    /// Changes `project`'s currency as the caller, with no acknowledged relabel.
    ///
    /// # Errors
    /// The registry's refusal: `CurrencyHasAmounts` while a module holds amounts, `Forbidden`
    /// for a caller who cannot manage the project.
    async fn change(
        &self,
        cx: &Ctx,
        project: Uuid,
        currency: &str,
    ) -> Result<(), wrapt_projects_api::ProjectsError>;
}

/// What the catalog says about a metric.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetricInfo {
    /// `MET-n`.
    pub key: String,
    /// The catalog name.
    pub name: String,
    /// The current catalog version.
    pub version: i32,
}

/// Person and company keys exist (CRM `-api`).
#[async_trait]
pub trait KeyDirectory: Send + Sync {
    /// Whether the CRM plugin is enabled. Writes that need a CRM person or company answer the
    /// typed `crm_unavailable` while it is not; the default (a fake) is enabled.
    fn crm_enabled(&self) -> bool {
        true
    }

    /// Whether the caller can read the person.
    async fn person_exists(&self, cx: &Ctx, key: &str) -> Result<bool, PortError>;
    /// Whether the caller can read the company.
    async fn company_exists(&self, cx: &Ctx, key: &str) -> Result<bool, PortError>;

    /// The key the person survives under: a merged person's key redirects to the survivor
    /// (`redirected_from` in the CRM). `None` when the CRM holds no such person (never created,
    /// erased). The default is the key itself, for an adapter that cannot follow merges.
    async fn canonical_person(&self, _cx: &Ctx, key: &str) -> Result<Option<String>, PortError> {
        Ok(Some(key.to_owned()))
    }

    /// The person's name and company as the CRM shows them to the caller; `None` when the caller
    /// may not identify people (`dc:crm.pii`) or the person is unknown.
    async fn person_brief(&self, _cx: &Ctx, _key: &str) -> Result<Option<PersonBrief>, PortError> {
        Ok(None)
    }

    /// The person's current company key, `C-n`, for the funnel's deals; it is a key, not a name,
    /// so it needs no `dc:crm.pii`. `None` when the person has none or is unknown. The default
    /// reads the brief.
    async fn person_company(&self, cx: &Ctx, key: &str) -> Result<Option<String>, PortError> {
        Ok(self
            .person_brief(cx, key)
            .await?
            .and_then(|b| b.company.map(|(k, _)| k)))
    }
}

/// A person as the CRM shows them to a caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersonBrief {
    /// The display name.
    pub name: String,
    /// The company, `(C-n, name)`.
    pub company: Option<(String, String)>,
}

/// The metric catalog (Product Analytics).
#[async_trait]
pub trait MetricCatalog: Send + Sync {
    /// The metric with its current version, `None` when the key is not in the catalog.
    async fn metric(&self, cx: &Ctx, key: &str) -> Result<Option<MetricInfo>, PortError>;
}

/// The change annotation written at launch (CM3a wires the real one).
#[async_trait]
pub trait Annotations: Send + Sync {
    /// Whether the annotation store (Analytics) is enabled right now. The durable launch
    /// annotation waits (its job snoozes) while it is not.
    fn available(&self) -> bool {
        true
    }

    /// Records that the campaign went live (CM1 best-effort call, replaced by
    /// [`Annotations::launch_annotation`] in CM3a).
    async fn launched(
        &self,
        cx: &Ctx,
        key: &str,
        name: &str,
        at: Timestamp,
    ) -> Result<(), PortError>;

    /// Inserts the launch annotation unless it exists and returns its id either way (the adapter
    /// reads it back when it was already there). `source_entity_id` is the campaign's graph id,
    /// so annotation reads apply the campaign's visibility.
    async fn launch_annotation(
        &self,
        cx: &Ctx,
        key: &str,
        name: &str,
        at: Timestamp,
        ends_at: Option<Timestamp>,
        source_entity_id: Uuid,
    ) -> Result<Uuid, PortError>;

    /// Sets the graph title of the campaign's annotations to match its current visibility.
    async fn retitle(&self, cx: &Ctx, source_entity_id: Uuid) -> Result<(), PortError>;
}

/// What a goal needs to be evaluated.
#[derive(Debug, Clone, PartialEq)]
pub struct GoalInput {
    /// The campaign slug (the UTM campaign, case-insensitive).
    pub slug: String,
    /// The metric.
    pub metric_key: String,
    /// The pinned version.
    pub metric_version: Option<i32>,
    /// How leads are credited.
    pub model: GoalModel,
    /// The start of the range.
    pub from: Timestamp,
    /// The end of the range.
    pub to: Timestamp,
    /// Days before a conversion a touch counts (1 to 180).
    pub lookback_days: u32,
}

/// The value of a goal over a range.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct GoalValue {
    /// The value; `None` when it cannot be measured.
    pub value: Option<f64>,
    /// How fresh the data is.
    pub data_through: Option<Timestamp>,
    /// Why the value is `None`.
    pub unmeasured_reason: Option<String>,
    /// The conversion figures behind the coverage (`None` when the read cannot give them).
    pub conversions: Option<ConversionFigures>,
}

/// How many conversions of the goal the campaign figures can see, each in its own unit.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ConversionFigures {
    /// Every conversion event in the range.
    pub events_all: i64,
    /// Conversion events by consented visitors.
    pub events_consented: i64,
    /// Consented persons who converted.
    pub persons_converted: i64,
    /// Of those, persons with a tracked touch of any campaign.
    pub persons_tracked: i64,
}

/// Evaluates a goal over a range (CM3a); a no-op reports it unmeasured. A metric queried at a
/// pinned version over a range with no campaign (secondary metrics and guardrails, per-day rate)
/// is [`GoalEvaluator::metric_rate`].
#[async_trait]
pub trait GoalEvaluator: Send + Sync {
    /// The value of the goal's metric for the campaign over the range.
    async fn evaluate(&self, cx: &Ctx, goal: &GoalInput) -> Result<GoalValue, PortError>;

    /// A catalog metric at a pinned version over a range as a population value: the per-day
    /// rate. `None` when it cannot be measured.
    async fn metric_rate(
        &self,
        cx: &Ctx,
        metric_key: &str,
        metric_version: i32,
        from: Timestamp,
        to: Timestamp,
    ) -> Result<Option<f64>, PortError>;
}

/// One person a campaign touched, as the Analytics membership read reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TouchedPerson {
    /// The CRM person key; `None` when the CRM holds no person.
    pub person_key: Option<String>,
    /// The person's first conversion in the range.
    pub converted_at: Timestamp,
    /// The earliest in-window session of the campaign.
    pub first_touch_at: Timestamp,
    /// The latest in-window session of the campaign.
    pub last_touch_at: Timestamp,
    /// In-window sessions of the campaign.
    pub touch_count: u64,
    /// The campaign had the first touch.
    pub sourced: bool,
    /// The campaign had any touch.
    pub influenced: bool,
    /// The campaign had the last non-direct touch.
    pub last_non_direct: bool,
}

/// The persons a campaign touched (wraps `CampaignTouchReader::persons_touched`).
#[async_trait]
pub trait TouchReader: Send + Sync {
    /// Persons who converted on the goal in the range and had a touch of the campaign within the
    /// lookback.
    async fn persons_touched(
        &self,
        cx: &Ctx,
        goal: &GoalInput,
    ) -> Result<Vec<TouchedPerson>, PortError>;
}

/// Sessions on a campaign's tracked links.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionCounts {
    /// Sessions with the campaign slug.
    pub total: i64,
    /// Sessions per `utm_content` code.
    pub per_code: BTreeMap<String, i64>,
    /// Sessions that engaged (a second pageview or a conversion); `None` when the read lacks it.
    pub engaged: Option<i64>,
    /// How fresh the data is.
    pub data_through: Option<Timestamp>,
}

/// Revenue of the linked companies as the CRM reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RevenueState {
    /// The caller may not read revenue (`dc:revenue`).
    Hidden,
    /// No revenue is recorded.
    Absent,
    /// Revenue per currency.
    Known {
        /// Won deal value.
        won_value: Vec<Money>,
        /// Monthly recurring revenue.
        mrr: Vec<Money>,
    },
}

/// CRM deals of the linked companies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DealFacts {
    /// Deals created since the range start (qualified).
    pub qualified: i64,
    /// Open deal value per currency.
    pub pipeline: Vec<Money>,
    /// Won deals.
    pub won: i64,
    /// Revenue.
    pub revenue: RevenueState,
}

/// The funnel's inputs from Analytics and the CRM.
#[async_trait]
pub trait FunnelSource: Send + Sync {
    /// Sessions of the campaign in the range, in total and per link code.
    async fn sessions(
        &self,
        cx: &Ctx,
        slug: &str,
        from: Timestamp,
        to: Timestamp,
    ) -> Result<SessionCounts, PortError>;

    /// Deals of these companies created since `since`.
    async fn deals(
        &self,
        cx: &Ctx,
        company_keys: &[String],
        since: Timestamp,
    ) -> Result<DealFacts, PortError>;
}

/// A CRM person found by an email address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmailMatch {
    /// The person key, `P-n`.
    pub key: String,
    /// The name as the CRM shows it to the caller.
    pub name: String,
}

/// What the CRM answered for one address of an attendee file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EmailLookup {
    /// A person holds exactly this address.
    Found(EmailMatch),
    /// Nobody holds exactly this address (a person found only by a normalised match, such as
    /// `alex+event@` for `alex@`, is not a match).
    NotFound,
    /// The address belongs to an erased person.
    Erased,
    /// The CRM does not accept the value as an email address.
    Invalid,
}

/// Finds a CRM person by an exact email address (attendee import); it never creates one, and the
/// caller needs `dc:crm.pii` (checked by the service before any call).
#[async_trait]
pub trait PersonByEmail: Send + Sync {
    /// What the CRM knows of this address.
    ///
    /// # Errors
    /// [`PortError`] only when the CRM cannot answer; a refused address is
    /// [`EmailLookup::Invalid`].
    async fn find(&self, cx: &Ctx, email: &str) -> Result<EmailLookup, PortError>;

    /// [`find`](Self::find) inside one project: the campaign's (ADR-0112). The default ignores the
    /// project, for an adapter whose directory has none.
    ///
    /// # Errors
    /// As `find`.
    async fn find_in(
        &self,
        cx: &Ctx,
        email: &str,
        _project: Option<uuid::Uuid>,
    ) -> Result<EmailLookup, PortError> {
        self.find(cx, email).await
    }

    /// Whether this lookup answers without the CRM plugin: the attendee import then links people
    /// by exact email while the CRM is off. The default is `false` (the lookup needs the CRM).
    async fn serves(&self, _cx: &Ctx) -> bool {
        false
    }
}

/// An A/B test as the caller may read it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExperimentInfo {
    /// `AB-n`.
    pub key: String,
    /// The title.
    pub title: String,
    /// The status, such as `running`.
    pub status: String,
    /// The test's page.
    pub url: String,
}

/// One treatment of the primary metric against control.
#[derive(Debug, Clone, PartialEq)]
pub struct TreatmentFacts {
    /// The treatment variant.
    pub variant: String,
    /// Relative lift over control.
    pub lift: Option<f64>,
    /// Lower end of the 95% interval.
    pub ci_low: Option<f64>,
    /// Upper end of the 95% interval.
    pub ci_high: Option<f64>,
}

/// A result snapshot, reduced to what the lift needs.
#[derive(Debug, Clone, PartialEq)]
pub struct SnapshotFacts {
    /// Fit for a decision.
    pub decision_grade: bool,
    /// When it was computed.
    pub computed_at: Timestamp,
    /// The primary metric's name, when the snapshot compared it.
    pub primary_metric: Option<String>,
    /// The primary metric's treatments against control.
    pub treatments: Vec<TreatmentFacts>,
}

/// The results of an A/B test, reduced to what the lift needs.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ResultsFacts {
    /// The test has a primary metric.
    pub has_primary: bool,
    /// A sample ratio mismatch is open or was seen.
    pub srm: bool,
    /// The confidence level of the snapshots' intervals, `1 - alpha` of the experiment.
    pub level: f64,
    /// The snapshots of the current phase.
    pub snapshots: Vec<SnapshotFacts>,
}

/// The A/B module, read as the caller (`wrapt-ab-api`).
#[async_trait]
pub trait Experiments: Send + Sync {
    /// The test, or `None` when it does not exist or the caller cannot read it.
    async fn get(&self, cx: &Ctx, key: &str) -> Result<Option<ExperimentInfo>, PortError>;
    /// The test's results; `None` when it does not exist or the caller cannot read it.
    async fn results(&self, cx: &Ctx, key: &str) -> Result<Option<ResultsFacts>, PortError>;
}

/// See [`PersonByEmail`]: nobody is found.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoPersonByEmail;

#[async_trait]
impl PersonByEmail for NoPersonByEmail {
    async fn find(&self, _: &Ctx, _: &str) -> Result<EmailLookup, PortError> {
        Ok(EmailLookup::NotFound)
    }
}

/// See [`Experiments`]: no test exists.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoExperiments;

#[async_trait]
impl Experiments for NoExperiments {
    async fn get(&self, _: &Ctx, _: &str) -> Result<Option<ExperimentInfo>, PortError> {
        Ok(None)
    }
    async fn results(&self, _: &Ctx, _: &str) -> Result<Option<ResultsFacts>, PortError> {
        Ok(None)
    }
}

/// Whether a person was erased (CRM status or the privacy tombstone).
#[async_trait]
pub trait PersonErasure: Send + Sync {
    /// Whether the person was erased.
    async fn is_erased(&self, cx: &Ctx, person_key: &str) -> Result<bool, PortError>;
}

/// Whether a metric version can be attributed to a campaign (a person-level conversion).
#[async_trait]
pub trait MetricShape: Send + Sync {
    /// `Ok(())` when measurable, else the reason.
    async fn measurable(
        &self,
        cx: &Ctx,
        metric_key: &str,
        metric_version: Option<i32>,
    ) -> Result<Result<(), String>, PortError>;
}

/// The pre/post estimate of an annotation.
#[derive(Debug, Clone, PartialEq)]
pub struct ImpactFigures {
    /// The metric version the estimate used.
    pub metric_version: Option<i32>,
    /// Post minus pre.
    pub estimate: Option<f64>,
    /// Lower end of the interval.
    pub ci_low: Option<f64>,
    /// Upper end of the interval.
    pub ci_high: Option<f64>,
    /// The analytics status, `ok` when final or provisional.
    pub status: String,
    /// Flags such as `confounded`.
    pub flags: Vec<String>,
}

/// The impact of a launch annotation on the goal metric.
#[async_trait]
pub trait ImpactRead: Send + Sync {
    /// The estimate for the annotation and the goal's metric; `None` when there is none yet.
    async fn impact(
        &self,
        cx: &Ctx,
        annotation_id: Uuid,
        metric_key: &str,
    ) -> Result<Option<ImpactFigures>, PortError>;
}

/// Where tracked-link codes come from; production draws random ones, tests script them to force
/// a collision.
pub trait CodeSource: Send + Sync {
    /// The next candidate code.
    fn next(&self) -> String;
}

/// Random eight-character codes.
#[derive(Debug, Clone, Copy, Default)]
pub struct RandomCodes;

impl CodeSource for RandomCodes {
    fn next(&self) -> String {
        crate::utm::random_code()
    }
}

/// The production stand-ins until CM3a is wired: nothing is annotated, evaluated or read.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoAnnotations;

#[async_trait]
impl Annotations for NoAnnotations {
    async fn launched(&self, _: &Ctx, _: &str, _: &str, _: Timestamp) -> Result<(), PortError> {
        Ok(())
    }
    async fn launch_annotation(
        &self,
        _: &Ctx,
        _: &str,
        _: &str,
        _: Timestamp,
        _: Option<Timestamp>,
        _: Uuid,
    ) -> Result<Uuid, PortError> {
        Err(PortError)
    }
    async fn retitle(&self, _: &Ctx, _: Uuid) -> Result<(), PortError> {
        Ok(())
    }
}

/// See [`GoalEvaluator`]: every goal is unmeasured.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoEvaluator;

#[async_trait]
impl GoalEvaluator for NoEvaluator {
    async fn evaluate(&self, _: &Ctx, _: &GoalInput) -> Result<GoalValue, PortError> {
        Ok(GoalValue {
            unmeasured_reason: Some("not_wired".to_owned()),
            ..GoalValue::default()
        })
    }
    async fn metric_rate(
        &self,
        _: &Ctx,
        _: &str,
        _: i32,
        _: Timestamp,
        _: Timestamp,
    ) -> Result<Option<f64>, PortError> {
        Ok(None)
    }
}

/// See [`TouchReader`]: nobody was touched.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoTouches;

#[async_trait]
impl TouchReader for NoTouches {
    async fn persons_touched(
        &self,
        _: &Ctx,
        _: &GoalInput,
    ) -> Result<Vec<TouchedPerson>, PortError> {
        Ok(Vec::new())
    }
}

/// See [`FunnelSource`]: nothing is known.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoFunnel;

#[async_trait]
impl FunnelSource for NoFunnel {
    async fn sessions(
        &self,
        _: &Ctx,
        _: &str,
        _: Timestamp,
        _: Timestamp,
    ) -> Result<SessionCounts, PortError> {
        Err(PortError)
    }
    async fn deals(&self, _: &Ctx, _: &[String], _: Timestamp) -> Result<DealFacts, PortError> {
        Err(PortError)
    }
}

/// See [`PersonErasure`]: nobody is erased.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoErasure;

#[async_trait]
impl PersonErasure for NoErasure {
    async fn is_erased(&self, _: &Ctx, _: &str) -> Result<bool, PortError> {
        Ok(false)
    }
}

/// See [`MetricShape`]: every metric is accepted.
#[derive(Debug, Clone, Copy, Default)]
pub struct AnyShape;

#[async_trait]
impl MetricShape for AnyShape {
    async fn measurable(
        &self,
        _: &Ctx,
        _: &str,
        _: Option<i32>,
    ) -> Result<Result<(), String>, PortError> {
        Ok(Ok(()))
    }
}

/// See [`ImpactRead`]: no estimate.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoImpact;

#[async_trait]
impl ImpactRead for NoImpact {
    async fn impact(&self, _: &Ctx, _: Uuid, _: &str) -> Result<Option<ImpactFigures>, PortError> {
        Ok(None)
    }
}

/// Why creating a person through [`PartnerPeople::ensure_person`] failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PeopleError {
    /// The CRM refused the input (an invalid or erased address).
    #[error("the person was refused")]
    Invalid,
    /// The caller may not see or write contact details.
    #[error("not allowed")]
    Forbidden,
    /// The CRM failed.
    #[error("the people directory failed")]
    Unavailable,
}

/// A person to find or create for a partner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnsurePartnerPerson {
    /// The full name.
    pub full_name: String,
    /// The email.
    pub email: Option<String>,
    /// The LinkedIn address.
    pub linkedin_url: Option<String>,
    /// Makes a retry return the same person.
    pub request_key: Option<String>,
    /// The project the person is found or created in: the campaign's (ADR-0112). `None` is the
    /// caller's only project, the Default project while isolation is off.
    pub project: Option<uuid::Uuid>,
}

/// A CRM person as Campaigns needs it: the canonical key (a merged person resolves to the
/// survivor) and the name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersonInfo {
    /// `P-n`.
    pub key: String,
    /// The display name.
    pub name: String,
    /// The person was erased (ADR-0019): never attach or return it.
    pub erased: bool,
}

/// People and companies behind partners (CRM `-api`): the production adapter calls
/// `CrmService`, fetching names with bounded concurrency (8).
#[async_trait]
pub trait PartnerPeople: Send + Sync {
    /// The person the caller can read, by canonical key; `None` when there is none.
    async fn person(&self, cx: &Ctx, key: &str) -> Result<Option<PersonInfo>, PortError>;
    /// Whether a new person (with an address) can be created while the CRM is not enabled: the
    /// Directory serves and the caller may write (release R2, ADR-0126 section 5). Default: no.
    async fn creates_without_crm(&self, _cx: &Ctx) -> bool {
        false
    }
    /// Finds or creates a person.
    async fn ensure_person(
        &self,
        cx: &Ctx,
        input: EnsurePartnerPerson,
    ) -> Result<PersonInfo, PeopleError>;
    /// Names by key; a key the caller cannot read is missing from the answer.
    async fn person_names(
        &self,
        cx: &Ctx,
        keys: &[String],
    ) -> Result<std::collections::BTreeMap<String, String>, PortError>;
    /// Company names by key.
    async fn company_names(
        &self,
        cx: &Ctx,
        keys: &[String],
    ) -> Result<std::collections::BTreeMap<String, String>, PortError>;
}

/// What a tracked link brought.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LinkTrafficCount {
    /// Sessions.
    pub visits: i64,
    /// The instant the count is complete to.
    pub data_through: Timestamp,
}

/// Visits per tracked-link code (CM3a's `funnel.per_link`); a no-op answers nothing.
#[async_trait]
pub trait LinkTraffic: Send + Sync {
    /// Counts by code for the campaign with this slug; a code without data is absent.
    async fn for_codes(
        &self,
        cx: &Ctx,
        campaign_slug: &str,
        codes: &[String],
    ) -> Result<std::collections::BTreeMap<String, LinkTrafficCount>, PortError>;
}

/// The production stand-in until CM3a wires Web Analytics: no traffic is known.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoTraffic;

#[async_trait]
impl LinkTraffic for NoTraffic {
    async fn for_codes(
        &self,
        _: &Ctx,
        _: &str,
        _: &[String],
    ) -> Result<std::collections::BTreeMap<String, LinkTrafficCount>, PortError> {
        Ok(std::collections::BTreeMap::new())
    }
}

/// A page of product feedback to create.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeedbackPage {
    /// The space, as `find_space` returned it.
    pub space: String,
    /// The deterministic title (see `Service::feedback_to_product`).
    pub title: String,
    /// The Markdown body: the quote, the source and the partner as `P-n`, never a name.
    pub markdown: String,
    /// The campaign key the page is attached to.
    pub attach_to: String,
    /// Makes a retry by the same caller return the same page.
    pub idempotency_key: String,
}

/// A page attached to a campaign.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachedPage {
    /// `N-n`.
    pub key: String,
    /// The title.
    pub title: String,
}

/// Where product feedback goes (Notes `-api`): the production adapter calls `NotesService`.
#[async_trait]
pub trait FeedbackNotes: Send + Sync {
    /// The space for product feedback as the caller can see it: the configured id when it is
    /// listed, else the one named `Product feedback`; `None` when there is none.
    async fn find_space(
        &self,
        cx: &Ctx,
        configured: Option<&str>,
    ) -> Result<Option<String>, PortError>;
    /// The pages attached to `reference` that the caller can read.
    async fn attached(&self, cx: &Ctx, reference: &str) -> Result<Vec<AttachedPage>, PortError>;
    /// Creates the page and returns its key.
    async fn create_page(&self, cx: &Ctx, page: FeedbackPage) -> Result<String, PortError>;
}

/// The stand-in where Notes is not wired: there is no space.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoFeedbackNotes;

#[async_trait]
impl FeedbackNotes for NoFeedbackNotes {
    async fn find_space(&self, _: &Ctx, _: Option<&str>) -> Result<Option<String>, PortError> {
        Ok(None)
    }
    async fn attached(&self, _: &Ctx, _: &str) -> Result<Vec<AttachedPage>, PortError> {
        Ok(Vec::new())
    }
    async fn create_page(&self, _: &Ctx, _: FeedbackPage) -> Result<String, PortError> {
        Err(PortError)
    }
}

/// Fakes for tests and for composition where a real adapter is not wired.
pub mod testing {
    use std::collections::{BTreeMap, BTreeSet};
    use std::sync::Mutex;

    use std::sync::atomic::{AtomicBool, Ordering};

    use super::{
        Annotations, ConversionFigures, Ctx, DealFacts, EnsurePartnerPerson, FunnelSource,
        GoalEvaluator, GoalInput, GoalValue, ImpactFigures, ImpactRead, KeyDirectory, LinkTraffic,
        LinkTrafficCount, MetricCatalog, MetricInfo, MetricShape, PartnerPeople, PeopleError,
        PersonErasure, PersonInfo, PortError, RevenueState, SessionCounts, Timestamp, TouchReader,
        TouchedPerson, Uuid, async_trait,
    };
    use super::{AttachedPage, FeedbackNotes, FeedbackPage};

    fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
        m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// A catalog of fixed metrics; `set` changes a metric's version.
    #[derive(Debug, Default)]
    pub struct FakeCatalog {
        metrics: Mutex<BTreeMap<String, MetricInfo>>,
    }

    impl FakeCatalog {
        /// A catalog with `MET-1` ("Qualified leads", version 1) and `MET-2` ("Signups").
        #[must_use]
        pub fn standard() -> Self {
            let c = Self::default();
            c.set("MET-1", "Qualified leads", 1);
            c.set("MET-2", "Signups", 3);
            c
        }

        /// Takes a metric out of the catalog.
        pub fn remove(&self, key: &str) {
            self.metrics
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(key);
        }

        /// Adds or replaces a metric.
        pub fn set(&self, key: &str, name: &str, version: i32) {
            self.metrics
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(
                    key.to_owned(),
                    MetricInfo {
                        key: key.to_owned(),
                        name: name.to_owned(),
                        version,
                    },
                );
        }
    }

    #[async_trait]
    impl MetricCatalog for FakeCatalog {
        async fn metric(&self, _: &Ctx, key: &str) -> Result<Option<MetricInfo>, PortError> {
            Ok(self
                .metrics
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(key)
                .cloned())
        }
    }

    /// A directory of fixed person and company keys.
    #[derive(Debug, Default)]
    pub struct FakeKeys {
        people: Mutex<BTreeSet<String>>,
        companies: Mutex<BTreeSet<String>>,
        redirects: Mutex<BTreeMap<String, String>>,
        briefs: Mutex<BTreeMap<String, super::PersonBrief>>,
    }

    impl FakeKeys {
        /// Adds a person key.
        pub fn person(&self, key: &str) {
            self.people
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(key.to_owned());
        }
        /// Records that `loser` was merged into `winner`.
        pub fn redirect(&self, loser: &str, winner: &str) {
            lock(&self.redirects).insert(loser.to_owned(), winner.to_owned());
        }
        /// Gives a person a name (and a company) as the CRM shows them.
        pub fn brief(&self, key: &str, name: &str, company: Option<(&str, &str)>) {
            lock(&self.briefs).insert(
                key.to_owned(),
                super::PersonBrief {
                    name: name.to_owned(),
                    company: company.map(|(k, n)| (k.to_owned(), n.to_owned())),
                },
            );
        }
        /// Adds a company key.
        pub fn company(&self, key: &str) {
            self.companies
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(key.to_owned());
        }
    }

    #[async_trait]
    impl KeyDirectory for FakeKeys {
        async fn person_exists(&self, _: &Ctx, key: &str) -> Result<bool, PortError> {
            Ok(self
                .people
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .contains(key))
        }
        async fn company_exists(&self, _: &Ctx, key: &str) -> Result<bool, PortError> {
            Ok(self
                .companies
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .contains(key))
        }
        async fn canonical_person(&self, _: &Ctx, key: &str) -> Result<Option<String>, PortError> {
            let mut now = key.to_owned();
            for _ in 0..10 {
                let next = lock(&self.redirects).get(&now).cloned();
                match next {
                    Some(n) => now = n,
                    None => break,
                }
            }
            Ok(lock(&self.people).contains(&now).then_some(now))
        }
        async fn person_brief(
            &self,
            _: &Ctx,
            key: &str,
        ) -> Result<Option<super::PersonBrief>, PortError> {
            Ok(lock(&self.briefs).get(key).cloned())
        }
    }

    /// Records launch annotations and hands out one id per campaign key (insert-if-absent).
    #[derive(Debug, Default)]
    pub struct FakeAnnotations {
        /// `(campaign key, name)` of every launch.
        pub launched: Mutex<Vec<(String, String)>>,
        /// The annotation id per campaign key.
        pub ids: Mutex<BTreeMap<String, Uuid>>,
        /// `(campaign key, source entity id)` of every `launch_annotation` call.
        pub launch_calls: Mutex<Vec<(String, Uuid)>>,
        /// The `ends_at` of every `launch_annotation` call.
        pub ends: Mutex<Vec<Option<Timestamp>>>,
        /// Source entities retitled.
        pub retitled: Mutex<Vec<Uuid>>,
        /// Makes `launch_annotation` fail.
        pub fail: AtomicBool,
    }

    #[async_trait]
    impl Annotations for FakeAnnotations {
        async fn launched(
            &self,
            _: &Ctx,
            key: &str,
            name: &str,
            _: Timestamp,
        ) -> Result<(), PortError> {
            lock(&self.launched).push((key.to_owned(), name.to_owned()));
            Ok(())
        }

        async fn launch_annotation(
            &self,
            _: &Ctx,
            key: &str,
            _: &str,
            _: Timestamp,
            ends_at: Option<Timestamp>,
            source_entity_id: Uuid,
        ) -> Result<Uuid, PortError> {
            if self.fail.load(Ordering::SeqCst) {
                return Err(PortError);
            }
            lock(&self.ends).push(ends_at);
            lock(&self.launch_calls).push((key.to_owned(), source_entity_id));
            Ok(*lock(&self.ids)
                .entry(key.to_owned())
                .or_insert_with(Uuid::now_v7))
        }

        async fn retitle(&self, _: &Ctx, source_entity_id: Uuid) -> Result<(), PortError> {
            lock(&self.retitled).push(source_entity_id);
            Ok(())
        }
    }

    /// Hands out the scripted codes first, then random ones.
    #[derive(Debug, Default)]
    pub struct ScriptedCodes(Mutex<std::collections::VecDeque<String>>);

    impl ScriptedCodes {
        /// Codes to hand out, in order.
        #[must_use]
        pub fn new(codes: &[&str]) -> Self {
            Self(Mutex::new(codes.iter().map(|c| (*c).to_owned()).collect()))
        }

        /// Queues one more code.
        pub fn push(&self, code: &str) {
            self.0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push_back(code.to_owned());
        }
    }

    impl super::CodeSource for ScriptedCodes {
        fn next(&self) -> String {
            self.0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .pop_front()
                .unwrap_or_else(crate::utm::random_code)
        }
    }

    type RateFn = Box<dyn Fn(&str, i32, Timestamp, Timestamp) -> Option<f64> + Send + Sync>;

    /// Answers scripted values and records the inputs it was asked about.
    #[derive(Default)]
    pub struct FakeEvaluator {
        value: Mutex<Option<f64>>,
        data_through: Mutex<Option<Timestamp>>,
        unmeasured: Mutex<Option<String>>,
        conversions: Mutex<Option<ConversionFigures>>,
        rate: Mutex<Option<RateFn>>,
        /// Every goal evaluated.
        pub calls: Mutex<Vec<GoalInput>>,
        /// Makes every call fail.
        pub fail: AtomicBool,
    }

    impl std::fmt::Debug for FakeEvaluator {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("FakeEvaluator").finish_non_exhaustive()
        }
    }

    impl FakeEvaluator {
        /// Always answers `value` (`None` is "no data yet", not unmeasured).
        #[must_use]
        pub fn new(value: Option<f64>) -> Self {
            let e = Self::default();
            e.set(value);
            e
        }
        /// Changes the answer.
        pub fn set(&self, value: Option<f64>) {
            *lock(&self.value) = value;
        }
        /// Sets the reported freshness.
        pub fn set_data_through(&self, at: Option<Timestamp>) {
            *lock(&self.data_through) = at;
        }
        /// Makes every goal unmeasured with this reason.
        pub fn set_unmeasured(&self, reason: Option<&str>) {
            *lock(&self.unmeasured) = reason.map(str::to_owned);
        }
        /// Sets the conversion figures behind the coverage.
        pub fn set_conversions(&self, figures: Option<ConversionFigures>) {
            *lock(&self.conversions) = figures;
        }
        /// Scripts the per-day rate of a metric by key, version and range.
        pub fn set_rate(
            &self,
            f: impl Fn(&str, i32, Timestamp, Timestamp) -> Option<f64> + Send + Sync + 'static,
        ) {
            *lock(&self.rate) = Some(Box::new(f));
        }
    }

    #[async_trait]
    impl GoalEvaluator for FakeEvaluator {
        async fn evaluate(&self, _: &Ctx, goal: &GoalInput) -> Result<GoalValue, PortError> {
            if self.fail.load(Ordering::SeqCst) {
                return Err(PortError);
            }
            lock(&self.calls).push(goal.clone());
            let unmeasured = lock(&self.unmeasured).clone();
            Ok(GoalValue {
                value: if unmeasured.is_some() {
                    None
                } else {
                    *lock(&self.value)
                },
                data_through: *lock(&self.data_through),
                unmeasured_reason: unmeasured,
                conversions: *lock(&self.conversions),
            })
        }

        async fn metric_rate(
            &self,
            _: &Ctx,
            key: &str,
            version: i32,
            from: Timestamp,
            to: Timestamp,
        ) -> Result<Option<f64>, PortError> {
            if self.fail.load(Ordering::SeqCst) {
                return Err(PortError);
            }
            Ok(lock(&self.rate)
                .as_ref()
                .and_then(|f| f(key, version, from, to)))
        }
    }

    /// Answers a scripted list of touched persons.
    #[derive(Debug, Default)]
    pub struct FakeTouches {
        /// What `persons_touched` returns.
        pub people: Mutex<Vec<TouchedPerson>>,
        /// Makes every call fail.
        pub fail: AtomicBool,
    }

    #[async_trait]
    impl TouchReader for FakeTouches {
        async fn persons_touched(
            &self,
            _: &Ctx,
            _: &GoalInput,
        ) -> Result<Vec<TouchedPerson>, PortError> {
            if self.fail.load(Ordering::SeqCst) {
                return Err(PortError);
            }
            Ok(lock(&self.people).clone())
        }
    }

    /// Answers scripted sessions and deals.
    #[derive(Debug)]
    pub struct FakeFunnel {
        /// The sessions.
        pub sessions: Mutex<SessionCounts>,
        /// The deals.
        pub deals: Mutex<DealFacts>,
        /// Makes every call fail.
        pub fail: AtomicBool,
        /// The `(from, to)` of every `sessions` call.
        pub session_calls: Mutex<Vec<(Timestamp, Timestamp)>>,
        /// The companies of every `deals` call.
        pub deal_calls: Mutex<Vec<Vec<String>>>,
    }

    impl Default for FakeFunnel {
        fn default() -> Self {
            Self {
                sessions: Mutex::new(SessionCounts::default()),
                deals: Mutex::new(DealFacts {
                    qualified: 0,
                    pipeline: Vec::new(),
                    won: 0,
                    revenue: RevenueState::Absent,
                }),
                fail: AtomicBool::new(false),
                session_calls: Mutex::new(Vec::new()),
                deal_calls: Mutex::new(Vec::new()),
            }
        }
    }

    #[async_trait]
    impl FunnelSource for FakeFunnel {
        async fn sessions(
            &self,
            _: &Ctx,
            _: &str,
            from: Timestamp,
            to: Timestamp,
        ) -> Result<SessionCounts, PortError> {
            if self.fail.load(Ordering::SeqCst) {
                return Err(PortError);
            }
            lock(&self.session_calls).push((from, to));
            Ok(lock(&self.sessions).clone())
        }

        async fn deals(
            &self,
            _: &Ctx,
            companies: &[String],
            _: Timestamp,
        ) -> Result<DealFacts, PortError> {
            lock(&self.deal_calls).push(companies.to_vec());
            if self.fail.load(Ordering::SeqCst) {
                return Err(PortError);
            }
            Ok(lock(&self.deals).clone())
        }
    }

    /// People by email address, as a CRM directory would hold them.
    #[derive(Debug, Default)]
    pub struct FakePersonByEmail(pub Mutex<BTreeMap<String, (String, String)>>);

    impl FakePersonByEmail {
        /// Adds a person: the address (lowercase) finds `key` named `name`.
        pub fn add(&self, email: &str, key: &str, name: &str) {
            lock(&self.0).insert(email.to_lowercase(), (key.to_owned(), name.to_owned()));
        }
    }

    #[async_trait]
    impl super::PersonByEmail for FakePersonByEmail {
        async fn find(&self, _: &Ctx, email: &str) -> Result<super::EmailLookup, PortError> {
            Ok(lock(&self.0).get(&email.to_lowercase()).map_or(
                super::EmailLookup::NotFound,
                |(key, name)| {
                    super::EmailLookup::Found(super::EmailMatch {
                        key: key.clone(),
                        name: name.clone(),
                    })
                },
            ))
        }
    }

    /// A set of A/B tests with scripted results; a test can be hidden from the caller.
    #[derive(Debug, Default)]
    pub struct FakeExperiments {
        /// The tests by key.
        pub tests: Mutex<BTreeMap<String, super::ExperimentInfo>>,
        /// The results by key.
        pub results: Mutex<BTreeMap<String, super::ResultsFacts>>,
        /// Makes every call fail.
        pub fail: AtomicBool,
    }

    impl FakeExperiments {
        /// Adds a readable test.
        pub fn add(&self, key: &str, title: &str, status: &str) {
            lock(&self.tests).insert(
                key.to_owned(),
                super::ExperimentInfo {
                    key: key.to_owned(),
                    title: title.to_owned(),
                    status: status.to_owned(),
                    url: format!("/ab/{key}"),
                },
            );
        }
        /// Hides a test from the caller (unreadable).
        pub fn hide(&self, key: &str) {
            lock(&self.tests).remove(key);
        }
        /// Sets a test's results.
        pub fn set_results(&self, key: &str, results: super::ResultsFacts) {
            lock(&self.results).insert(key.to_owned(), results);
        }
    }

    #[async_trait]
    impl super::Experiments for FakeExperiments {
        async fn get(
            &self,
            _: &Ctx,
            key: &str,
        ) -> Result<Option<super::ExperimentInfo>, PortError> {
            if self.fail.load(Ordering::Relaxed) {
                return Err(PortError);
            }
            Ok(lock(&self.tests).get(key).cloned())
        }
        async fn results(
            &self,
            _: &Ctx,
            key: &str,
        ) -> Result<Option<super::ResultsFacts>, PortError> {
            if self.fail.load(Ordering::Relaxed) {
                return Err(PortError);
            }
            if !lock(&self.tests).contains_key(key) {
                return Ok(None);
            }
            Ok(Some(lock(&self.results).get(key).cloned().unwrap_or(
                super::ResultsFacts {
                    has_primary: true,
                    ..super::ResultsFacts::default()
                },
            )))
        }
    }

    /// A set of erased person keys.
    #[derive(Debug, Default)]
    pub struct FakeErasure(pub Mutex<BTreeSet<String>>);

    impl FakeErasure {
        /// Marks a person erased.
        pub fn erase(&self, key: &str) {
            lock(&self.0).insert(key.to_owned());
        }
    }

    #[async_trait]
    impl PersonErasure for FakeErasure {
        async fn is_erased(&self, _: &Ctx, person_key: &str) -> Result<bool, PortError> {
            Ok(lock(&self.0).contains(person_key))
        }
    }

    /// Accepts every metric except the keys marked unmeasurable.
    #[derive(Debug, Default)]
    pub struct FakeShape(pub Mutex<BTreeMap<String, String>>);

    impl FakeShape {
        /// Rejects a metric with a reason.
        pub fn reject(&self, key: &str, reason: &str) {
            lock(&self.0).insert(key.to_owned(), reason.to_owned());
        }
    }

    #[async_trait]
    impl MetricShape for FakeShape {
        async fn measurable(
            &self,
            _: &Ctx,
            key: &str,
            _: Option<i32>,
        ) -> Result<Result<(), String>, PortError> {
            Ok(lock(&self.0).get(key).map_or(Ok(()), |r| Err(r.clone())))
        }
    }

    /// Answers one scripted estimate.
    #[derive(Debug, Default)]
    pub struct FakeImpact(pub Mutex<Option<ImpactFigures>>);

    #[async_trait]
    impl ImpactRead for FakeImpact {
        async fn impact(
            &self,
            _: &Ctx,
            _: Uuid,
            _: &str,
        ) -> Result<Option<ImpactFigures>, PortError> {
            Ok(lock(&self.0).clone())
        }
    }
    #[derive(Debug, Default)]
    struct PeopleState {
        people: BTreeMap<String, String>,
        emails: BTreeMap<String, String>,
        merged: BTreeMap<String, String>,
        requests: BTreeMap<String, String>,
        refused_emails: BTreeSet<String>,
        erased: BTreeSet<String>,
        next: u32,
        fail: bool,
    }

    /// A people directory in memory: persons by key, emails, merges and `request_key` replays.
    #[derive(Debug, Default)]
    pub struct FakePeople(Mutex<PeopleState>);

    impl FakePeople {
        fn state(&self) -> std::sync::MutexGuard<'_, PeopleState> {
            self.0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        }

        /// Adds a person.
        pub fn person(&self, key: &str, name: &str) {
            self.state().people.insert(key.to_owned(), name.to_owned());
        }

        /// Marks the person erased, as the CRM's erase does.
        pub fn erase(&self, key: &str) {
            self.state().erased.insert(key.to_owned());
        }

        /// Makes `loser` resolve to `survivor`.
        pub fn merge(&self, loser: &str, survivor: &str) {
            self.state()
                .merged
                .insert(loser.to_owned(), survivor.to_owned());
        }

        /// Refuses the email, as the CRM does for an erased address.
        pub fn refuse_email(&self, email: &str) {
            self.state().refused_emails.insert(email.to_lowercase());
        }

        /// Makes every call fail.
        pub fn fail(&self, on: bool) {
            self.state().fail = on;
        }

        /// How many persons `ensure_person` created.
        #[must_use]
        pub fn created(&self) -> u32 {
            self.state().next
        }
    }

    #[async_trait]
    impl PartnerPeople for FakePeople {
        async fn person(&self, _: &Ctx, key: &str) -> Result<Option<PersonInfo>, PortError> {
            let s = self.state();
            if s.fail {
                return Err(PortError);
            }
            let mut key = key.to_owned();
            while let Some(next) = s.merged.get(&key) {
                key.clone_from(next);
            }
            Ok(s.people.get(&key).map(|name| PersonInfo {
                key: key.clone(),
                name: name.clone(),
                erased: s.erased.contains(&key),
            }))
        }

        async fn ensure_person(
            &self,
            _: &Ctx,
            input: EnsurePartnerPerson,
        ) -> Result<PersonInfo, PeopleError> {
            let mut s = self.state();
            if s.fail {
                return Err(PeopleError::Unavailable);
            }
            let email = input.email.as_ref().map(|e| e.trim().to_lowercase());
            if let Some(e) = &email
                && s.refused_emails.contains(e)
            {
                return Err(PeopleError::Invalid);
            }
            let known = input
                .request_key
                .as_ref()
                .and_then(|k| s.requests.get(k))
                .or_else(|| email.as_ref().and_then(|e| s.emails.get(e)))
                .cloned();
            if let Some(mut key) = known {
                while let Some(next) = s.merged.get(&key) {
                    key.clone_from(next);
                }
                let name = s.people.get(&key).cloned().unwrap_or_default();
                let erased = s.erased.contains(&key);
                return Ok(PersonInfo { key, name, erased });
            }
            s.next += 1;
            let key = format!("P-{}", 900 + s.next);
            s.people.insert(key.clone(), input.full_name.clone());
            if let Some(e) = email {
                s.emails.insert(e, key.clone());
            }
            if let Some(k) = input.request_key {
                s.requests.insert(k, key.clone());
            }
            Ok(PersonInfo {
                key,
                name: input.full_name,
                erased: false,
            })
        }

        async fn person_names(
            &self,
            _: &Ctx,
            keys: &[String],
        ) -> Result<BTreeMap<String, String>, PortError> {
            let s = self.state();
            if s.fail {
                return Err(PortError);
            }
            Ok(keys
                .iter()
                .filter_map(|k| s.people.get(k).map(|n| (k.clone(), n.clone())))
                .collect())
        }

        async fn company_names(
            &self,
            _: &Ctx,
            keys: &[String],
        ) -> Result<BTreeMap<String, String>, PortError> {
            Ok(keys
                .iter()
                .map(|k| (k.clone(), format!("Company {k}")))
                .collect())
        }
    }

    /// Scripted visit counts per code.
    #[derive(Debug, Default)]
    pub struct FakeTraffic(Mutex<BTreeMap<String, LinkTrafficCount>>);

    impl FakeTraffic {
        /// Sets the count of a code.
        pub fn set(&self, code: &str, visits: i64, data_through: Timestamp) {
            self.0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(
                    code.to_owned(),
                    LinkTrafficCount {
                        visits,
                        data_through,
                    },
                );
        }
    }

    #[async_trait]
    impl LinkTraffic for FakeTraffic {
        async fn for_codes(
            &self,
            _: &Ctx,
            _: &str,
            codes: &[String],
        ) -> Result<BTreeMap<String, LinkTrafficCount>, PortError> {
            let s = self
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            Ok(codes
                .iter()
                .filter_map(|c| s.get(c).map(|v| (c.clone(), *v)))
                .collect())
        }
    }

    #[derive(Debug, Default)]
    struct NotesState {
        spaces: Vec<(String, String)>,
        pages: Vec<(String, FeedbackPage)>,
        by_key: BTreeMap<String, String>,
        fail: bool,
    }

    /// A Notes stand-in: named spaces, pages with their attachments, and a failure switch.
    #[derive(Debug, Default)]
    pub struct FakeNotes(Mutex<NotesState>);

    impl FakeNotes {
        fn state(&self) -> std::sync::MutexGuard<'_, NotesState> {
            self.0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        }

        /// Adds a space.
        pub fn space(&self, id: &str, name: &str) {
            self.state().spaces.push((id.to_owned(), name.to_owned()));
        }

        /// Makes every call fail.
        pub fn fail(&self, on: bool) {
            self.state().fail = on;
        }

        /// The pages created, with their keys, oldest first.
        #[must_use]
        pub fn pages(&self) -> Vec<(String, FeedbackPage)> {
            self.state().pages.clone()
        }
    }

    #[async_trait]
    impl FeedbackNotes for FakeNotes {
        async fn find_space(
            &self,
            _: &Ctx,
            configured: Option<&str>,
        ) -> Result<Option<String>, PortError> {
            let s = self.state();
            if s.fail {
                return Err(PortError);
            }
            if let Some(id) = configured {
                return Ok(s
                    .spaces
                    .iter()
                    .find(|(i, _)| i == id)
                    .map(|(i, _)| i.clone()));
            }
            Ok(s.spaces
                .iter()
                .find(|(_, n)| n.eq_ignore_ascii_case("Product feedback"))
                .map(|(i, _)| i.clone()))
        }

        async fn attached(&self, _: &Ctx, reference: &str) -> Result<Vec<AttachedPage>, PortError> {
            let s = self.state();
            if s.fail {
                return Err(PortError);
            }
            Ok(s.pages
                .iter()
                .filter(|(_, p)| p.attach_to == reference)
                .map(|(k, p)| AttachedPage {
                    key: k.clone(),
                    title: p.title.clone(),
                })
                .collect())
        }

        async fn create_page(&self, _: &Ctx, page: FeedbackPage) -> Result<String, PortError> {
            let mut s = self.state();
            if s.fail {
                return Err(PortError);
            }
            if let Some(key) = s.by_key.get(&page.idempotency_key) {
                return Ok(key.clone());
            }
            let key = format!("N-{}", s.pages.len() + 1);
            s.by_key.insert(page.idempotency_key.clone(), key.clone());
            s.pages.push((key.clone(), page));
            Ok(key)
        }
    }
}

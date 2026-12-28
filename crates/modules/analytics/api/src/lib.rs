//! The analytics contract (ADR-0060, ADR-0061, ADR-0062): DTOs, errors and service traits that
//! other crates (the ingestion edge, the SPA's client generator, other modules) use without
//! pulling in the database or the HTTP stack (ADR-0002). DT3a adds the property, snapshot and
//! watermark types; this crate starts with the module id and the error type.
#![warn(missing_docs)]

mod accounts;
mod attribution;
mod campaign_touch;
mod catalog;
mod catalog_reads;
mod company_activity;
mod crm_dimensions;
mod derived;
mod directory;
mod error;
pub mod events;
mod experiment;
pub mod free_mail;
mod health;
pub mod identity;
mod metric;
mod people;
mod property;
mod qmodel;
mod query;
mod registry;
mod session_rules;
mod snapshot;

use wrapt_core::refs::Prefix;

pub use accounts::{
    ACCOUNTS_MAX, AccountCard, AccountDirectory, AccountRevenue, AccountUsage, UsagePublished,
    UsagePublisher,
};
pub use attribution::{
    ANNOTATION_NAMESPACE, Annotation, AnnotationKind, AnnotationList, AnnotationOrder,
    AnnotationOrigin, AnnotationScope, AnnotationService, AnnotationSource, AutoAnnotation,
    Confounder, ImpactQuery, ImpactReadout, ImpactResponse, ImpactService, ImpactStatus,
    ImpactWindow, ListAnnotations, MAX_SCOPE_ENTRIES, NewAnnotation, RESTRICTED_LABEL,
    RestrictedChange,
};
pub use campaign_touch::{CampaignTouchReader, GoalConversion, TouchedPerson};
pub use catalog::{
    CatalogEvent, CatalogService, CertificationRecord, CreateMetric, Dimension, DimensionList,
    ListMetrics, MetricList, MetricStatus, MetricSummary, MetricUsage, MetricUsages,
    MetricVersionView, MetricView, MetricWarning, NewMetricVersion, SeenEvent, UpdateMetric,
};
pub use catalog_reads::CatalogReads;
pub use company_activity::{
    COMPANIES_PAGE_DEFAULT, COMPANIES_PAGE_MAX, CompaniesPage, CompaniesPageResult,
    CompaniesRequest, CompanyActivity, CompanyActivityRow, CompanySel, CompanySource, DayZone,
    JOURNEY_DEFAULT_DAYS, JOURNEY_EVENTS_MAX, JOURNEY_SESSIONS_MAX, JourneyEvent, JourneyPage,
    JourneyRequest, JourneySession, JourneyTarget, PATHS_MAX, PEOPLE_IDS_MAX, PageViews,
    PathPattern, RANGE_MAX_DAYS, TOP_PAGES_MAX,
};
pub use crm_dimensions::CrmDimensionsPurge;
pub use derived::DerivedDataPurge;
pub use directory::PropertyDirectory;
pub use error::AnalyticsError;
pub use events::{
    ACCOUNT_USAGE_SUMMARIZED, ANNOTATION_CREATED, AccountUsageSummarizedV1, AnnotationCreatedV1,
    EVENT_DEFINITION_CREATED, EVENT_DEFINITION_DEPRECATED, EVENT_DEFINITION_UPDATED,
    EventDefinitionCreatedV1, EventDefinitionDeprecatedV1, EventDefinitionUpdatedV1,
    IMPACT_COMPUTED, ImpactComputedV1, MetricCertifiedV1, MetricCreatedV1, MetricDeprecatedV1,
    MetricVersionedV1, TRACKING_HEALTH_DEGRADED, TrackingHealthDegradedV1,
};
pub use experiment::{
    ARM_SUM_FIELDS, ArmDayCount, ArmSums, ArmUnits, Cap, CompiledUnitValues, Covariate,
    Diagnostics, EvaluateRequest, EvaluateResult, ExposureSource, ExposureWindow, MetricEvaluation,
    MetricRef, SqlParam, SqlValue, UNIT_VALUE_COLUMNS, UnitType,
};
pub use health::{
    HEALTH_HOURS_DEFAULT, HEALTH_HOURS_MAX, HEALTH_HOURS_MIN, HealthKind, IngestHealth,
    LATE_AFTER_SECS, ReasonCount, SDK_VERSIONS_MAX, SdkVersionCount,
};
pub use identity::{
    ExpandedSubject, IdentityService, SubjectIdentifiers, canonical_email, email_hmac,
};
pub use metric::{
    Direction, DurationError, EventRef, EventReference, EventSelector, ExperimentSpec, FactView,
    Filter, FilterOp, Grain, MAX_DURATION_DAYS, Measure, MeasureKind, MetricFormat, MetricSource,
    MetricSpec, MetricType, MetricUnit, Outcome, Population, RevenueFact, SpecDuration, Window,
    WindowFrom,
};
pub use people::{
    ArrivedPerson, EarlierPage, EarlierPersons, IDENTIFICATIONS_MAX, Identification, IdentifiedVia,
    KeptAddress, KnownPersons, PersonCard, PersonDirectory, Touch,
};
pub use property::{
    BrowserKeyInfo, ConsentMode, ConsentPolicy, CreateProperty, CreateWriteKey, CreatedProperty,
    HostEntry, NewWriteKey, ProjectRef, Property, PropertyKind, PropertyList, SetConsentPolicy,
    UpdateProperty, WriteKeyInfo,
};
pub use qmodel::{
    AdHocQuery, AdHocResult, AttributionDimension, AttributionModel, AttributionQuery,
    AttributionRow, BreakdownQuery, BreakdownRow, CohortRow, Compare, DefinitionChange, Dropoff,
    DropoffRequest, DropoffUnit, FunnelOrder, FunnelQuery, FunnelResult, FunnelStep,
    FunnelStepResult, FunnelUnit, LiveEvent, LiveQuery, MetricQueryRequest, MetricQueryResponse,
    Point, QueryMeta, RetentionMode, RetentionPeriod, RetentionQuery, RetentionUnit, ReturnEvent,
    Series, SeriesDef, SeriesMeasure, SessionsQuery, SessionsRow, TimeRange, TrendGrain,
    TrendQuery, WebStatsPoint, WebStatsQuery, WebStatsRow, WebTopList,
};
pub use query::{DataThrough, QueryService};
pub use registry::{
    DependentMetric, DeprecateEvent, EventDefinitionView, EventPropertyDef, EventSource,
    EventStatus, ListEventDefinitions, MAX_ALLOWED_VALUES, MAX_EVENT_NAME, MAX_EVENT_PROPERTIES,
    NewEventDefinition, PiiClass, PiiRule, PropertyType, RESERVED_EVENTS, RegistryService,
    SetStrict, TrackingPlan, TrackingPlanVersion, UpdateEventDefinition, is_reserved_event,
    valid_event_name, valid_property_name,
};
pub use session_rules::{
    ChannelOp, ChannelPredicate, ChannelRule, ChannelRuleSet, DEFAULT_AI_DOMAINS, EventMatch,
    FALLBACK_CHANNEL, MatchFilter, MatchOp, RebuiltDay, SessionGoal, SessionRebuild, SessionRules,
    SessionRulesSource, SignalField, Signals, WRITER_LOCK_BUSY,
};
pub use snapshot::{
    CollectSnapshot, ForwardGoal, ForwardGoalKind, RegistryEvent, RegistryProperty,
    SNAPSHOT_SCHEMA_VERSION, SnapshotBrowserKey, SnapshotConsentPolicy, SnapshotPeakRate,
    SnapshotProperty, SnapshotRegistry, SnapshotSalt,
};

/// The module id and first segment of analytics event types and scopes.
pub const MODULE: &str = "analytics";
/// The metric key prefix (`MET-7`), owned by the analytics module (ADR-0008, plan DT4 D4).
pub const METRIC: Prefix = Prefix::new("MET");

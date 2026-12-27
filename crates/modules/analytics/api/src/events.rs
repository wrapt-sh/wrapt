//! Version-one payloads of the `analytics.metric.*` events (plan DT4 D17, ADR-0006). They carry
//! identifiers and the display name, never the definition. New fields added to a published
//! version must be optional or `#[serde(default)]`.
//!
//! Also: payloads of the analytics domain events (ADR-0062, ADR-0082). The event types are
//! `product.account.*` (the product-analytics family CRM subscribes to, ADR-0081); the owning
//! module is analytics.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::attribution::{AnnotationKind, AnnotationOrigin, AnnotationSource, ImpactStatus};
use crate::catalog::MetricStatus;
use crate::health::HealthKind;
use crate::metric::MetricSource;
use crate::registry::EventStatus;

macro_rules! metric_event {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
        pub struct $name {
            /// `MET-n`.
            pub key: String,
            /// The slug.
            pub slug: String,
            /// The namespace.
            pub namespace: String,
            /// The source.
            pub source: MetricSource,
            /// The version the event is about.
            pub version: u32,
            /// The status after the change.
            pub status: MetricStatus,
            /// The display name.
            pub name: String,
        }
    };
}

metric_event!(
    /// Payload of `analytics.metric.created`: version 1 exists.
    MetricCreatedV1
);
metric_event!(
    /// Payload of `analytics.metric.versioned`: a new computation version exists. PRD-08's
    /// consumer subscribes to this event.
    MetricVersionedV1
);
metric_event!(
    /// Payload of `analytics.metric.certified`: `version` is now the certified version.
    MetricCertifiedV1
);
metric_event!(
    /// Payload of `analytics.metric.deprecated`.
    MetricDeprecatedV1
);

/// An account (a `group('account', key)` target) was seen for the first time.
pub const ACCOUNT_CREATED: &str = "product.account.created";
/// An account's name, billing traits or membership changed.
pub const ACCOUNT_UPDATED: &str = "product.account.updated";

/// One member's contribution to the account's company matching: the domain of the member's
/// email and whether the member administers the account. Never the email itself (ADR-0082).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AccountMemberDomain {
    /// The email domain (`acme.example`); empty when the member's email is unknown.
    pub email_domain: String,
    /// Whether the member is an administrator of the account.
    pub is_admin: bool,
}

/// The facts both account events carry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AccountFacts {
    /// The identity namespace (`acme.example`).
    pub namespace: String,
    /// The account key the app passed to `group`.
    pub account_id: String,
    /// The account's name, when a trait gave one.
    #[serde(default)]
    pub name: Option<String>,
    /// The Stripe customer, when a trait recorded one (ADR-0075).
    #[serde(default)]
    pub stripe_customer_id: Option<String>,
    /// `quince` or `toucan`, when a trait recorded it.
    #[serde(default)]
    pub billing_source: Option<String>,
    /// The members' email domains and admin flags.
    #[serde(default)]
    pub members: Vec<AccountMemberDomain>,
}

/// Payload of `product.account.created` (version 1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AccountCreatedV1 {
    /// The account.
    #[serde(flatten)]
    pub account: AccountFacts,
}

/// Payload of `product.account.updated` (version 1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AccountUpdatedV1 {
    /// The account after the change.
    #[serde(flatten)]
    pub account: AccountFacts,
}

/// An account's weekly active users were summarised for a day (DT6b I3, ADR-0081): one event per
/// account per UTC day, emitted by the Product module's daily job at 02:00 UTC for the previous
/// day. The CRM's signal feed reads it as a product usage fact.
pub const ACCOUNT_USAGE_SUMMARIZED: &str = "product.account.usage_summarized";

/// Payload of `product.account.usage_summarized` (version 1). It carries counts only: no user
/// ids, emails or names of people.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AccountUsageSummarizedV1 {
    /// The identity namespace (`acme.example`).
    pub namespace: String,
    /// The account key the app passed to `group`.
    pub account_id: String,
    /// The account's name, when known.
    #[serde(default)]
    pub name: Option<String>,
    /// The UTC day, `YYYY-MM-DD`.
    pub date: String,
    /// Distinct users with a core action in the seven days ending on `date`.
    pub active_users_7d: u32,
}

/// A change annotation was made (plan DT6 D2).
pub const ANNOTATION_CREATED: &str = "product.annotation.created";
/// A change readout was first stored or finalised (plan DT6 D8).
pub const IMPACT_COMPUTED: &str = "product.impact.computed";

/// Payload of `product.annotation.created`. For a change whose source task is not visible to the
/// whole organisation the payload is a placeholder: `restricted` is true, the label is
/// "Restricted change" and `ref` is absent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AnnotationCreatedV1 {
    /// The annotation id (also the id of the graph entity `annotation:<id>`).
    pub id: String,
    /// The namespace; absent means every namespace.
    #[serde(default)]
    pub namespace: Option<String>,
    /// The kind of change.
    pub kind: AnnotationKind,
    /// When the change took effect (RFC 3339).
    pub at: String,
    /// When it ended (RFC 3339).
    #[serde(default)]
    pub ends_at: Option<String>,
    /// The task, test, flag, PR or version; absent when restricted.
    #[serde(default, rename = "ref")]
    pub reference: Option<String>,
    /// A short description.
    pub label: String,
    /// Automatic or manual.
    pub source: AnnotationSource,
    /// The source that made it.
    pub origin: AnnotationOrigin,
    /// Whether the payload is a placeholder for a restricted source.
    pub restricted: bool,
}

/// Payload of `product.impact.computed`. It carries no readout numbers: consumers read estimates
/// through `impact:query`, which applies the caller's metric checks. For a restricted source the
/// metric fields are absent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ImpactComputedV1 {
    /// The annotation id.
    pub annotation_id: String,
    /// The metric key; absent when restricted.
    #[serde(default)]
    pub metric_key: Option<String>,
    /// The metric version; absent when restricted.
    #[serde(default)]
    pub metric_version: Option<u32>,
    /// The readout's status.
    pub status: ImpactStatus,
    /// Whether the readout is frozen.
    #[serde(rename = "final")]
    pub is_final: bool,
    /// Whether the payload is a placeholder for a restricted source.
    #[serde(default)]
    pub restricted: bool,
}

/// An event definition was made (DT6b I2, PA-FR-08).
pub const EVENT_DEFINITION_CREATED: &str = "product.event_definition.created";
/// An event definition's description, status, owner, source, task or properties changed.
pub const EVENT_DEFINITION_UPDATED: &str = "product.event_definition.updated";
/// An event definition was deprecated (PA-FR-13).
pub const EVENT_DEFINITION_DEPRECATED: &str = "product.event_definition.deprecated";

macro_rules! event_definition_event {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
        pub struct $name {
            /// The definition id.
            pub id: String,
            /// The identity namespace.
            pub namespace: String,
            /// The event name.
            pub name: String,
            /// The status after the change.
            pub status: EventStatus,
            /// The owner's user id.
            #[serde(default)]
            pub owner_id: Option<String>,
            /// The tracking plan version the change made.
            pub plan_version: u32,
        }
    };
}

event_definition_event!(
    /// Payload of `product.event_definition.created` (version 1). It names the event and its
    /// owner; the properties are read through the registry.
    EventDefinitionCreatedV1
);
event_definition_event!(
    /// Payload of `product.event_definition.updated` (version 1).
    EventDefinitionUpdatedV1
);
event_definition_event!(
    /// Payload of `product.event_definition.deprecated` (version 1).
    EventDefinitionDeprecatedV1
);

/// A key event's tracking is unhealthy (DT6b I4, PA-FR-48): its volume fell below 30 % of the
/// same-weekday baseline for two hours, or more than 5 % of its messages violate its registry
/// entry. Raised once per alert and at most once per cooldown; the Inbox item for the event's
/// owner is made from it.
pub const TRACKING_HEALTH_DEGRADED: &str = "product.tracking.health_degraded";

/// Payload of `product.tracking.health_degraded` (version 1). Counts and names only. The
/// recipients are in the payload because an Inbox describer is pure and reads no identity.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TrackingHealthDegradedV1 {
    /// The identity namespace.
    pub namespace: String,
    /// The event name.
    pub event: String,
    /// What is wrong.
    pub kind: HealthKind,
    /// Volume: events in the window. Violations: violating events in the window.
    pub observed: u64,
    /// Volume: the mean of the same window on the same weekday over the previous four weeks.
    /// Violations: all stored events of the event in the window.
    pub expected: f64,
    /// The window starts here (RFC 3339).
    pub window_start: String,
    /// The window ends here (RFC 3339).
    pub window_end: String,
    /// The event's owner (user ids).
    #[serde(default)]
    #[schemars(with = "Vec<String>")]
    pub recipients: Vec<uuid::Uuid>,
}

//! The web analytics contract (DT5, PRD-06, ADR-0002): the module id, the error type and the
//! service trait other crates and the REST adapter use without the database or HTTP stack.
//! Goals, virtual events, channel rules and rebuild DTOs arrive with the later DT5a groups.
#![warn(missing_docs)]

mod channel;
mod company;
mod error;
mod event_report;
pub mod events;
mod goal;
mod property;
mod rebuild;
mod report;
mod service;
mod virtual_event;

pub use channel::{ChannelRuleVersion, ChannelRuleVersions, ChannelRules, SaveChannelRules};
pub use company::{
    BuyingSignalRef, CompanyDay, CompanyDetail, CompanyPageViews, CompanyPerson, CompanyRef,
    CompanyStage, CompanyVisitRow, CompanyVisits, VisitorEvent, VisitorPage, VisitorPerson,
    VisitorSession, VisitorTouch, VisitorView,
};
pub use error::WebError;
pub use event_report::{
    EventRowKind, EventsTab, EventsTabEvent, EventsTabGoal, GoalMetricRef, MetricUsageRef,
    VirtualMatch,
};
pub use goal::{
    CreateGoal, EventDefinition, Goal, GoalDefinition, GoalKind, GoalList, PathDefinition,
    UpdateGoal, VirtualEventDefinition,
};
pub use property::{CountrySource, WebConsentPolicy, WebProperty, WebPropertyList};
pub use rebuild::{RebuildStatus, RequestSessionRebuild, SessionRebuild, SessionRebuildList};
pub use report::{
    ComparePeriod, ConsentShare, CountTile, GoalCount, Live, LiveTopPage, Overview, OverviewDay,
    OverviewTiles, PageRow, RateTile, ReportRange, VisitorShare, VisitorsEstimate,
};
pub use service::WebService;
pub use virtual_event::{
    CreateVirtualEvent, RuleField, UpdateVirtualEvent, VirtualEvent, VirtualEventBase,
    VirtualEventList, VirtualEventRule,
};

/// The module id and first segment of web event types and scopes.
pub const MODULE: &str = "web";

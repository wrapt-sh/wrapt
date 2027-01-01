//! Contract of the platform privacy service (ADR-0019, SV7; contract C15).
//!
//! Every module and service that stores personal data implements [`PrivacyHandler`] (find,
//! export, erase, expire) and describes its data with a [`PrivacyEntry`] (categories, purposes,
//! legal bases, retention rules). The composition root collects the entries into a
//! [`PrivacyRegistry`]; the privacy service (`wrapt-privacy`) drives the handlers for access and
//! erasure requests and for the daily retention sweep. This crate depends only on `wrapt-core`
//! and pure crates (ADR-0002), never on the database, the HTTP stack or an HTTP client.
//!
//! * [`dto`]: the admin data types (requests, tasks, exports, rules, holds);
//! * [`events`]: names and payloads of the service's events;
//! * [`subject`]: [`SubjectIdentifiers`] and their normal form;
//! * [`handler`]: the [`PrivacyHandler`] trait, [`PrivacyCtx`], [`LegalHolds`], [`PrivacyError`];
//! * [`report`]: findings, export bundles, erase and expire reports, [`Cutoffs`];
//! * [`registry`]: categories, retention rules, entries, the registry and the RoPA;
//! * [`redactor`]: [`Redactor`], case-insensitive literal redaction of free text;
//! * [`service`]: [`PrivacyService`], [`SubjectResolver`] and consent records;
//! * [`wire`]: the input of a handler that runs in another program.
#![warn(missing_docs)]

pub mod dto;
pub mod events;
pub mod handler;
pub mod redactor;
pub mod registry;
pub mod report;
pub mod service;
pub mod subject;
pub mod wire;

pub use dto::{
    ExportDownload, HoldView, Intake, OverrideView, Request, RequestDetail, RequestFilter,
    RequestPage, RequestSource, RequestStatus, RequestType, RestoreReport, RestoreTask, RuleView,
    SweepView, TaskStatus, TaskView, Withheld,
};
pub use handler::{LegalHolds, PrivacyCtx, PrivacyError, PrivacyHandler};
pub use redactor::{REPLACEMENT, Redactor};
pub use registry::{
    ActivitySource, Category, CategoryUse, Enforcement, LegalBasis, Phase, PrivacyEntry,
    PrivacyRegistry, Retention, RetentionRule, Ropa, RopaActivity, RopaActivityState, RopaCategory,
    RopaModule, RopaRetention,
};
pub use report::{
    Cutoffs, EraseAction, EraseEntry, EraseMode, EraseReport, ExpireEntry, ExpireReport,
    ExportBundle, ExportRow, ExportSection, Finding, PendingCleanup, RowAcl, RowVisibility,
};
pub use service::{
    Consent, ConsentDraft, ConsentPurpose, ConsentState, PrivacyService, SubjectResolver,
};
pub use subject::{IdentifierKind, SubjectIdentifiers, SubjectKind};

/// The module name: the schema name and the first segment of the service's keys.
pub const MODULE: &str = "privacy";

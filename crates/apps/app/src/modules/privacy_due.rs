//! The Inbox items of a privacy request that is running out of time (SV7 D8):
//! `harness.privacy_due` and `harness.privacy_at_risk`.
//!
//! `wrapt` is the platform's module name and the privacy service crate may not depend on
//! `wrapt-shell-api`, so the types and their describers live in the shell's adapter, as
//! `harness.connection_reauth` does. The service emits `privacy.request.due_soon` (day 20, still
//! open) and `privacy.request.at_risk` (day 25, a handler failed) with the active admins to tell;
//! the describers turn each into one item per admin. An Inbox type has one severity and one set
//! of channels, so the escalation is its own type: `at_risk` is severity bad and emails
//! immediately (the development stand-in for paging, plan D8), `due_soon` is a warning in the
//! app. Both end when the request completes (`privacy.request.completed`, same subject).
//!
//! Items carry the request's id, type and dates, never an identifier of the subject. The admin
//! screens are a Phase 3 follow-up, so the body points at `/admin/privacy` as plain text.

use std::sync::Arc;

use async_trait::async_trait;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::id::UserId;
use wrapt_privacy_api::RequestType;
use wrapt_privacy_api::events::{
    REQUEST_AT_RISK, REQUEST_COMPLETED, REQUEST_DUE_SOON, RequestAtRiskV1, RequestDueSoonV1,
};
use wrapt_shell_api::{
    Channel, ConditionCheck, ConditionItem, EventView, InboxClass, InboxDescriber, InboxDraft,
    InboxTypeSpec, Lifecycle, PrimaryAction, Severity,
};

/// The Inbox type of the day-20 notice.
pub const DUE_TYPE_ID: &str = "harness.privacy_due";
/// The Inbox type of the day-25 escalation.
pub const AT_RISK_TYPE_ID: &str = "harness.privacy_at_risk";

/// The types: alerts that stay until the request completes.
#[must_use]
pub fn inbox_types() -> [InboxTypeSpec; 2] {
    [
        InboxTypeSpec {
            id: DUE_TYPE_ID,
            class: InboxClass::Alert,
            severity: Severity::Warn,
            lifecycle: Lifecycle::Condition,
            group_key: Some("privacy:{request}"),
            default_channels: &[Channel::InApp],
            resolve_on: &[REQUEST_COMPLETED],
            rate_limit_per_hour: 20,
            done_allowed: false,
        },
        InboxTypeSpec {
            id: AT_RISK_TYPE_ID,
            class: InboxClass::Alert,
            severity: Severity::Bad,
            lifecycle: Lifecycle::Condition,
            group_key: Some("privacy:{request}"),
            default_channels: &[Channel::InApp, Channel::EmailImmediate],
            resolve_on: &[REQUEST_COMPLETED],
            rate_limit_per_hour: 20,
            done_allowed: false,
        },
    ]
}

/// The describers of the two events.
#[must_use]
pub fn inbox_describers() -> [(&'static str, Arc<dyn InboxDescriber>); 2] {
    [
        (REQUEST_DUE_SOON, Arc::new(DueSoon)),
        (REQUEST_AT_RISK, Arc::new(AtRisk)),
    ]
}

/// The condition checks: a snoozed item reopens, because only completion ends the condition and
/// that resolves the item itself.
#[must_use]
pub fn condition_checks() -> [(&'static str, Arc<dyn ConditionCheck>); 2] {
    [
        (DUE_TYPE_ID, Arc::new(StillOpen)),
        (AT_RISK_TYPE_ID, Arc::new(StillOpen)),
    ]
}

struct StillOpen;

#[async_trait]
impl ConditionCheck for StillOpen {
    async fn still_true(&self, _cx: &Ctx, _item: &ConditionItem) -> bool {
        true
    }
}

fn kind_text(request_type: RequestType) -> &'static str {
    match request_type {
        RequestType::Access => "access",
        RequestType::Erasure => "erasure",
        RequestType::Rectification => "rectification",
        RequestType::Restriction => "restriction",
        RequestType::Objection => "objection",
    }
}

fn recipients(ids: &[Uuid]) -> Vec<UserId> {
    ids.iter().copied().map(UserId::from_uuid).collect()
}

fn draft(
    type_id: &str,
    event: &EventView,
    request: Uuid,
    to: &[Uuid],
    title: String,
    body_md: String,
    due_at: wrapt_core::time::Timestamp,
) -> Vec<InboxDraft> {
    if to.is_empty() {
        return Vec::new();
    }
    vec![InboxDraft {
        project_id: None,
        type_id: type_id.to_owned(),
        recipients: recipients(to),
        subject_ref: Some(event.subject_ref.clone()),
        source_ref: None,
        title,
        body_md,
        due_at: Some(due_at),
        group_vars: [("request".to_owned(), request.to_string())]
            .into_iter()
            .collect(),
        primary_action: PrimaryAction::Open,
        dedupe_key: Some(format!("{type_id}:{request}")),
        test: false,
    }]
}

struct DueSoon;

impl InboxDescriber for DueSoon {
    fn describe(&self, event: &EventView) -> Vec<InboxDraft> {
        if event.event_type != REQUEST_DUE_SOON {
            return Vec::new();
        }
        let Ok(p) = serde_json::from_value::<RequestDueSoonV1>(event.payload.clone()) else {
            return Vec::new();
        };
        let kind = kind_text(p.request_type);
        draft(
            DUE_TYPE_ID,
            event,
            p.request_id,
            &p.recipients,
            format!("A privacy {kind} request is due soon"),
            format!(
                "Request `{}` has been open for {} days and is due on {}. Open it at \
                 /admin/privacy.",
                p.request_id,
                p.days_open,
                p.due_at.as_jiff().strftime("%Y-%m-%d")
            ),
            p.due_at,
        )
    }
}

struct AtRisk;

impl InboxDescriber for AtRisk {
    fn describe(&self, event: &EventView) -> Vec<InboxDraft> {
        if event.event_type != REQUEST_AT_RISK {
            return Vec::new();
        }
        let Ok(p) = serde_json::from_value::<RequestAtRiskV1>(event.payload.clone()) else {
            return Vec::new();
        };
        let kind = kind_text(p.request_type);
        draft(
            AT_RISK_TYPE_ID,
            event,
            p.request_id,
            &p.recipients,
            format!("A privacy {kind} request will miss its deadline"),
            format!(
                "Request `{}` has been open for {} days, {} handler(s) failed, and it is due on \
                 {}. Retry it at /admin/privacy.",
                p.request_id,
                p.days_open,
                p.failed_tasks,
                p.due_at.as_jiff().strftime("%Y-%m-%d")
            ),
            p.due_at,
        )
    }
}

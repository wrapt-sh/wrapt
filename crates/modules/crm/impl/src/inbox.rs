//! The CRM's Inbox vocabulary (CC4 D15, C14): `crm.deal_assigned` and `crm.no_next_action` come
//! from pure describers over the deal events; `crm.company_suggested` is raised by the matching
//! service through `InboxService::raise` (D9). Titles name keys only.

use std::sync::Arc;

use async_trait::async_trait;
use serde::de::DeserializeOwned;
use wrapt_core::Ctx;
use wrapt_core::id::UserId;
use wrapt_crm_api::{DealNextActionMissingV1, DealOwnerChangedV1};
use wrapt_db::Tx;
use wrapt_shell_api::{
    Channel, ConditionCheck, ConditionItem, EventView, InboxClass, InboxDescriber, InboxDraft,
    InboxTypeSpec, Lifecycle, PrimaryAction, Severity,
};

use crate::{LateCrm, SCHEMA, service::SUGGESTED};

/// Assignment of a deal to a person.
pub const DEAL_ASSIGNED: &str = "crm.deal_assigned";
/// An open deal with no accepted next action.
pub const NO_NEXT_ACTION: &str = "crm.no_next_action";
/// A signal worth a person's attention (CC5 D7).
pub const SIGNAL: &str = "crm.signal";
/// The day's signals over the daily cap, folded into one item (CC5 D7).
pub const SIGNAL_FOLDED: &str = "crm.signal_folded";

const NO_NEXT_ACTION_RESOLVE: &[&str] = &[
    "crm.deal.next_action_changed",
    "crm.deal.closed",
    "crm.deal.deleted",
];

/// The CRM Inbox types, registered by the shell adapter before its registry is built.
#[must_use]
pub fn inbox_types() -> Vec<InboxTypeSpec> {
    vec![
        InboxTypeSpec {
            id: DEAL_ASSIGNED,
            class: InboxClass::Assignment,
            severity: Severity::Info,
            lifecycle: Lifecycle::Event,
            group_key: None,
            default_channels: &[Channel::InApp, Channel::EmailImmediate],
            resolve_on: &[],
            rate_limit_per_hour: 20,
            done_allowed: true,
        },
        InboxTypeSpec {
            id: NO_NEXT_ACTION,
            class: InboxClass::ActionItem,
            severity: Severity::Info,
            lifecycle: Lifecycle::Condition,
            group_key: None,
            default_channels: &[Channel::InApp, Channel::EmailDigest],
            resolve_on: NO_NEXT_ACTION_RESOLVE,
            rate_limit_per_hour: 20,
            done_allowed: false,
        },
        InboxTypeSpec {
            id: SUGGESTED,
            class: InboxClass::ActionItem,
            severity: Severity::Info,
            lifecycle: Lifecycle::Condition,
            group_key: None,
            default_channels: &[Channel::InApp, Channel::EmailDigest],
            resolve_on: &[],
            rate_limit_per_hour: 20,
            done_allowed: false,
        },
        InboxTypeSpec {
            id: SIGNAL,
            class: InboxClass::ActionItem,
            severity: Severity::Info,
            lifecycle: Lifecycle::Event,
            group_key: None,
            default_channels: &[Channel::InApp],
            resolve_on: &[],
            rate_limit_per_hour: 20,
            done_allowed: true,
        },
        // Its own type, so that it cannot be marked Done and split into several items: the shell
        // keeps updating the one open item for the rest of the day; housekeeping resolves it.
        InboxTypeSpec {
            id: SIGNAL_FOLDED,
            class: InboxClass::ActionItem,
            severity: Severity::Info,
            lifecycle: Lifecycle::Condition,
            group_key: None,
            default_channels: &[Channel::InApp],
            resolve_on: &[],
            rate_limit_per_hour: 20,
            done_allowed: false,
        },
    ]
}

/// The pure describers of the deal events that call for an Inbox item.
#[must_use]
pub fn inbox_describers() -> Vec<(&'static str, Arc<dyn InboxDescriber>)> {
    vec![
        (
            "crm.deal.owner_changed",
            Arc::new(DealNotice("crm.deal.owner_changed")) as Arc<dyn InboxDescriber>,
        ),
        (
            "crm.deal.next_action_missing",
            Arc::new(DealNotice("crm.deal.next_action_missing")) as Arc<dyn InboxDescriber>,
        ),
    ]
}

struct DealNotice(&'static str);

fn payload<T: DeserializeOwned>(ev: &EventView) -> Option<T> {
    serde_json::from_value(ev.payload.clone()).ok()
}

/// The deal's company is active, as the event's facets say; hidden or unknown companies raise
/// nothing.
fn company_active(ev: &EventView) -> bool {
    ev.facets
        .as_ref()
        .and_then(|f| f.get("company_status"))
        .and_then(serde_json::Value::as_str)
        == Some("active")
}

fn owner_facet(ev: &EventView) -> Option<uuid::Uuid> {
    ev.facets.as_ref()?.get("owner_id")?.as_str()?.parse().ok()
}

impl InboxDescriber for DealNotice {
    fn describe(&self, ev: &EventView) -> Vec<InboxDraft> {
        if ev.event_type != self.0
            || !ev.subject_ref.to_string().starts_with("D-")
            || !company_active(ev)
        {
            return Vec::new();
        }
        let key = &ev.subject_ref;
        let (type_id, recipient, title, dedupe) = match self.0 {
            "crm.deal.owner_changed" => {
                let Some(p) = payload::<DealOwnerChangedV1>(ev) else {
                    return Vec::new();
                };
                let Some(to) = p.to.filter(|to| *to != ev.actor.user_id().as_uuid()) else {
                    return Vec::new();
                };
                (
                    DEAL_ASSIGNED,
                    to,
                    format!("You were assigned {key}"),
                    format!("deal_assigned:{}", ev.subject_id),
                )
            }
            _ => {
                let Some(p) = payload::<DealNextActionMissingV1>(ev) else {
                    return Vec::new();
                };
                let Some(to) = p.recipient.or_else(|| owner_facet(ev)) else {
                    return Vec::new();
                };
                (
                    NO_NEXT_ACTION,
                    to,
                    format!("{key} has no next action"),
                    format!("no_next_action:{}", ev.subject_id),
                )
            }
        };
        vec![InboxDraft {
            project_id: None,
            type_id: type_id.to_owned(),
            recipients: vec![UserId::from_uuid(recipient)],
            subject_ref: Some(key.clone()),
            source_ref: None,
            title,
            body_md: String::new(),
            due_at: None,
            group_vars: Default::default(),
            primary_action: PrimaryAction::Open,
            dedupe_key: Some(dedupe),
            test: false,
        }]
    }
}

/// The CRM condition checks; the late cell is filled in every process role.
#[must_use]
pub fn condition_checks(late: LateCrm) -> Vec<(&'static str, Arc<dyn ConditionCheck>)> {
    vec![
        (
            SUGGESTED,
            Arc::new(SuggestionStillOpen { late: late.clone() }) as Arc<dyn ConditionCheck>,
        ),
        (
            NO_NEXT_ACTION,
            Arc::new(DealStillUnplanned { late: late.clone() }) as Arc<dyn ConditionCheck>,
        ),
        (
            SIGNAL_FOLDED,
            Arc::new(FoldedStillToday { late }) as Arc<dyn ConditionCheck>,
        ),
    ]
}

/// A no-next-action item stays while the deal is open, its company is active and no accepted
/// open next action exists (`no_next_action_since` is set exactly then). A failed read cannot
/// prove it ended, so the item stays.
struct DealStillUnplanned {
    late: LateCrm,
}

#[async_trait]
impl ConditionCheck for DealStillUnplanned {
    async fn still_true(&self, cx: &Ctx, item: &ConditionItem) -> bool {
        let Some(deps) = self.late.deps() else {
            return true;
        };
        let Some(number) = item.subject_ref.as_ref().and_then(|r| {
            r.to_string()
                .strip_prefix("D-")
                .and_then(|n| n.parse::<i64>().ok())
        }) else {
            return false;
        };
        let Ok(mut tx) = Tx::begin(&deps.db, SCHEMA, cx).await else {
            return true;
        };
        let held: Result<Option<bool>, _> = sqlx::query_scalar(
            "SELECT d.status = 'open' AND d.deleted_at IS NULL AND c.deleted_at IS NULL \
             AND c.status = 'active' AND d.no_next_action_since IS NOT NULL \
             FROM crm.deal d JOIN crm.company c ON c.id = d.company_id WHERE d.number = $1",
        )
        .bind(number)
        .fetch_optional(&mut *tx)
        .await;
        let _ = tx.rollback().await;
        match held {
            Ok(held) => held == Some(true),
            Err(_) => true,
        }
    }
}

/// A suggestion item stays while its suggestion is still `open`. A failed read cannot prove it
/// ended, so the item stays.
struct SuggestionStillOpen {
    late: LateCrm,
}

#[async_trait]
impl ConditionCheck for SuggestionStillOpen {
    async fn still_true(&self, cx: &Ctx, item: &ConditionItem) -> bool {
        let Some(deps) = self.late.deps() else {
            return true;
        };
        let Some(domain) = item
            .dedupe_key
            .as_deref()
            .and_then(|k| k.strip_prefix("domain:"))
        else {
            return false;
        };
        let Ok(mut tx) = Tx::begin(&deps.db, SCHEMA, cx).await else {
            return true;
        };
        let open: Result<Option<String>, _> =
            sqlx::query_scalar("SELECT state FROM crm.company_suggestion WHERE domain = $1")
                .bind(domain)
                .fetch_optional(&mut *tx)
                .await;
        let _ = tx.rollback().await;
        match open {
            Ok(state) => state.as_deref() == Some("open"),
            Err(_) => true,
        }
    }
}

/// A folded item holds for the UTC day it counts: after midnight, or when the recipient has no
/// folded notice that day, it no longer says anything true. A failed read cannot prove it ended,
/// so the item stays.
struct FoldedStillToday {
    late: LateCrm,
}

#[async_trait]
impl ConditionCheck for FoldedStillToday {
    async fn still_true(&self, cx: &Ctx, item: &ConditionItem) -> bool {
        let Some(deps) = self.late.deps() else {
            return true;
        };
        let Some(day) = item
            .dedupe_key
            .as_deref()
            .and_then(|k| k.strip_prefix("folded:"))
            .and_then(|d| d.parse::<wrapt_core::Date>().ok())
        else {
            return false;
        };
        let Ok(mut tx) = Tx::begin(&deps.db, SCHEMA, cx).await else {
            return true;
        };
        let folded: Result<Option<i64>, _> = sqlx::query_scalar(
            "SELECT folded FROM crm.signal_delivery WHERE recipient = $1 AND day = $2",
        )
        .bind(cx.principal().user_id.as_uuid())
        .bind(day)
        .fetch_optional(&mut *tx)
        .await;
        let _ = tx.rollback().await;
        match folded {
            Ok(folded) => {
                let today = deps
                    .clock
                    .now()
                    .as_jiff()
                    .to_zoned(jiff::tz::TimeZone::UTC)
                    .date();
                day.as_jiff() >= today && folded.is_some_and(|n| n > 0)
            }
            Err(_) => true,
        }
    }
}

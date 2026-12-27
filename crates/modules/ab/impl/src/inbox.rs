//! The A/B tests Inbox vocabulary (plan D4, C14): `ab.review_requested` reaches the reviewers
//! when an experiment is submitted and resolves when it is approved or sent back. Titles name
//! keys only.

use std::sync::Arc;

use async_trait::async_trait;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::id::UserId;
use wrapt_db::Tx;
use wrapt_shell_api::{
    Channel, ConditionCheck, ConditionItem, EventView, InboxClass, InboxDescriber, InboxDraft,
    InboxTypeSpec, Lifecycle, PrimaryAction, Severity,
};

use crate::{LateAb, SCHEMA};

/// An experiment waits for a reviewer.
pub const REVIEW_REQUESTED: &str = "ab.review_requested";

/// A flag looks finished: remove it.
pub const FLAG_STALE: &str = "ab.flag_stale";

/// The results show a sample ratio mismatch: look at the assignment before trusting them.
pub const SRM_ALERT: &str = "ab.srm_alert";

/// A guardrail is at risk or breached (raised by the results of group 7).
pub const GUARDRAIL_ALERT: &str = "ab.guardrail_alert";

/// Nobody was exposed to the experiment in the last day.
pub const EXPOSURE_GAP: &str = "ab.exposure_gap";

/// The experiment reached its planned sample, or its end date before it: decide.
pub const DECISION_DUE: &str = "ab.decision_due";

const ALERT_RESOLVE_ON: &[&str] = &["ab.experiment.decided"];
const GAP_RESOLVE_ON: &[&str] = &["ab.experiment.stopped", "ab.experiment.decided"];
const DUE_RESOLVE_ON: &[&str] = &[
    "ab.experiment.extended",
    "ab.experiment.replanned",
    "ab.experiment.stopped",
    "ab.experiment.decided",
];

const RESOLVE_ON: &[&str] = &["ab.experiment.approved", "ab.experiment.rejected"];
const STALE_RESOLVE_ON: &[&str] = &["ab.flag.archived"];

/// The A/B tests Inbox types, registered by the shell adapter before its registry is built.
#[must_use]
pub fn inbox_types() -> Vec<InboxTypeSpec> {
    vec![
        InboxTypeSpec {
            id: REVIEW_REQUESTED,
            class: InboxClass::ReviewRequest,
            severity: Severity::Warn,
            lifecycle: Lifecycle::Condition,
            group_key: None,
            default_channels: &[
                Channel::InApp,
                Channel::EmailImmediate,
                Channel::EmailDigest,
            ],
            resolve_on: RESOLVE_ON,
            rate_limit_per_hour: 20,
            done_allowed: false,
        },
        InboxTypeSpec {
            id: FLAG_STALE,
            class: InboxClass::ActionItem,
            severity: Severity::Info,
            lifecycle: Lifecycle::Condition,
            group_key: None,
            default_channels: &[Channel::InApp, Channel::EmailDigest],
            resolve_on: STALE_RESOLVE_ON,
            rate_limit_per_hour: 20,
            done_allowed: false,
        },
        alert_type(
            SRM_ALERT,
            InboxClass::Alert,
            Severity::Bad,
            ALERT_RESOLVE_ON,
        ),
        alert_type(
            GUARDRAIL_ALERT,
            InboxClass::Alert,
            Severity::Bad,
            ALERT_RESOLVE_ON,
        ),
        alert_type(
            EXPOSURE_GAP,
            InboxClass::Alert,
            Severity::Warn,
            GAP_RESOLVE_ON,
        ),
        alert_type(
            DECISION_DUE,
            InboxClass::DecisionDue,
            Severity::Warn,
            DUE_RESOLVE_ON,
        ),
    ]
}

/// An alert type: the item stays until the condition ends, and the recipient may close it once
/// the alert was acknowledged on the page.
fn alert_type(
    id: &'static str,
    class: InboxClass,
    severity: Severity,
    resolve_on: &'static [&'static str],
) -> InboxTypeSpec {
    InboxTypeSpec {
        id,
        class,
        severity,
        lifecycle: Lifecycle::Condition,
        group_key: None,
        default_channels: &[
            Channel::InApp,
            Channel::EmailImmediate,
            Channel::EmailDigest,
        ],
        resolve_on,
        rate_limit_per_hour: 20,
        done_allowed: true,
    }
}

/// The pure describer of `ab.experiment.submitted`: the service puts the reviewer group in the
/// event's `reviewers`.
#[must_use]
pub fn inbox_describers() -> Vec<(&'static str, Arc<dyn InboxDescriber>)> {
    vec![
        (
            "ab.experiment.submitted",
            Arc::new(Submitted) as Arc<dyn InboxDescriber>,
        ),
        ("ab.flag.stale", Arc::new(Stale) as Arc<dyn InboxDescriber>),
        (
            "ab.alert.opened",
            Arc::new(AlertOpened) as Arc<dyn InboxDescriber>,
        ),
    ]
}

/// `ab.alert.opened` to the alert's Inbox item: the event carries who is told (plan D15).
struct AlertOpened;

impl InboxDescriber for AlertOpened {
    fn describe(&self, ev: &EventView) -> Vec<InboxDraft> {
        if ev.event_type != "ab.alert.opened" {
            return Vec::new();
        }
        let recipients: Vec<UserId> = ev
            .payload
            .get("recipients")
            .and_then(serde_json::Value::as_array)
            .map(|list| {
                list.iter()
                    .filter_map(|v| v.as_str()?.parse::<Uuid>().ok())
                    .map(UserId::from_uuid)
                    .collect()
            })
            .unwrap_or_default();
        if recipients.is_empty() {
            return Vec::new();
        }
        let key = &ev.subject_ref;
        let forecast = ev
            .payload
            .get("forecast_at")
            .and_then(serde_json::Value::as_str)
            .map(|t| t.chars().take(10).collect::<String>());
        let (type_id, title, body, dedupe) = match ev
            .payload
            .get("kind")
            .and_then(serde_json::Value::as_str)
        {
            Some("srm") => (
                SRM_ALERT,
                format!("{key} has a sample ratio mismatch: check the assignment"),
                "The arms are not splitting as planned, so the results may be biased. Acknowledge the alert with a reason once it is understood.",
                format!("srm:{}", ev.subject_id),
            ),
            Some("guardrail") => (
                GUARDRAIL_ALERT,
                format!("{key} has a guardrail at risk"),
                "A guardrail metric moved against the plan. Acknowledge the alert with a reason or stop the experiment.",
                format!("guardrail:{}", ev.subject_id),
            ),
            Some("exposure_gap") => (
                EXPOSURE_GAP,
                format!("{key} has had no exposures for 24 hours"),
                "Check the flag, the targeting and the SDK integration.",
                format!("gap:{}", ev.subject_id),
            ),
            Some("end_date") => (
                DECISION_DUE,
                match &forecast {
                    Some(day) => format!(
                        "{key} reached its end date before its planned sample; forecast {day}"
                    ),
                    None => format!(
                        "{key} reached its end date before its planned sample; no forecast yet"
                    ),
                },
                "Extend to the forecast date, stop as inconclusive, or re-plan the sample size.",
                format!("due:{}", ev.subject_id),
            ),
            Some("sample_reached") => (
                DECISION_DUE,
                format!("{key} reached its planned sample: decide"),
                "Read the result and record a decision, or extend or re-plan.",
                format!("due:{}", ev.subject_id),
            ),
            _ => return Vec::new(),
        };
        vec![InboxDraft {
            project_id: None,
            type_id: type_id.to_owned(),
            recipients,
            subject_ref: Some(key.clone()),
            source_ref: None,
            title,
            body_md: body.to_owned(),
            due_at: None,
            group_vars: Default::default(),
            primary_action: PrimaryAction::Open,
            dedupe_key: Some(dedupe),
            test: false,
        }]
    }
}

struct Stale;

impl InboxDescriber for Stale {
    fn describe(&self, ev: &EventView) -> Vec<InboxDraft> {
        if ev.event_type != "ab.flag.stale" {
            return Vec::new();
        }
        let recipients: Vec<UserId> = ev
            .payload
            .get("recipients")
            .and_then(serde_json::Value::as_array)
            .map(|list| {
                list.iter()
                    .filter_map(|v| v.as_str()?.parse::<Uuid>().ok())
                    .map(UserId::from_uuid)
                    .collect()
            })
            .unwrap_or_default();
        if recipients.is_empty() {
            return Vec::new();
        }
        let key = &ev.subject_ref;
        let why = match ev.payload.get("reason").and_then(serde_json::Value::as_str) {
            Some("at_100_percent") => "serves everyone",
            _ => "has not changed for 30 days",
        };
        vec![InboxDraft {
            project_id: None,
            type_id: FLAG_STALE.to_owned(),
            recipients,
            subject_ref: Some(key.clone()),
            source_ref: None,
            title: format!("{key} {why}: remove it"),
            body_md: String::new(),
            due_at: None,
            group_vars: Default::default(),
            primary_action: PrimaryAction::CreateTask,
            dedupe_key: Some(format!("stale:{}", ev.subject_id)),
            test: false,
        }]
    }
}

struct Submitted;

impl InboxDescriber for Submitted {
    fn describe(&self, ev: &EventView) -> Vec<InboxDraft> {
        if ev.event_type != "ab.experiment.submitted" {
            return Vec::new();
        }
        let actor = ev.actor.user_id();
        let recipients: Vec<UserId> = ev
            .payload
            .get("reviewers")
            .and_then(serde_json::Value::as_array)
            .map(|list| {
                list.iter()
                    .filter_map(|v| v.as_str()?.parse::<Uuid>().ok())
                    .filter(|id| *id != actor.as_uuid())
                    .map(UserId::from_uuid)
                    .collect()
            })
            .unwrap_or_default();
        if recipients.is_empty() {
            return Vec::new();
        }
        let key = &ev.subject_ref;
        vec![InboxDraft {
            project_id: None,
            type_id: REVIEW_REQUESTED.to_owned(),
            recipients,
            subject_ref: Some(key.clone()),
            source_ref: None,
            title: format!("{key} is waiting for your review"),
            body_md: String::new(),
            due_at: None,
            group_vars: Default::default(),
            primary_action: PrimaryAction::Open,
            dedupe_key: Some(format!("review:{}", ev.subject_id)),
            test: false,
        }]
    }
}

/// The condition checks; the late cell is filled in every process role.
#[must_use]
pub fn condition_checks(late: LateAb) -> Vec<(&'static str, Arc<dyn ConditionCheck>)> {
    vec![
        (
            REVIEW_REQUESTED,
            Arc::new(StillPending { late: late.clone() }) as Arc<dyn ConditionCheck>,
        ),
        (
            FLAG_STALE,
            Arc::new(StillActive { late: late.clone() }) as Arc<dyn ConditionCheck>,
        ),
        (
            SRM_ALERT,
            Arc::new(AlertStillOpen {
                late: late.clone(),
                kinds: &["srm"],
            }) as Arc<dyn ConditionCheck>,
        ),
        (
            GUARDRAIL_ALERT,
            Arc::new(AlertStillOpen {
                late: late.clone(),
                kinds: &["guardrail"],
            }) as Arc<dyn ConditionCheck>,
        ),
        (
            EXPOSURE_GAP,
            Arc::new(AlertStillOpen {
                late: late.clone(),
                kinds: &["exposure_gap"],
            }) as Arc<dyn ConditionCheck>,
        ),
        (
            DECISION_DUE,
            Arc::new(AlertStillOpen {
                late,
                kinds: &["end_date", "sample_reached"],
            }) as Arc<dyn ConditionCheck>,
        ),
    ]
}

/// A review item stays while the experiment waits in `review`, unapproved. A failed read cannot
/// prove it ended, so the item stays.
struct StillPending {
    late: LateAb,
}

#[async_trait]
impl ConditionCheck for StillPending {
    async fn still_true(&self, cx: &Ctx, item: &ConditionItem) -> bool {
        let Some(deps) = self.late.deps() else {
            return true;
        };
        let Some(number) = item.subject_ref.as_ref().and_then(|r| {
            r.to_string()
                .strip_prefix("AB-")
                .and_then(|n| n.parse::<i64>().ok())
        }) else {
            return false;
        };
        let Ok(mut tx) = Tx::begin(&deps.db, SCHEMA, cx).await else {
            return true;
        };
        let held: Result<Option<bool>, _> = sqlx::query_scalar(
            "SELECT status = 'review' AND review_state = 'pending' AND deleted_at IS NULL \
             FROM experiments.experiment WHERE number = $1",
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

/// A stale-flag item stays while the flag is active.
struct StillActive {
    late: LateAb,
}

#[async_trait]
impl ConditionCheck for StillActive {
    async fn still_true(&self, cx: &Ctx, item: &ConditionItem) -> bool {
        let Some(deps) = self.late.deps() else {
            return true;
        };
        let Some(number) = item.subject_ref.as_ref().and_then(|r| {
            r.to_string()
                .strip_prefix("FF-")
                .and_then(|n| n.parse::<i64>().ok())
        }) else {
            return false;
        };
        let Ok(mut tx) = Tx::begin(&deps.db, SCHEMA, cx).await else {
            return true;
        };
        let held: Result<Option<bool>, _> = sqlx::query_scalar(
            "SELECT state = 'active' AND deleted_at IS NULL FROM experiments.flag WHERE number = $1",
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

/// An alert item stays while an alert of one of its kinds is open on the experiment. A failed
/// read cannot prove it ended, so the item stays.
struct AlertStillOpen {
    late: LateAb,
    kinds: &'static [&'static str],
}

#[async_trait]
impl ConditionCheck for AlertStillOpen {
    async fn still_true(&self, cx: &Ctx, item: &ConditionItem) -> bool {
        let Some(deps) = self.late.deps() else {
            return true;
        };
        let Some(number) = item.subject_ref.as_ref().and_then(|r| {
            r.to_string()
                .strip_prefix("AB-")
                .and_then(|n| n.parse::<i64>().ok())
        }) else {
            return false;
        };
        let Ok(mut tx) = Tx::begin(&deps.db, SCHEMA, cx).await else {
            return true;
        };
        let kinds: Vec<String> = self.kinds.iter().map(|k| (*k).to_owned()).collect();
        let open: Result<bool, _> = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM experiments.alert a
                            JOIN experiments.experiment e ON e.id = a.experiment_id
                            WHERE e.number = $1 AND e.deleted_at IS NULL
                              AND a.kind = ANY($2) AND a.resolved_at IS NULL)",
        )
        .bind(number)
        .bind(&kinds)
        .fetch_one(&mut *tx)
        .await;
        let _ = tx.rollback().await;
        open.unwrap_or(true)
    }
}

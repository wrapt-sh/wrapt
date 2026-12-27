//! The Loops Inbox vocabulary (AG7 D5, module author guide §5, ADR-0090): a failed run, a loop
//! the engine paused after repeated failures, and a loop stopped because its owner lost access.
//!
//! The describers are pure. A title names the loop key and the run reference only, never the
//! loop's name, instructions or any run content (ADR-0090); the recipients are the loop owner
//! and the alert recipients of the version, which the events carry as user ids.

use std::sync::Arc;

use serde::de::DeserializeOwned;
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_loops_api::{ErrorClass, LoopPausedV2, PauseCause, RunEventV2, RunMode, RunStatus};
use wrapt_shell_api::{
    Channel, EventView, InboxClass, InboxDescriber, InboxDraft, InboxTypeSpec, Lifecycle,
    PrimaryAction, Severity,
};

use crate::events::{LOOP_PAUSED, LOOP_RESUMED, RUN_FAILED};

/// A normal run failed or timed out.
pub const RUN_FAILED_TYPE: &str = "loops.run_failed";
/// The engine paused the loop after three failed runs.
pub const AUTO_PAUSED_TYPE: &str = "loops.auto_paused";
/// The loop stopped because its owner (or its grant) lost a permission.
pub const PERMISSION_REVOKED_TYPE: &str = "loops.permission_revoked";

const CHANNELS: &[Channel] = &[
    Channel::InApp,
    Channel::EmailImmediate,
    Channel::EmailDigest,
];

/// The Loops Inbox types, registered by the shell adapter before its registry is built.
#[must_use]
pub fn inbox_types() -> Vec<InboxTypeSpec> {
    let spec = |id, severity, resolve_on| InboxTypeSpec {
        id,
        class: InboxClass::Alert,
        severity,
        lifecycle: Lifecycle::Event,
        group_key: None,
        default_channels: CHANNELS,
        resolve_on,
        rate_limit_per_hour: 20,
        done_allowed: true,
    };
    vec![
        spec(RUN_FAILED_TYPE, Severity::Warn, &[]),
        spec(AUTO_PAUSED_TYPE, Severity::Bad, &[LOOP_RESUMED]),
        spec(PERMISSION_REVOKED_TYPE, Severity::Bad, &[LOOP_RESUMED]),
    ]
}

/// The describers of the Loops events the Inbox listens to.
#[must_use]
pub fn inbox_describers() -> Vec<(&'static str, Arc<dyn InboxDescriber>)> {
    vec![
        (RUN_FAILED, Arc::new(RunFailed) as Arc<dyn InboxDescriber>),
        (LOOP_PAUSED, Arc::new(Paused) as Arc<dyn InboxDescriber>),
    ]
}

fn payload<T: DeserializeOwned>(event: &EventView) -> Option<T> {
    serde_json::from_value(event.payload.clone()).ok()
}

/// The owner first, then the alert recipients, each once.
fn recipients(owner: Option<Uuid>, alerts: &[Uuid]) -> Vec<UserId> {
    let mut all: Vec<Uuid> = Vec::new();
    for id in owner.into_iter().chain(alerts.iter().copied()) {
        if !all.contains(&id) {
            all.push(id);
        }
    }
    all.into_iter().map(UserId::from_uuid).collect()
}

struct RunFailed;

impl InboxDescriber for RunFailed {
    fn describe(&self, event: &EventView) -> Vec<InboxDraft> {
        if event.event_type != RUN_FAILED {
            return Vec::new();
        }
        let Some(run) = payload::<RunEventV2>(event) else {
            return Vec::new();
        };
        // Test runs never reach the Inbox; only a run that failed or timed out does.
        if run.mode != RunMode::Normal
            || !matches!(run.status, RunStatus::Failed | RunStatus::TimedOut)
        {
            return Vec::new();
        }
        let who = recipients(run.owner_id, &run.alert_recipients);
        if who.is_empty() {
            return Vec::new();
        }
        let class = run.error_class.unwrap_or(ErrorClass::ExecutorError);
        let verb = if run.status == RunStatus::TimedOut {
            "timed out"
        } else {
            "failed"
        };
        vec![InboxDraft {
            project_id: None,
            type_id: RUN_FAILED_TYPE.to_owned(),
            recipients: who,
            subject_ref: Some(event.subject_ref.clone()),
            source_ref: Some(run.run_ref.clone()),
            title: format!(
                "Run [[{}]] of [[{}]] {verb} ({class})",
                run.run_ref, run.loop_key
            ),
            body_md: String::new(),
            due_at: None,
            group_vars: Default::default(),
            primary_action: PrimaryAction::Open,
            dedupe_key: Some(format!("{RUN_FAILED_TYPE}:{}", run.run_ref)),
            test: false,
        }]
    }
}

struct Paused;

impl InboxDescriber for Paused {
    fn describe(&self, event: &EventView) -> Vec<InboxDraft> {
        if event.event_type != LOOP_PAUSED {
            return Vec::new();
        }
        let Some(paused) = payload::<LoopPausedV2>(event) else {
            return Vec::new();
        };
        let key = &event.subject_ref;
        let (type_id, title) = match paused.cause {
            PauseCause::AutoFailures => (
                AUTO_PAUSED_TYPE,
                format!("[[{key}]] was paused after 3 failed runs"),
            ),
            PauseCause::PermissionRevoked => (
                PERMISSION_REVOKED_TYPE,
                format!("[[{key}]] stopped: its owner lost access to what it uses"),
            ),
            // A person's pause or an admin's freeze needs no alert.
            PauseCause::Manual | PauseCause::Frozen | PauseCause::Moving => return Vec::new(),
        };
        // The owner is on every loop event as a facet; the payload carries it from this build on.
        let owner = paused.owner_id.or_else(|| {
            event
                .facets
                .as_ref()?
                .get("owner")?
                .as_str()?
                .parse::<Uuid>()
                .ok()
        });
        let who = recipients(owner, &paused.alert_recipients);
        if who.is_empty() {
            return Vec::new();
        }
        vec![InboxDraft {
            project_id: None,
            type_id: type_id.to_owned(),
            recipients: who,
            subject_ref: Some(key.clone()),
            source_ref: None,
            title,
            body_md: String::new(),
            due_at: None,
            group_vars: Default::default(),
            primary_action: PrimaryAction::Open,
            // One item per pause: a later pause of the same loop raises a new one.
            dedupe_key: Some(format!("{type_id}:{key}:{}", event.occurred_at)),
            test: false,
        }]
    }
}

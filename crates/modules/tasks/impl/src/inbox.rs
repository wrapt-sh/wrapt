//! C14 event describers and type specs. Drafts name only keys; the shell authorizes delivery
//! and resolves old routing items before raising the new recipient's item in one transaction.
mod conditions;
pub use conditions::condition_checks;
use serde::de::DeserializeOwned;
use std::sync::Arc;
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_graph::events::UserMentionedV1;
use wrapt_shell_api::{
    Channel, EventView, InboxClass, InboxDescriber, InboxDraft, InboxTypeSpec, Lifecycle,
    PrimaryAction, Severity,
};
use wrapt_tasks_api::{
    CodeLinkStateChangedV1, DueSoonV1, OverdueV1, SuggestionEscalationDueV1,
    SuggestionReminderDueV1, SuggestionReroutedV1, TaskAssignedV1, TaskRestoredV1, TaskStatus,
    TaskSuggestedV1,
};

const PR_CLOSED_RESOLVE: &[&str] = &[
    "tasks.task.status_changed",
    "tasks.task.archived",
    "tasks.task.deleted",
    "tasks.code_link.attention_cleared",
];

const SUGGESTION_RESOLVE: &[&str] = &[
    "tasks.task.suggestion_accepted",
    "tasks.task.suggestion_dismissed",
    "tasks.task.deleted",
    "tasks.task.suggestion_rerouted",
];

/// The Tasks Inbox vocabulary, registered by the shell adapter before its registry is built.
#[must_use]
pub fn inbox_types() -> Vec<InboxTypeSpec> {
    [
        (
            "tasks.assigned",
            InboxClass::Assignment,
            Severity::Info,
            Lifecycle::Event,
            &[][..],
        ),
        (
            "tasks.suggested",
            InboxClass::ActionItem,
            Severity::Info,
            Lifecycle::Condition,
            SUGGESTION_RESOLVE,
        ),
        (
            "tasks.mentioned",
            InboxClass::Mention,
            Severity::Info,
            Lifecycle::Event,
            &[][..],
        ),
        (
            "tasks.suggestion_reminder",
            InboxClass::ActionItem,
            Severity::Warn,
            Lifecycle::Condition,
            SUGGESTION_RESOLVE,
        ),
        (
            "tasks.suggestion_escalation",
            InboxClass::ActionItem,
            Severity::Warn,
            Lifecycle::Condition,
            SUGGESTION_RESOLVE,
        ),
        (
            "tasks.due_soon",
            InboxClass::Alert,
            Severity::Info,
            Lifecycle::Condition,
            &["tasks.task.due_cleared", "tasks.task.overdue"][..],
        ),
        (
            "tasks.overdue",
            InboxClass::Alert,
            Severity::Warn,
            Lifecycle::Condition,
            &["tasks.task.due_cleared"][..],
        ),
        (
            "tasks.pr_closed_unmerged",
            InboxClass::ActionItem,
            Severity::Info,
            Lifecycle::Condition,
            PR_CLOSED_RESOLVE,
        ),
    ]
    .into_iter()
    .map(
        |(id, class, severity, lifecycle, resolve_on)| InboxTypeSpec {
            id,
            class,
            severity,
            lifecycle,
            group_key: (id == "tasks.pr_closed_unmerged")
                .then_some("tasks.pr_closed_unmerged:{task}"),
            default_channels: if lifecycle == Lifecycle::Event {
                &[Channel::InApp, Channel::EmailImmediate]
            } else {
                &[Channel::InApp]
            },
            resolve_on,
            rate_limit_per_hour: 20,
            done_allowed: lifecycle == Lifecycle::Event,
        },
    )
    .collect()
}

/// One pure describer for each Tasks notice event and description mentions from the graph.
#[must_use]
pub fn inbox_describers() -> Vec<(&'static str, Arc<dyn InboxDescriber>)> {
    [
        "tasks.task.assigned",
        "tasks.task.suggested",
        "tasks.task.suggestion_rerouted",
        "tasks.task.restored",
        "tasks.task.suggestion_reminder_due",
        "tasks.task.suggestion_escalation_due",
        "tasks.task.due_soon",
        "tasks.task.overdue",
        "tasks.code_link.state_changed",
        "graph.user.mentioned",
    ]
    .into_iter()
    .map(|kind| (kind, Arc::new(TaskNotice(kind)) as Arc<dyn InboxDescriber>))
    .collect()
}
struct TaskNotice(&'static str);
fn payload<T: DeserializeOwned>(ev: &EventView) -> Option<T> {
    serde_json::from_value(ev.payload.clone()).ok()
}

impl InboxDescriber for TaskNotice {
    fn describe(&self, ev: &EventView) -> Vec<InboxDraft> {
        if ev.event_type != self.0
            || !matches!(
                crate::repo::parse_key(&ev.subject_ref.to_string()),
                Some(crate::repo::Which::Number(_))
            )
        {
            return Vec::new();
        }
        notice(ev).into_iter().collect()
    }
}
fn notice(ev: &EventView) -> Option<InboxDraft> {
    let key = &ev.subject_ref;
    let (kind, recipient, title, date): (&str, Uuid, String, Option<wrapt_core::Date>) =
        match ev.event_type.as_str() {
            "tasks.task.assigned" => {
                let p: TaskAssignedV1 = payload(ev)?;
                let user = p.to.filter(|id| *id != ev.actor.user_id().as_uuid())?;
                ("assigned", user, format!("You were assigned {key}"), None)
            }
            "tasks.task.suggested" => {
                let p: TaskSuggestedV1 = payload(ev)?;
                if p.snapshot.status != TaskStatus::Suggested {
                    return None;
                }
                (
                    "suggested",
                    p.assignee_hint.or(p.owner_hint)?,
                    format!("Suggestion {key} needs triage"),
                    None,
                )
            }
            "tasks.task.suggestion_rerouted" => {
                let p: SuggestionReroutedV1 = payload(ev)?;
                let status = p
                    .status
                    .or_else(|| ev.facets.as_ref()?.get("status")?.as_str()?.parse().ok());
                if status.is_some_and(|s| s != TaskStatus::Suggested) {
                    return None;
                }
                (
                    "suggested",
                    p.current?,
                    format!("Suggestion {key} needs triage"),
                    None,
                )
            }
            "tasks.task.restored" => {
                let p: TaskRestoredV1 = payload(ev)?;
                if p.status != TaskStatus::Suggested {
                    return None;
                }
                (
                    "suggested",
                    p.assignee_hint.or(p.owner_hint)?,
                    format!("Suggestion {key} needs triage"),
                    None,
                )
            }
            "tasks.task.suggestion_reminder_due" => {
                let p: SuggestionReminderDueV1 = payload(ev)?;
                (
                    "suggestion_reminder",
                    p.recipient?,
                    format!("Reminder to triage {key}"),
                    None,
                )
            }
            "tasks.task.suggestion_escalation_due" => {
                let p: SuggestionEscalationDueV1 = payload(ev)?;
                (
                    "suggestion_escalation",
                    p.recipient?,
                    format!("Suggestion {key} needs attention"),
                    None,
                )
            }
            "tasks.task.due_soon" => {
                let p: DueSoonV1 = payload(ev)?;
                (
                    "due_soon",
                    p.assignee_id,
                    format!("{key} is due soon"),
                    Some(p.due_date),
                )
            }
            "tasks.task.overdue" => {
                let p: OverdueV1 = payload(ev)?;
                (
                    "overdue",
                    p.assignee_id,
                    format!("{key} is overdue"),
                    Some(p.due_date),
                )
            }
            "tasks.code_link.state_changed" => {
                let p: CodeLinkStateChangedV1 = payload(ev)?;
                let facets = ev.facets.as_ref()?;
                // Raised only for the pull request that made the task-level predicate true,
                // for the task's assignee; nobody when unassigned (plan D8).
                if !p.closed_unmerged_notice || p.kind != "pr" || p.to != "closed" {
                    return None;
                }
                let assignee = facets.get("assignee_id")?.as_str()?.parse::<Uuid>().ok()?;
                (
                    "pr_closed_unmerged",
                    assignee,
                    format!(
                        "PR #{} in {} was closed without merging",
                        p.number?, p.repo_full_name
                    ),
                    None,
                )
            }
            "graph.user.mentioned" => {
                let p: UserMentionedV1 = payload(ev)?;
                if p.field != "description" || p.user_id == ev.actor.user_id().as_uuid() {
                    return None;
                }
                (
                    "mentioned",
                    p.user_id,
                    format!("You were mentioned in {key}"),
                    None,
                )
            }
            _ => return None,
        };
    let mut dedupe = format!("{kind}:{}", ev.subject_id);
    if let Some(date) = date {
        dedupe.push_str(&format!(":{date}"));
    }
    let mut group_vars = std::collections::BTreeMap::new();
    if kind == "pr_closed_unmerged" {
        group_vars.insert("task".to_owned(), ev.subject_id.to_string());
    }
    Some(InboxDraft {
        // None: the producing event's project (the task's, on its envelope), ADR-0112.
        project_id: None,
        type_id: format!("tasks.{kind}"),
        recipients: vec![UserId::from_uuid(recipient)],
        subject_ref: Some(key.clone()),
        source_ref: None,
        title,
        body_md: String::new(),
        due_at: None,
        group_vars,
        primary_action: PrimaryAction::Open,
        dedupe_key: Some(dedupe),
        test: false,
    })
}

//! One permanent activity entry per marked event; field diffs stay lossless in `data`.

use serde::de::DeserializeOwned;
use wrapt_events::{ActivityDescriber, ActivityDraft, Event};
use wrapt_tasks_api::{
    CodeLinkAddedV1, CodeLinkRemovedV1, CodeLinkStateChangedV1, ParentChangedV1, RelationAddedV1,
    RelationRemovedV1, SuggestionAcceptedV1, SuggestionDismissedV1, TaskArchivedV1, TaskCreatedV1,
    TaskDeletedV1, TaskRestoredV1, TaskSuggestedV1, TaskUnarchivedV1, TaskUpdatedV1,
    VisibilityChangedV1,
};

pub(crate) struct TaskDescriber;

fn one<T: DeserializeOwned>(event: &Event, kind: &str, verb: &str) -> Vec<ActivityDraft> {
    if serde_json::from_value::<T>(event.payload.clone()).is_err() {
        return Vec::new();
    }
    vec![ActivityDraft::new(
        kind,
        format!("{verb} [[{}]]", event.subject.reference),
        event.payload.clone(),
    )]
}

/// Every `target_id` a tool-link change names in its `from` or `to` object, sorted and
/// deduplicated, so the entry is rechecked against the target's live ACL (plan D6).
fn link_targets(payload: &serde_json::Value) -> Vec<uuid::Uuid> {
    let mut ids: Vec<uuid::Uuid> = payload
        .get("changes")
        .and_then(serde_json::Value::as_object)
        .into_iter()
        .flat_map(|changes| changes.values())
        .flat_map(|change| [change.get("from"), change.get("to")])
        .flatten()
        .filter_map(|side| side.get("target_id")?.as_str()?.parse().ok())
        .collect();
    ids.sort_unstable();
    ids.dedup();
    ids
}

/// `drafts` with every tool-link target the event names in `related_ids` (plan D6).
fn with_link_targets(event: &Event, drafts: Vec<ActivityDraft>) -> Vec<ActivityDraft> {
    let targets = link_targets(&event.payload);
    if targets.is_empty() {
        return drafts;
    }
    drafts
        .into_iter()
        .map(|d| d.related(targets.clone()))
        .collect()
}

impl ActivityDescriber for TaskDescriber {
    fn describe(&self, event: &Event) -> Vec<ActivityDraft> {
        match event.event_type.as_str() {
            "tasks.task.created" => one::<TaskCreatedV1>(event, "created", "Created"),
            "tasks.task.suggested" => one::<TaskSuggestedV1>(event, "suggested", "Suggested"),
            "tasks.task.updated" => with_link_targets(event, updated(event)),
            "tasks.code_link.added" => code_link_added(event),
            "tasks.code_link.state_changed" => code_link_state_changed(event),
            "tasks.code_link.removed" => code_link_removed(event),
            "tasks.task.suggestion_accepted" => {
                one::<SuggestionAcceptedV1>(event, "suggestion_accepted", "Accepted")
            }
            "tasks.task.suggestion_dismissed" => {
                one::<SuggestionDismissedV1>(event, "suggestion_dismissed", "Dismissed")
            }
            "tasks.task.visibility_changed" => {
                one::<VisibilityChangedV1>(event, "visibility_changed", "Changed visibility of")
            }
            "tasks.task.archived" => one::<TaskArchivedV1>(event, "archived", "Archived"),
            "tasks.task.unarchived" => one::<TaskUnarchivedV1>(event, "unarchived", "Unarchived"),
            "tasks.task.deleted" => one::<TaskDeletedV1>(event, "deleted", "Deleted"),
            "tasks.task.restored" => one::<TaskRestoredV1>(event, "restored", "Restored"),
            "tasks.relation.added" => {
                let Ok(payload) = serde_json::from_value::<RelationAddedV1>(event.payload.clone())
                else {
                    return Vec::new();
                };
                vec![
                    ActivityDraft::new(
                        "relation_added",
                        format!(
                            "Added a relation from [[{}]] to [[{}]]",
                            event.subject.reference, payload.target
                        ),
                        event.payload.clone(),
                    )
                    .related([payload.target_id]),
                ]
            }
            "tasks.relation.removed" => {
                let Ok(payload) =
                    serde_json::from_value::<RelationRemovedV1>(event.payload.clone())
                else {
                    return Vec::new();
                };
                vec![
                    ActivityDraft::new(
                        "relation_removed",
                        format!(
                            "Removed a relation from [[{}]] to [[{}]]",
                            event.subject.reference, payload.target
                        ),
                        event.payload.clone(),
                    )
                    .related([payload.target_id]),
                ]
            }
            "tasks.task.parent_changed" => {
                let Ok(payload) = serde_json::from_value::<ParentChangedV1>(event.payload.clone())
                else {
                    return Vec::new();
                };
                let mut related: Vec<_> = payload
                    .previous_id
                    .into_iter()
                    .chain(payload.current_id)
                    .collect();
                related.sort_unstable();
                related.dedup();
                vec![
                    ActivityDraft::new(
                        "parent_changed",
                        format!("Changed parent of [[{}]]", event.subject.reference),
                        event.payload.clone(),
                    )
                    .related(related),
                ]
            }
            _ => Vec::new(),
        }
    }
}

fn status_label(status: &str) -> &str {
    match status {
        "backlog" => "Backlog",
        "todo" => "To do",
        "in_progress" => "In progress",
        "in_review" => "In review",
        "done" => "Done",
        "canceled" => "Canceled",
        "suggested" => "Suggested",
        other => other,
    }
}

/// "PR #418" or "branch t-205/slug".
fn what(kind: &str, number: Option<i64>, branch: Option<&str>) -> String {
    match (kind, number, branch) {
        ("pr", Some(n), _) => format!("PR #{n}"),
        (_, _, Some(b)) => format!("branch {b}"),
        _ => "code".to_owned(),
    }
}

fn updated(event: &Event) -> Vec<ActivityDraft> {
    let Ok(payload) = serde_json::from_value::<TaskUpdatedV1>(event.payload.clone()) else {
        return Vec::new();
    };
    let summary = match (&payload.cause, payload.changes.get("status")) {
        (Some(cause), Some(change)) => {
            let to = change.to.as_str().unwrap_or_default();
            let target = what("pr", cause.number, cause.branch.as_deref());
            let verb = match cause.event.as_str() {
                "branch_created" => "created",
                "opened" => "opened",
                "ready_for_review" => "marked ready for review",
                "review_requested" => "had a review requested",
                "merged" => "merged",
                "linked" => "linked",
                "reconciled" => "synced",
                other => other,
            };
            let who = cause
                .by_handle
                .as_deref()
                .or(cause.by_login.as_deref())
                .map(|w| format!(" by {w}"));
            format!(
                "Moved to {}: {target} {verb} in {}{}",
                status_label(to),
                cause.repo_full_name,
                who.unwrap_or_default()
            )
        }
        _ => format!("Updated [[{}]]", event.subject.reference),
    };
    vec![ActivityDraft::new(
        "updated",
        summary,
        event.payload.clone(),
    )]
}

fn code_link_added(event: &Event) -> Vec<ActivityDraft> {
    let Ok(p) = serde_json::from_value::<CodeLinkAddedV1>(event.payload.clone()) else {
        return Vec::new();
    };
    let l = &p.link;
    vec![ActivityDraft::new(
        "code_link_added",
        format!(
            "Linked {} in {}",
            what(&l.kind, l.number, l.branch.as_deref()),
            l.repo_full_name
        ),
        event.payload.clone(),
    )]
}

fn code_link_state_changed(event: &Event) -> Vec<ActivityDraft> {
    let Ok(p) = serde_json::from_value::<CodeLinkStateChangedV1>(event.payload.clone()) else {
        return Vec::new();
    };
    let subject = what(&p.kind, p.number, p.branch.as_deref());
    let summary = match p.to.as_str() {
        "merged" => match &p.base_ref {
            Some(base) => {
                return vec![ActivityDraft::new(
                    "code_link_state_changed",
                    format!("{subject} merged into {base}"),
                    event.payload.clone(),
                )];
            }
            None => format!("{subject} merged"),
        },
        "closed" => format!("{subject} closed without merging"),
        "open" => format!("{subject} is open"),
        "draft" => format!("{subject} is a draft"),
        "deleted" => format!("{subject} deleted"),
        other => format!("{subject} is {other}"),
    };
    vec![ActivityDraft::new(
        "code_link_state_changed",
        format!("{summary} in {}", p.repo_full_name),
        event.payload.clone(),
    )]
}

fn code_link_removed(event: &Event) -> Vec<ActivityDraft> {
    let Ok(p) = serde_json::from_value::<CodeLinkRemovedV1>(event.payload.clone()) else {
        return Vec::new();
    };
    vec![ActivityDraft::new(
        "code_link_removed",
        format!(
            "Unlinked {} in {}",
            what(&p.kind, p.number, p.branch.as_deref()),
            p.repo_full_name
        ),
        event.payload.clone(),
    )]
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use serde_json::{Value, json};

    fn updated(payload: &Value) -> Event {
        serde_json::from_value(json!({
            "id": "0192d3c5-7a1e-7c3b-9f0e-2b4c6d8e0a11",
            "type": "tasks.task.updated",
            "schema_version": 1,
            "occurred_at": "2026-10-20T13:06:11.402Z",
            "actor": {"type": "user", "user_id": "0192d3c5-7a1e-7c3b-9f0e-2b4c6d8e0a01"},
            "subject": {"ref": "T-205", "id": "0192d3c5-7a1e-7c3b-9f0e-2b4c6d8e0a03", "version": 13},
            "payload": payload,
            "facets": null,
            "causation_id": null,
            "correlation_id": "0192d3c5-7a1e-7c3b-9f0e-2b4c6d8e0a05",
            "client_key": null,
            "traceparent": null,
            "acl": {"visibility": "org", "principals": [], "data_class": null},
            "feed_seq": 1
        }))
        .unwrap()
    }

    #[test]
    fn a_link_change_names_its_target_in_related_ids() {
        let target = "0192d3c5-7a1e-7c3b-9f0e-2b4c6d8e0b01";
        let other = "0192d3c5-7a1e-7c3b-9f0e-2b4c6d8e0b02";
        let event = updated(&json!({"changes": {
            "links": {
                "from": {"linked": false, "target_id": other},
                "to": {"linked": true, "kind": "about", "target": "TH-1", "target_id": target}
            },
            "status": {"from": "todo", "to": "doing"}
        }}));
        let drafts = TaskDescriber.describe(&event);
        assert_eq!(drafts.len(), 1);
        let mut want: Vec<uuid::Uuid> = vec![target.parse().unwrap(), other.parse().unwrap()];
        want.sort_unstable();
        assert_eq!(drafts[0].related_ids, want);
    }

    #[test]
    fn an_update_without_link_changes_keeps_related_ids_empty() {
        let event = updated(&json!({"changes": {"status": {"from": "todo", "to": "doing"}}}));
        let drafts = TaskDescriber.describe(&event);
        assert_eq!(drafts.len(), 1);
        assert!(drafts[0].related_ids.is_empty());
    }
}

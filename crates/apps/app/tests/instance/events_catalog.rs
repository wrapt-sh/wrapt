//! `wrapt_app::events::static_catalog` (KR10b D23): the registered event types, composed from
//! code alone. No database: the pool behind the app never connects.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support::build::of_this_build;
use wrapt_app::events::{static_catalog, to_json};

#[tokio::test]
async fn the_catalog_lists_the_types_of_the_modules_without_connecting() {
    let catalog = static_catalog().await.unwrap();
    let find = |t: &str| {
        catalog
            .iter()
            .find(|i| i.event_type == t)
            .unwrap_or_else(|| panic!("`{t}` is not in the catalog"))
    };
    let tasks = of_this_build(&[
        "tasks.task.created",
        "tasks.task.suggested",
        "tasks.task.updated",
        "tasks.task.status_changed",
        "tasks.task.assigned",
        "tasks.task.suggestion_accepted",
        "tasks.task.suggestion_dismissed",
        "tasks.task.suggestion_rerouted",
        "tasks.task.visibility_changed",
        "tasks.task.archived",
        "tasks.task.unarchived",
        "tasks.task.deleted",
        "tasks.task.restored",
        "tasks.task.suggestion_reminder_due",
        "tasks.task.suggestion_escalation_due",
        "tasks.task.due_soon",
        "tasks.task.overdue",
        "tasks.task.due_cleared",
        "tasks.relation.added",
        "tasks.relation.removed",
        "tasks.task.parent_changed",
    ]);
    for event_type in tasks {
        let info = find(event_type);
        assert_eq!(info.module, "tasks");
        assert_eq!(info.versions.len(), 1);
        assert_eq!(info.newest_version, 1);
    }
    for event_type in [
        "threads.thread.queued",
        "threads.thread.status_changed",
        "threads.thread.suspended",
        "threads.thread.resumed",
        "threads.thread.finished",
        "threads.thread.updated",
        "threads.thread.handover_requested",
        "threads.thread.handover_declined",
        "threads.thread.handed_over",
        "threads.thread.driver_changed",
        "threads.message.posted",
        "threads.approval.resolved",
        "threads.thread.contained",
        "threads.thread.provisioned",
        "threads.thread.waiting_for_reply",
        "threads.thread.ttl_warning",
        "threads.pr.linked",
        "threads.runner.changed",
        "threads.subagent.started",
        "threads.subagent.finished",
    ] {
        let info = find(event_type);
        assert_eq!(info.module, "threads");
        assert_eq!(info.versions.len(), 1);
        assert_eq!(info.newest_version, 1);
    }
    // TC5: `threads.approval.requested` gained version 2 (`kind` can be `plan`); OS5c-1:
    // `threads.thread.created` and `threads.bucket.removed` gained version 2 (`agent` can be
    // `opencode`). Version 1 is upcast.
    for event_type in [
        "threads.approval.requested",
        "threads.thread.created",
        "threads.bucket.removed",
    ] {
        let info = find(event_type);
        assert_eq!(info.module, "threads");
        assert_eq!(info.versions.len(), 2, "{event_type}");
        assert_eq!(info.newest_version, 2, "{event_type}");
    }
    // PJ8f: the Threads projects moved to the registry; their event types are retired.
    for event_type in [
        "threads.project.created",
        "threads.project.updated",
        "threads.project.archived",
    ] {
        assert!(
            catalog.iter().all(|i| i.event_type != event_type),
            "`{event_type}` is still registered"
        );
    }
    // the shell's two event modules (SV8a D14)
    for (event_type, module) in [
        ("inbox.item.created", "inbox"),
        ("inbox.item.done", "inbox"),
        ("inbox.item.snoozed", "inbox"),
        ("inbox.item.resolved", "inbox"),
        ("inbox.item.reopened", "inbox"),
        ("comments.comment.created", "comments"),
        ("comments.comment.edited", "comments"),
        ("comments.comment.deleted", "comments"),
    ] {
        assert_eq!(find(event_type).module, module, "{event_type}");
    }
    let graph: Vec<&str> = catalog
        .iter()
        .map(|i| &*i.event_type)
        .filter(|t| t.starts_with("graph."))
        .collect();
    assert!(!graph.is_empty(), "the graph.* types are registered");
    assert!(graph.contains(&"graph.link.created"), "{graph:?}");
    // sorted by type, one JSON entry per type and version
    let types: Vec<&str> = catalog.iter().map(|i| &*i.event_type).collect();
    let mut sorted = types.clone();
    sorted.sort_unstable();
    assert_eq!(types, sorted);
    let json: serde_json::Value = serde_json::from_str(&to_json(&catalog)).unwrap();
    let entries = json.as_array().unwrap();
    assert_eq!(
        entries.len(),
        catalog.iter().map(|i| i.versions.len()).sum::<usize>()
    );
    assert!(
        entries.iter().all(|e| e["schema"].is_object()
            && e["version"].is_u64()
            && e["event_type"].is_string())
    );
}

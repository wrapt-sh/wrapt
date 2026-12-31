//! The Threads event catalog and activity lines (plan D18): every emitted payload matches its
//! exported schema, and only created, finished and handed over make activity entries.

use serde_json::{Value, json};
use sqlx::Row;
use wrapt_events::{Event, Events};

use crate::support::*;

fn envelope(event_type: &str, payload: Value) -> Event {
    let mut envelope = json!({
        "id":"019a0000-0000-7000-8000-000000000002","type":event_type,"schema_version":1,
        "occurred_at":"2026-10-25T12:00:00Z",
        "actor":{"type":"system","user_id":"00000000-0000-7000-8000-000000000001","component":"threads.fixture"},
        "subject":{"ref":"TH-7","id":"019a0000-0000-7000-8000-000000000007","version":2},
        "payload":null,"facets":null,"causation_id":null,
        "correlation_id":"019a0000-0000-7000-8000-000000000003","client_key":null,
        "traceparent":null,
        "acl":{"visibility":"org","principals":[],"data_class":null},"feed_seq":0
    });
    envelope["payload"] = payload;
    serde_json::from_value(envelope).unwrap()
}

#[test]
fn the_catalog_has_thirty_four_events_and_five_activity_types() {
    let events = Events::builder()
        .module(wrapt_threads::module_events())
        .build()
        .unwrap();
    let catalog = events.catalog();
    assert_eq!(catalog.len(), 34);
    let activity: Vec<_> = catalog
        .iter()
        .filter(|e| e.activity)
        .map(|e| &*e.event_type)
        .collect();
    assert_eq!(
        activity,
        [
            "threads.pr.linked",
            "threads.thread.created",
            "threads.thread.failed",
            "threads.thread.finished",
            "threads.thread.handed_over"
        ]
    );
    for info in catalog {
        assert_eq!(info.module, "threads");
        // TC5: `threads.approval.requested` has version 2 (`kind` can be `plan`); OS5c-1:
        // `threads.thread.created` and `threads.bucket.removed` have version 2 (`agent` can be
        // `opencode`). Version 1 is upcast unchanged.
        let expected = if matches!(
            &*info.event_type,
            "threads.approval.requested" | "threads.thread.created" | "threads.bucket.removed"
        ) {
            (2, 2)
        } else {
            (1, 1)
        };
        assert_eq!((info.versions.len(), info.newest_version), expected);
    }
}

#[test]
fn activity_lines_use_refs_and_keep_the_payload() {
    let describer = wrapt_threads::module_events().describer.unwrap();
    let created = json!({"number":7,"title":"Fictional title","kind":"interactive","agent":"claude",
        "model":"claude-opus-5-5","owner_id":"019a0000-0000-7000-8000-000000000001","task":null,
        "status":"provisioning","private":false,"sources":["tasks"]});
    let entries = describer.describe(&envelope("threads.thread.created", created.clone()));
    assert_eq!(entries.len(), 1);
    assert!(entries[0].summary.contains("[[TH-7]]"));
    assert!(
        !entries[0].summary.contains("Fictional"),
        "refs, not titles"
    );
    assert_eq!(entries[0].data, created);
    let finished = json!({"by":null,"has_result":true,"forced":false});
    assert_eq!(
        describer
            .describe(&envelope("threads.thread.finished", finished))
            .len(),
        1
    );
    let handed = json!({"handover_id":"019a0000-0000-7000-8000-000000000009",
        "from_user":"019a0000-0000-7000-8000-000000000001",
        "to_user":"019a0000-0000-7000-8000-000000000002"});
    assert_eq!(
        describer
            .describe(&envelope("threads.thread.handed_over", handed))
            .len(),
        1
    );
    // A failure is an activity line too (D18), with the refs only, never the detail.
    let failed = describer.describe(&envelope(
        "threads.thread.failed",
        json!({"failure_class":"boot","detail":"the machine did not boot","title":"Fictional title"}),
    ));
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0].kind, "failed");
    assert!(failed[0].summary.contains("[[TH-7]]"));
    assert!(!failed[0].summary.contains("Fictional"));
    // A linked PR is an activity line with the ref only.
    let linked = describer.describe(&envelope(
        "threads.pr.linked",
        json!({"pr_id":"019a0000-0000-7000-8000-00000000000a","repo":"acme/app","number":42,
            "url":"https://github.example/acme/app/pull/42","state":"open","by":null}),
    ));
    assert_eq!(linked.len(), 1);
    assert_eq!(linked[0].kind, "pr_linked");
    assert!(linked[0].summary.contains("[[TH-7]]"));
    // Malformed payloads and non-activity events make no entry.
    for (name, payload) in [
        ("threads.thread.created", json!({"title": 7})),
        (
            "threads.thread.status_changed",
            json!({"from":"queued","to":"provisioning"}),
        ),
        ("threads.thread.updated", json!({"changes":{}})),
        ("threads.thread.unknown", json!({})),
    ] {
        assert!(
            describer.describe(&envelope(name, payload)).is_empty(),
            "{name}"
        );
    }
}

#[tokio::test]
async fn every_emitted_payload_matches_its_schema() {
    let fx = Fx::new().await;
    let t = fx.start("work").await;
    let key = t.summary.key.clone();
    let owner = fx.cx(member(1));
    fx.service.suspend(&owner, &key, None).await.unwrap();
    fx.report_sandbox(&key, "suspended_hot").await;
    fx.service.resume(&owner, &key, None).await.unwrap();
    fx.service
        .update(
            &owner,
            &key,
            wrapt_threads_api::ThreadPatch {
                private: Some(true),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    fx.service
        .finish(
            &owner,
            &key,
            wrapt_threads_api::FinishThread {
                force: true,
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    let events = Events::builder()
        .module(wrapt_threads::module_events())
        .build()
        .unwrap();
    let catalog = events.catalog();
    let rows = sqlx::query("SELECT type, payload FROM events.outbox WHERE module = 'threads'")
        .fetch_all(fx.test.admin())
        .await
        .unwrap();
    assert!(rows.len() >= 6);
    for row in rows {
        let event_type: String = row.get("type");
        let payload: Value = row.get("payload");
        let info = catalog.iter().find(|i| i.event_type == event_type).unwrap();
        let schema = info.versions[0].schema.clone().to_value();
        let validator = jsonschema::validator_for(&schema).unwrap();
        assert!(
            validator.is_valid(&payload),
            "{event_type}: {payload} -> {:?}",
            validator
                .iter_errors(&payload)
                .map(|e| e.to_string())
                .collect::<Vec<_>>()
        );
    }
}

async fn created_payload(fx: &Fx, number: i64) -> Value {
    let rows = fx.events("threads.thread.created").await;
    let row = rows
        .iter()
        .find(|r| r.get::<String, _>("subject_ref") == format!("TH-{number}"))
        .expect("a created event");
    row.get("payload")
}

#[tokio::test]
async fn created_is_v2_and_lists_every_installed_module_none_for_a_guest() {
    // Plan B6: `sources` stays in the v1 payload (removing it would break the contract); it now
    // lists every installed module, and none for a guest. `project_id` is additive.
    let fx = Fx::new().await;
    fx.start("member work").await;
    fx.service
        .create(&fx.cx(guest(3)), start_input("guest work"))
        .await
        .unwrap();
    let project = fx.pproject("App", &[("acme/app", "main")]).await;
    fx.service
        .create(
            &fx.cx(member(1)),
            input(json!({"goal": "in a project", "project": project})),
        )
        .await
        .unwrap();
    let member_payload = created_payload(&fx, 1).await;
    // V1 lists the sources v1 knew; Boards (added later) is not in the v1 payload.
    assert_eq!(
        member_payload["sources"],
        json!(["notes", "tasks", "crm", "revenue"])
    );
    // No project named: the thread starts in the first project.
    assert_eq!(
        member_payload["project_id"],
        json!(wrapt_projects_api::DEFAULT_PROJECT_ID.to_string())
    );
    assert_eq!(created_payload(&fx, 2).await["sources"], json!([]));
    assert_eq!(
        created_payload(&fx, 3).await["project_id"],
        json!(project.to_string())
    );
    let versions: Vec<i16> = sqlx::query_scalar(
        "SELECT DISTINCT schema_version FROM events.outbox WHERE type = 'threads.thread.created'",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    // Version 2 since OS5c-1 (`agent` can be `opencode`); the payload is otherwise the same.
    assert_eq!(versions, [2]);
}

//! The company timeline (CC4 F3, D11): items written by the `crm.timeline` consumer and the task
//! projection, the per-viewer read path with its hidden count, and the cross-company read.

use std::sync::Arc;

use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::Timestamp;
use wrapt_graph::{Access, LinkSource, NewLink};

use crate::support::{Fx, Script, cmd, member, user};

async fn company(fx: &Fx, name: &str, deal: bool) {
    let mut body = json!({"name": name});
    if deal {
        body["deal"] = json!({});
    }
    fx.service
        .create_company(&fx.cx(member(1)), cmd(body))
        .await
        .unwrap();
}

async fn kinds(fx: &Fx, company: &str) -> Vec<String> {
    let page = fx
        .service
        .timeline(&fx.cx(member(1)), company, &[], None, Some(200))
        .await
        .unwrap();
    let mut out: Vec<String> = page.items.iter().map(|i| i.kind.clone()).collect();
    out.sort();
    out
}

/// Inserts an item straight into the table, on behalf of a company.
async fn raw_item(fx: &Fx, company: &str, key: &str, kind: &str, at: &str, visible: Uuid) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO crm.timeline_item (id, company_id, occurred_at, kind, source_module, \
         visibility_ref, visibility_entity_id, dedupe_key, payload, updated_at) \
         SELECT $1, c.id, $2::timestamptz, $3, 'crm', 'X-1', $4, $5, '{}', now() \
         FROM crm.company c WHERE c.number = $6",
    )
    .bind(id)
    .bind(at)
    .bind(kind)
    .bind(visible)
    .bind(key)
    .bind(company.trim_start_matches("C-").parse::<i64>().unwrap())
    .execute(fx.test.admin())
    .await
    .unwrap();
    id
}

async fn company_id(fx: &Fx, number: i64) -> Uuid {
    sqlx::query_scalar("SELECT id FROM crm.company WHERE number = $1")
        .bind(number)
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn crm_events_become_items_once_and_point_at_their_own_company_or_deal() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    company(&fx, "Kestrel Robotics", true).await;
    fx.service
        .move_deal(&cx, "D-1", cmd(json!({"stage": "demo"})), None)
        .await
        .unwrap();
    fx.service
        .update_deal(&cx, "D-1", cmd(json!({"owner_id": user(2)})), None)
        .await
        .unwrap();
    fx.service
        .close_deal(
            &cx,
            "D-1",
            cmd(json!({"outcome": "lost", "reason": "No budget"})),
            None,
        )
        .await
        .unwrap();
    fx.service
        .reopen_deal(&cx, "D-1", cmd(json!({"stage": "contacted"})), None)
        .await
        .unwrap();
    fx.service
        .add_contact(
            &fx.cx(crate::support::pii_member(1)),
            "C-1",
            cmd(json!({"person": {"full_name": "Jonas Example", "emails": [{"email": "jonas@kestrel-robotics.example"}]}})),
        )
        .await
        .unwrap();
    fx.drain().await;
    // Closing and reopening move the deal between stages, so they are stage changes too.
    let want = [
        "crm.closed",
        "crm.contact_added",
        "crm.created",
        "crm.created",
        "crm.owner_changed",
        "crm.reopened",
        "crm.stage_changed",
        "crm.stage_changed",
        "crm.stage_changed",
    ];
    assert_eq!(kinds(&fx, "C-1").await, want);
    // A replay of the consumer's whole feed adds nothing.
    wrapt_testkit::events::replay(&fx.events, fx.test.db(), "crm.timeline")
        .await
        .unwrap();
    assert_eq!(kinds(&fx, "C-1").await, want);
    // Review M4: each CRM item points at its own company or deal, never at nothing.
    let rows = sqlx::query("SELECT kind, visibility_ref, subject_ref, deal_id IS NOT NULL AS has_deal FROM crm.timeline_item")
        .fetch_all(fx.test.admin())
        .await
        .unwrap();
    for r in &rows {
        let (reference, subject): (String, Option<String>) =
            (r.get("visibility_ref"), r.get("subject_ref"));
        assert!(reference == "C-1" || reference == "D-1", "{reference}");
        if r.get::<String, _>("kind") != "crm.contact_added" {
            assert_eq!(Some(reference.clone()), subject);
        }
        assert_eq!(r.get::<bool, _>("has_deal"), reference == "D-1");
    }
    let page = fx
        .service
        .timeline(&cx, "C-1", &["crm".into()], None, None)
        .await
        .unwrap();
    let stage = page
        .items
        .iter()
        .find(|i| i.kind == "crm.stage_changed" && i.payload["to_stage"] == "demo")
        .unwrap();
    assert_eq!(
        (stage.company.as_str(), stage.deal.as_deref()),
        ("C-1", Some("D-1"))
    );
    // The consumers keep a summary row; reconcile computes the same values (events carry the
    // database's time, which is ahead of the manual clock until it is moved).
    let rows: i64 = fx.scalar("SELECT count(*) FROM crm.company_summary").await;
    assert_eq!(rows, 1);
    fx.clock.set("2035-01-01T00:00:00Z".parse().unwrap());
    fx.run_job("crm.reconcile").await;
    let at: Option<Timestamp> =
        sqlx::query_scalar("SELECT last_activity_at FROM crm.company_summary")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert!(at.is_some());
}

#[tokio::test]
async fn task_events_and_note_links_become_items_and_an_unlink_removes_the_note() {
    let script = Arc::new(Script::default());
    let fx = Fx::with_tasks(script.tasks()).await;
    let cx = fx.cx(member(1));
    company(&fx, "Kestrel Robotics", true).await;
    fx.service
        .set_next_action(
            &cx,
            "D-1",
            cmd(json!({"kind": "follow_up", "due": "2026-11-03", "request_id": "r1"})),
        )
        .await
        .unwrap();
    // The task exists in Tasks' graph; the CRM writes `task.created` from its snapshot.
    let task = script.tasks.lock().unwrap().get("T-1").cloned().unwrap();
    fx.entity_as(
        task.id.as_uuid(),
        "T",
        1,
        "Follow-up: Kestrel Robotics",
        "org",
        &[],
    )
    .await;
    assert!(kinds(&fx, "C-1").await.contains(&"task.created".to_owned()));
    // Completion: the snapshot Tasks now reports is newer and done.
    let mut done = serde_json::to_value(&task).unwrap();
    done["status"] = json!("done");
    done["status_category"] = json!("completed");
    done["version"] = json!(2);
    done["completed_at"] = json!("2026-10-27T10:00:00Z");
    script
        .tasks
        .lock()
        .unwrap()
        .insert("T-1".into(), serde_json::from_value(done).unwrap());
    fx.run_job("crm.reconcile").await;
    // A task that is open and a second pass do not duplicate.
    fx.run_job("crm.reconcile").await;
    let all = kinds(&fx, "C-1").await;
    assert_eq!(
        all.iter().filter(|k| *k == "task.created").count(),
        1,
        "{all:?}"
    );
    assert_eq!(
        all.iter().filter(|k| *k == "task.completed").count(),
        1,
        "{all:?}"
    );
    // A note linked to the company, and then to the deal.
    let note = fx.entity("N", 7, "Call notes", "org", &[]).await;
    let company = company_id(&fx, 1).await;
    let mut tx = wrapt_db::Tx::begin(&fx.deps.db, wrapt_crm::SCHEMA, &fx.system_cx())
        .await
        .unwrap();
    let link = |kind: &str| NewLink {
        from: note,
        to: company,
        kind: kind.to_owned(),
        source: LinkSource::User,
        anchor: None,
    };
    fx.graph
        .link(&mut tx, Access::System, link("attached"))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    fx.drain().await;
    let notes = fx
        .service
        .timeline(&cx, "C-1", &["note".into()], None, None)
        .await
        .unwrap();
    assert_eq!(notes.items.len(), 1);
    assert_eq!(
        (
            notes.items[0].subject_ref.as_deref(),
            notes.items[0].kind.as_str()
        ),
        (Some("N-7"), "note.attached")
    );
    wrapt_testkit::events::replay(&fx.events, fx.test.db(), "crm.timeline")
        .await
        .unwrap();
    assert_eq!(
        fx.service
            .timeline(&cx, "C-1", &["note".into()], None, None)
            .await
            .unwrap()
            .items
            .len(),
        1
    );
    let mut tx = wrapt_db::Tx::begin(&fx.deps.db, wrapt_crm::SCHEMA, &fx.system_cx())
        .await
        .unwrap();
    fx.graph
        .unlink(
            &mut tx,
            Access::System,
            wrapt_graph::LinkKey {
                from: note,
                to: company,
                kind: "attached".into(),
                source: LinkSource::User,
                anchor: None,
            },
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    fx.drain().await;
    assert!(
        fx.service
            .timeline(&cx, "C-1", &["note".into()], None, None)
            .await
            .unwrap()
            .items
            .is_empty()
    );
}

#[tokio::test]
async fn the_kinds_filter_selects_groups() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    company(&fx, "Kestrel Robotics", true).await;
    fx.drain().await;
    let org = Uuid::now_v7();
    for (n, kind) in ["meeting.held", "task.created", "note.attached"]
        .iter()
        .enumerate()
    {
        raw_item(
            &fx,
            "C-1",
            &format!("k{n}"),
            kind,
            "2026-10-01T10:00:00Z",
            company_id(&fx, 1).await,
        )
        .await;
    }
    let _ = org;
    let by = |g: &'static [&'static str]| {
        let (fx, cx) = (&fx, cx.clone());
        async move {
            let g: Vec<String> = g.iter().map(|s| (*s).to_owned()).collect();
            let mut k: Vec<String> = fx
                .service
                .timeline(&cx, "C-1", &g, None, None)
                .await
                .unwrap()
                .items
                .into_iter()
                .map(|i| i.kind)
                .collect();
            k.sort();
            k
        }
    };
    assert_eq!(by(&["meeting"]).await, ["meeting.held"]);
    assert_eq!(
        by(&["task", "note"]).await,
        ["note.attached", "task.created"]
    );
    assert_eq!(by(&["crm"]).await, ["crm.created", "crm.created"]);
    assert_eq!(by(&[]).await.len(), 5);
    let bad: Vec<String> = vec!["emails".into()];
    assert!(
        fx.service
            .timeline(&cx, "C-1", &bad, None, None)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn cursor_paging_has_no_gaps_or_duplicates_when_items_arrive_between_pages() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    company(&fx, "Kestrel Robotics", false).await;
    let c = company_id(&fx, 1).await;
    // Five items, three of them at the same instant, so the id breaks the tie.
    let mut seeded = Vec::new();
    for (n, at) in [
        "2026-10-01T10:00:00Z",
        "2026-10-02T10:00:00Z",
        "2026-10-03T10:00:00Z",
        "2026-10-03T10:00:00Z",
        "2026-10-03T10:00:00Z",
    ]
    .iter()
    .enumerate()
    {
        seeded.push(raw_item(&fx, "C-1", &format!("s{n}"), "crm.created", at, c).await);
    }
    let first = fx
        .service
        .timeline(&cx, "C-1", &[], None, Some(2))
        .await
        .unwrap();
    assert_eq!(first.items.len(), 2);
    let cursor = first.next_cursor.clone().unwrap();
    // A newer and an older item arrive meanwhile.
    let newer = raw_item(
        &fx,
        "C-1",
        "newer",
        "crm.created",
        "2026-10-09T10:00:00Z",
        c,
    )
    .await;
    let older = raw_item(
        &fx,
        "C-1",
        "older",
        "crm.created",
        "2026-09-01T10:00:00Z",
        c,
    )
    .await;
    let mut seen: Vec<Uuid> = first.items.iter().map(|i| i.id).collect();
    let mut cursor = Some(cursor);
    while let Some(c) = cursor {
        let page = fx
            .service
            .timeline(&cx, "C-1", &[], Some(&c), Some(2))
            .await
            .unwrap();
        seen.extend(page.items.iter().map(|i| i.id));
        cursor = page.next_cursor;
    }
    let mut unique = seen.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(unique.len(), seen.len(), "no duplicates");
    for id in &seeded {
        assert!(seen.contains(id), "a gap at {id}");
    }
    assert!(
        seen.contains(&older) && !seen.contains(&newer),
        "the older one is reached, the newer one is behind the cursor"
    );
    assert!(
        fx.service
            .timeline(&cx, "C-1", &[], Some("junk"), None)
            .await
            .is_err()
    );
    assert!(
        fx.service
            .timeline(&cx, "C-1", &[], None, Some(0))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn hidden_count_counts_only_what_the_viewer_cannot_read() {
    let script = Arc::new(Script::default());
    let fx = Fx::with_tasks(script.tasks()).await;
    company(&fx, "Kestrel Robotics", true).await;
    fx.service
        .set_next_action(
            &fx.cx(member(1)),
            "D-1",
            cmd(json!({"kind": "follow_up", "due": "2026-11-03", "request_id": "r1"})),
        )
        .await
        .unwrap();
    fx.drain().await;
    // The task is restricted to user 2; a private meeting too.
    let task = script.tasks.lock().unwrap().get("T-1").cloned().unwrap();
    fx.entity_as(
        task.id.as_uuid(),
        "T",
        1,
        "Follow-up",
        "restricted",
        &[user(2)],
    )
    .await;
    let m = fx
        .entity("M", 9, "Board call", "restricted", &[user(2)])
        .await;
    raw_item(
        &fx,
        "C-1",
        "meeting",
        "meeting.held",
        "2026-10-01T10:00:00Z",
        m,
    )
    .await;
    let one = fx
        .service
        .timeline(&fx.cx(member(1)), "C-1", &[], None, None)
        .await
        .unwrap();
    let k: Vec<&str> = one.items.iter().map(|i| i.kind.as_str()).collect();
    assert!(
        k.contains(&"crm.created") && !k.contains(&"task.created") && !k.contains(&"meeting.held"),
        "{k:?}"
    );
    assert_eq!(
        one.hidden_count, 2,
        "the task and the meeting, not the company's own items"
    );
    let two = fx
        .service
        .timeline(&fx.cx(member(2)), "C-1", &[], None, None)
        .await
        .unwrap();
    let k: Vec<&str> = two.items.iter().map(|i| i.kind.as_str()).collect();
    assert!(
        k.contains(&"task.created") && k.contains(&"meeting.held"),
        "{k:?}"
    );
    assert_eq!(two.hidden_count, 0);
    // A kinds filter narrows the hidden count too.
    let tasks_only = fx
        .service
        .timeline(&fx.cx(member(1)), "C-1", &["task".into()], None, None)
        .await
        .unwrap();
    assert_eq!((tasks_only.items.len(), tasks_only.hidden_count), (0, 1));
    // The company itself must be readable.
    assert!(
        fx.service
            .timeline(&fx.cx(member(1)), "C-99", &[], None, None)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn the_cross_company_read_since_a_time_covers_every_readable_company() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    company(&fx, "Kestrel Robotics", true).await;
    company(&fx, "Northwind Logistics", false).await;
    fx.drain().await;
    let c1 = company_id(&fx, 1).await;
    let c2 = company_id(&fx, 2).await;
    let hidden = fx
        .entity("M", 3, "Hidden call", "restricted", &[user(2)])
        .await;
    raw_item(&fx, "C-1", "a", "meeting.held", "2026-10-01T10:00:00Z", c1).await;
    raw_item(&fx, "C-2", "b", "meeting.held", "2026-10-05T10:00:00Z", c2).await;
    raw_item(
        &fx,
        "C-2",
        "c",
        "meeting.held",
        "2026-10-06T10:00:00Z",
        hidden,
    )
    .await;
    let all = fx
        .service
        .timeline_since(&cx, None, &["meeting".into()], None, None)
        .await
        .unwrap();
    let got: Vec<(&str, &str)> = all
        .items
        .iter()
        .map(|i| (i.company.as_str(), i.kind.as_str()))
        .collect();
    assert_eq!(got, [("C-2", "meeting.held"), ("C-1", "meeting.held")]);
    assert_eq!(all.hidden_count, 1);
    let since: Timestamp = "2026-10-03T00:00:00Z".parse().unwrap();
    let recent = fx
        .service
        .timeline_since(&cx, Some(since), &["meeting".into()], None, None)
        .await
        .unwrap();
    assert_eq!(recent.items.len(), 1);
    assert_eq!(recent.items[0].company, "C-2");
    // Newest first across companies, and paging works the same way.
    let page = fx
        .service
        .timeline_since(&cx, None, &[], None, Some(3))
        .await
        .unwrap();
    assert_eq!(page.items.len(), 3);
    assert!(page.next_cursor.is_some());
    let _: Value = json!(null);
}

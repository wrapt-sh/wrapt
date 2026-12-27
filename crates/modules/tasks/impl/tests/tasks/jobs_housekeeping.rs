//! Maintenance ages, complete trash detachment, history pruning and fractional rank repair.
use super::support::{jobs::*, *};
use serde_json::{Value, json};
use sqlx::Row;
use wrapt_core::time::Clock;
use wrapt_tasks_api::{NewRelation, RelationKind, TaskStatus};

#[tokio::test]
async fn auto_archive_uses_the_setting_age_for_done_and_canceled_tasks() {
    let f = Fx::new().await;
    archive_days(&f, 2).await;
    f.clock.set("2026-10-24T12:00:00Z".parse().unwrap());
    let mut closed = Vec::new();
    for extra in [
        json!({"status":"done"}),
        json!({"status":"canceled","cancel_reason":"obsolete"}),
    ] {
        let mut input = json!({"title":"Fictional closed task"});
        input
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        closed.push(
            f.service
                .create(&f.cx(member(1)), serde_json::from_value(input).unwrap())
                .await
                .unwrap(),
        );
    }
    let open = f
        .service
        .create(&f.cx(member(1)), create("Fictional open task"))
        .await
        .unwrap();
    f.clock.set("2026-10-26T11:59:59Z".parse().unwrap());
    run(&f, "tasks.housekeeping").await;
    assert!(f.events("tasks.task.archived").await.is_empty());
    f.clock.set("2026-10-26T12:00:00Z".parse().unwrap());
    run(&f, "tasks.housekeeping").await;
    for task in closed {
        let after = f.service.get(&f.cx(member(1)), &task.key).await.unwrap();
        assert_eq!(after.archived_at, Some(f.clock.now()));
        assert_eq!(after.version.get(), task.version.get() + 1);
        let state: String = sqlx::query_scalar("SELECT state FROM graph.entity WHERE id=$1")
            .bind(task.id.as_uuid())
            .fetch_one(f.test.admin())
            .await
            .unwrap();
        assert_eq!(state, "archived");
    }
    assert_eq!(f.events("tasks.task.archived").await.len(), 2);
    assert!(
        f.service
            .get(&f.cx(member(1)), &open.key)
            .await
            .unwrap()
            .archived_at
            .is_none()
    );
    run(&f, "tasks.housekeeping").await;
    assert_eq!(f.events("tasks.task.archived").await.len(), 2);
}

#[tokio::test]
async fn purge_detaches_live_and_trashed_children_and_removes_every_dependency_once() {
    let f = Fx::new().await;
    f.clock.set("2026-10-01T12:00:00Z".parse().unwrap());
    let cx = f.cx(member(1));
    let parent = f.service.create(&cx, serde_json::from_value(json!({"title":"Fictional restricted parent","visibility":"restricted","principals":[user(1)],"labels":["fictional"]})).unwrap()).await.unwrap();
    let mut children = Vec::new();
    for title in ["Fictional live child", "Fictional trashed child"] {
        children.push(
            f.service
                .create(
                    &cx,
                    serde_json::from_value(
                        json!({"title":title,"parent":parent.key,"principals":[user(1),user(2)]}),
                    )
                    .unwrap(),
                )
                .await
                .unwrap(),
        );
    }
    let other = f
        .service
        .create(&cx, create("Fictional related task"))
        .await
        .unwrap();
    for (from, to) in [(&parent, &other), (&other, &parent)] {
        f.service
            .add_relation(
                &cx,
                &from.key,
                NewRelation {
                    kind: RelationKind::Blocks,
                    target: to.key.clone(),
                },
                None,
            )
            .await
            .unwrap();
    }
    sqlx::query("INSERT INTO tasks.description_history (task_id,rev,markdown,created_at) VALUES ($1,0,'Fictional old text',$2)").bind(parent.id.as_uuid()).bind(f.clock.now()).execute(f.test.admin()).await.unwrap();
    f.service.delete(&cx, &parent.key, None).await.unwrap();
    f.clock.set("2026-10-11T12:00:00Z".parse().unwrap());
    f.service.delete(&cx, &children[1].key, None).await.unwrap();
    let versions: Vec<(uuid::Uuid, i64)> =
        sqlx::query_as("SELECT id,version FROM tasks.task WHERE parent_id=$1 ORDER BY id")
            .bind(parent.id.as_uuid())
            .fetch_all(f.test.admin())
            .await
            .unwrap();
    f.clock.set("2026-10-31T12:00:00Z".parse().unwrap());
    expire(&f, Default::default()).await;
    let present: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM tasks.task WHERE id=$1)")
        .bind(parent.id.as_uuid())
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert!(
        present,
        "the inclusive thirty-day restore window must remain intact"
    );
    sqlx::query(
        "INSERT INTO tasks.code_link
         (id, task_id, repo_id, repo_full_name, kind, number, branch, url, state, closing,
          source, created_at, updated_at)
         VALUES ($1, $2, 1001, 'acme-example/app', 'pr', 7, 't-1/x',
          'https://github.com/acme-example/app/pull/7', 'open', true, 'title', now(), now())",
    )
    .bind(uuid::Uuid::now_v7())
    .bind(parent.id.as_uuid())
    .execute(f.test.admin())
    .await
    .unwrap();
    f.clock.set("2026-10-31T12:00:00.000001Z".parse().unwrap());
    // The housekeeping job no longer purges the trash: the sweeper's rule does (SV7 D5).
    run(&f, "tasks.housekeeping").await;
    let still: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM tasks.task WHERE id=$1)")
        .bind(parent.id.as_uuid())
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert!(still, "housekeeping leaves the trash to the sweeper");
    expire(&f, Default::default()).await;
    let present: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM tasks.task WHERE id=$1)")
        .bind(parent.id.as_uuid())
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert!(!present);
    for (id, version) in &versions {
        let after: (Option<uuid::Uuid>, i64) =
            sqlx::query_as("SELECT parent_id,version FROM tasks.task WHERE id=$1")
                .bind(id)
                .fetch_one(f.test.admin())
                .await
                .unwrap();
        assert_eq!(after, (None, version + 1));
    }
    assert!(
        f.service
            .get(&cx, &children[0].key)
            .await
            .unwrap()
            .parent
            .is_none()
    );
    let events = f.events("tasks.task.parent_changed").await;
    assert_eq!(
        events.len(),
        1,
        "only the live child emits a Tasks parent event"
    );
    let event = &events[0];
    let payload: Value = event.get("payload");
    assert_eq!(payload["previous"], parent.key);
    assert_eq!(payload["current"], Value::Null);
    assert_eq!(payload["acl"]["visibility"], "restricted");
    assert_eq!(payload["acl"]["principals"], json!([user(1)]));
    assert_eq!(
        super::support::without_project(event.get::<Value, _>("acl")),
        payload["acl"]
    );
    let state: (String, String) =
        sqlx::query_as("SELECT state,title FROM graph.entity WHERE id=$1")
            .bind(parent.id.as_uuid())
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(state, ("purged".into(), String::new()));
    let counts: (i64,i64,i64,i64,i64) = sqlx::query_as("SELECT (SELECT count(*) FROM tasks.relation WHERE from_id=$1 OR to_id=$1), (SELECT count(*) FROM tasks.task_label WHERE task_id=$1), (SELECT count(*) FROM tasks.subscription WHERE task_id=$1), (SELECT count(*) FROM tasks.description_history WHERE task_id=$1), (SELECT count(*) FROM graph.link WHERE from_id=$1 OR to_id=$1)").bind(parent.id.as_uuid()).fetch_one(f.test.admin()).await.unwrap();
    assert_eq!(counts, (0, 0, 0, 0, 0));
    let links: i64 = sqlx::query_scalar("SELECT count(*) FROM tasks.code_link WHERE task_id=$1")
        .bind(parent.id.as_uuid())
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(links, 0);
    expire(&f, Default::default()).await;
    assert_eq!(f.events("tasks.task.parent_changed").await.len(), 1);
    for (id, version) in versions {
        let after: i64 = sqlx::query_scalar("SELECT version FROM tasks.task WHERE id=$1")
            .bind(id)
            .fetch_one(f.test.admin())
            .await
            .unwrap();
        assert_eq!(after, version + 1);
    }
}

#[tokio::test]
async fn description_history_is_pruned_only_when_older_than_ninety_days() {
    let f = Fx::new().await;
    f.clock.set("2026-10-24T12:00:00Z".parse().unwrap());
    let task = f
        .service
        .create(&f.cx(member(1)), create("Fictional history task"))
        .await
        .unwrap();
    sqlx::query("INSERT INTO tasks.description_history (task_id,rev,markdown,created_at) VALUES ($1,0,'Fictional expired text',$2 - INTERVAL '90 days 1 second'), ($1,1,'Fictional boundary text',$2 - INTERVAL '90 days'), ($1,2,'Fictional recent text',$2)").bind(task.id.as_uuid()).bind(f.clock.now()).execute(f.test.admin()).await.unwrap();
    run(&f, "tasks.housekeeping").await;
    let revisions = || async {
        sqlx::query_scalar::<_, i64>("SELECT rev FROM tasks.description_history ORDER BY rev")
            .fetch_all(f.test.admin())
            .await
            .unwrap()
    };
    assert_eq!(
        revisions().await,
        [0, 1, 2],
        "housekeeping no longer prunes history"
    );
    expire(&f, Default::default()).await;
    assert_eq!(revisions().await, [1, 2]);
}

#[tokio::test]
async fn housekeeping_rebalances_long_overlapping_ranks_without_changing_order() {
    let f = Fx::new().await;
    let cx = f.cx(member(1));
    let mut tasks = Vec::new();
    for title in ["Fictional first", "Fictional second", "Fictional third"] {
        tasks.push(f.service.create(&cx, create(title)).await.unwrap());
    }
    for (task, rank) in tasks.iter().zip([
        "a0".to_owned(),
        format!("a0{}V", "V".repeat(70)),
        "a1".to_owned(),
    ]) {
        sqlx::query("UPDATE tasks.task SET rank=$2 WHERE id=$1")
            .bind(task.id.as_uuid())
            .bind(rank)
            .execute(f.test.admin())
            .await
            .unwrap();
    }
    run(&f, "tasks.housekeeping").await;
    let rows: Vec<(uuid::Uuid, String, i64)> =
        sqlx::query_as("SELECT id,rank,version FROM tasks.task ORDER BY rank")
            .fetch_all(f.test.admin())
            .await
            .unwrap();
    assert_eq!(
        rows.iter().map(|r| r.0).collect::<Vec<_>>(),
        tasks.iter().map(|t| t.id.as_uuid()).collect::<Vec<_>>()
    );
    assert!(
        rows.iter()
            .all(|r| r.1.len() <= 64 && wrapt_core::rank::is_valid(&r.1))
    );
    let before: Vec<_> = rows.iter().map(|r| r.2).collect();
    run(&f, "tasks.housekeeping").await;
    let after: Vec<i64> = sqlx::query_scalar("SELECT version FROM tasks.task ORDER BY rank")
        .fetch_all(f.test.admin())
        .await
        .unwrap();
    assert_eq!(after, before);
}

#[tokio::test]
async fn disabled_jobs_do_nothing_and_every_job_catches_up_after_reenable() {
    let f = Fx::new().await;
    f.clock.set("2026-10-01T12:00:00Z".parse().unwrap());
    archive_days(&f, 2).await;
    let cx = f.cx(member(1));
    let suggested = suggestion(&f, Some(user(2)), Some(user(1))).await;
    let due = f
        .service
        .create(
            &cx,
            serde_json::from_value(
                json!({"title":"Fictional overdue","assignee_id":user(2),"due_date":"2026-10-02"}),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let closed = f
        .service
        .create(
            &cx,
            serde_json::from_value(json!({"title":"Fictional done","status":"done"})).unwrap(),
        )
        .await
        .unwrap();
    let trash = f
        .service
        .create(&cx, create("Fictional trash"))
        .await
        .unwrap();
    f.service.delete(&cx, &trash.key, None).await.unwrap();
    let ranked = f
        .service
        .create(&cx, create("Fictional long rank"))
        .await
        .unwrap();
    sqlx::query("UPDATE tasks.task SET rank=$2 WHERE id=$1")
        .bind(ranked.id.as_uuid())
        .bind(format!("a0{}V", "V".repeat(70)))
        .execute(f.test.admin())
        .await
        .unwrap();
    sqlx::query("INSERT INTO tasks.description_history (task_id,rev,markdown,created_at) VALUES ($1,0,'Fictional history',$2 - INTERVAL '91 days')").bind(ranked.id.as_uuid()).bind(f.clock.now()).execute(f.test.admin()).await.unwrap();
    f.clock.set("2026-11-01T12:00:00Z".parse().unwrap());
    f.gate(false).await;
    let before: Value =
        sqlx::query_scalar("SELECT jsonb_agg(to_jsonb(t) ORDER BY id) FROM tasks.task t")
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    let events: i64 = sqlx::query_scalar("SELECT count(*) FROM events.outbox")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    for kind in ["tasks.suggestions", "tasks.due", "tasks.housekeeping"] {
        run(&f, kind).await;
    }
    let after: Value =
        sqlx::query_scalar("SELECT jsonb_agg(to_jsonb(t) ORDER BY id) FROM tasks.task t")
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(after, before);
    let after_events: i64 = sqlx::query_scalar("SELECT count(*) FROM events.outbox")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(after_events, events);
    let history: i64 = sqlx::query_scalar("SELECT count(*) FROM tasks.description_history")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(history, 1);
    // The sweeper's expire pauses with the switch too.
    assert_eq!(expire(&f, Default::default()).await.total_deleted(), 0);
    f.gate(true).await;
    for kind in ["tasks.suggestions", "tasks.due", "tasks.housekeeping"] {
        run(&f, kind).await;
    }
    assert_eq!(
        f.service.get(&cx, &suggested.key).await.unwrap().status,
        TaskStatus::Canceled
    );
    assert!(
        f.service
            .get(&cx, &closed.key)
            .await
            .unwrap()
            .archived_at
            .is_some()
    );
    assert_eq!(f.events("tasks.task.overdue").await.len(), 1);
    let overdue: Option<wrapt_core::Date> =
        sqlx::query_scalar("SELECT overdue_notified_for FROM tasks.task WHERE id=$1")
            .bind(due.id.as_uuid())
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(overdue, due.due_date);
    assert!(f.service.get(&cx, &ranked.key).await.unwrap().rank.len() <= 64);
    // The retention rules catch up through the sweeper's expire, not the housekeeping job.
    let present = || async {
        sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT 1 FROM tasks.task WHERE id=$1)")
            .bind(trash.id.as_uuid())
            .fetch_one(f.test.admin())
            .await
            .unwrap()
    };
    assert!(present().await, "housekeeping does not purge the trash");
    expire(&f, Default::default()).await;
    assert!(!present().await);
    let history: i64 = sqlx::query_scalar("SELECT count(*) FROM tasks.description_history")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(history, 0);
}

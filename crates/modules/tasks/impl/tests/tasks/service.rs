//! Tasks core service behavior on real Postgres, with no HTTP bypasses.

use crate::support::{Fx, admin, create, guest, member, user};
use serde_json::{Value, json};
use sqlx::Row;
use wrapt_core::{Actor, Version};
use wrapt_tasks_api::{
    CancelReason, OriginChannel, Priority, TaskPatch, TaskStatus, TaskVisibility, TasksError,
};

fn patch(v: Value) -> TaskPatch {
    serde_json::from_value(v).unwrap()
}
fn pointer(e: TasksError, expected: &str) {
    let TasksError::Invalid(errors) = e else {
        panic!("expected field error, got {e:?}")
    };
    assert!(errors.iter().any(|e| e.pointer == expected), "{errors:?}");
}

#[tokio::test]
async fn create_defaults_template_and_every_task_field() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let mut input = create("  Write the guide  ");
    input.assignee_id = Some(user(2));
    input.custom =
        serde_json::from_value(json!({"kind":"feature","repos":["harness"],"component":"tasks"}))
            .unwrap();
    let task = fx.service.create(&cx, input).await.unwrap();
    assert_eq!(task.key, "T-1");
    assert_eq!(task.reference, task.key);
    assert_eq!(task.number, 1);
    assert_eq!(task.url, "/tasks/T-1");
    assert_eq!(task.version, Version::INITIAL);
    assert_eq!(task.title, "Write the guide");
    assert_eq!(task.type_key, "dev");
    assert_eq!(task.status, TaskStatus::Todo);
    assert_eq!(task.status_category, task.status.category());
    assert_eq!(task.priority, Priority::None);
    assert_eq!(task.assignee_id, Some(user(2)));
    assert_eq!(task.created_at, cx.now());
    assert_eq!(task.updated_at, cx.now());
    assert_eq!(task.created_by.user_id, user(1));
    assert_eq!(task.updated_by, task.created_by);
    assert_eq!(task.created_by.via, Actor::User { user_id: user(1) });
    assert!(task.description_md.contains("## Acceptance criteria"));
    assert_eq!(task.description_rev, 0);
    assert!(wrapt_core::rank::is_valid(&task.rank));
    assert!(task.started_at.is_none());
    assert!(task.completed_at.is_none());
    assert!(task.canceled_at.is_none());
    assert!(task.cancel_reason.is_none());
    assert!(task.archived_at.is_none());
    assert!(task.deleted_at.is_none());
    assert!(task.due_date.is_none());
    assert_eq!(task.visibility, TaskVisibility::Org);
    assert!(task.principals.is_empty());
    assert!(task.data_class.is_none());
    assert_eq!(task.origin_channel, OriginChannel::Api);
    assert!(task.ai_provenance.is_none());
    assert!(task.idempotency_key.is_none());
    assert!(task.labels.is_empty());
    assert_eq!(task.children.total, 0);
    assert_eq!(task.children.done, 0);
    assert!(!task.blocked);
    assert!(task.subscribed);
    assert!(task.parent.is_none());
    assert!(task.source.is_none());
    assert!(task.suggestion.is_none());
    assert_eq!(task.custom["kind"], "feature");
    assert_eq!(
        fx.service.get(&cx, &task.id.to_string()).await.unwrap(),
        task
    );
    assert!(
        fx.service
            .get(&fx.cx(member(2)), &task.key)
            .await
            .unwrap()
            .subscribed
    );
    assert!(
        !fx.service
            .get(&fx.cx(member(4)), &task.key)
            .await
            .unwrap()
            .subscribed
    );
    let next = fx.service.create(&cx, create("Next")).await.unwrap();
    assert!(next.rank < task.rank);
}

#[tokio::test]
async fn create_validates_all_core_fields() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    for (field, value, ptr) in [
        ("title", json!(" "), "/title"),
        ("title", json!("🦀".repeat(256)), "/title"),
        ("type", json!("missing"), "/type"),
        ("status", json!("suggested"), "/status"),
        ("status", json!("canceled"), "/cancel_reason"),
        ("cancel_reason", json!("dismissed"), "/cancel_reason"),
        ("custom", json!({"kind":"unknown"}), "/custom/kind"),
        ("custom", json!({"odd/key":true}), "/custom/odd~1key"),
        ("assignee_id", json!(user(99)), "/assignee_id"),
        (
            "assignee_id",
            json!(wrapt_core::principal::SYSTEM_USER_ID),
            "/assignee_id",
        ),
        ("parent", json!("T-999"), "/parent"),
        (
            "description_md",
            json!("🦀".repeat(25601)),
            "/description_md",
        ),
    ] {
        let mut body = json!({"title":"Valid","type":"dev"});
        body[field] = value;
        pointer(
            fx.service
                .create(&cx, serde_json::from_value(body).unwrap())
                .await
                .unwrap_err(),
            ptr,
        );
    }
    assert_eq!(fx.count().await, 0);
    sqlx::query("UPDATE identity.\"user\" SET status = 'suspended' WHERE id = $1")
        .bind(user(2).as_uuid())
        .execute(fx.test.admin())
        .await
        .unwrap();
    let mut input = create("Suspended");
    input.assignee_id = Some(user(2));
    pointer(
        fx.service.create(&cx, input).await.unwrap_err(),
        "/assignee_id",
    );
}

#[tokio::test]
async fn guests_and_restricted_creation_add_required_principals() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let made = fx
        .service
        .create(&fx.cx(guest(3)), create("Guest work"))
        .await
        .unwrap();
    assert!(made.principals.contains(&user(3).as_uuid()));
    assert!(fx.service.get(&fx.cx(guest(3)), &made.key).await.is_ok());
    let mut input = create("Guest assigned");
    input.assignee_id = Some(user(3));
    let made = fx.service.create(&cx, input).await.unwrap();
    assert!(made.principals.contains(&user(3).as_uuid()));
    let mut input = create("Restricted");
    input.visibility = Some(TaskVisibility::Restricted);
    input.principals = vec![user(2).as_uuid()];
    input.assignee_id = Some(user(2));
    let made = fx.service.create(&cx, input).await.unwrap();
    assert!(made.principals.contains(&user(1).as_uuid()));
    assert_eq!(
        fx.service
            .get(&fx.cx(member(4)), &made.key)
            .await
            .unwrap_err(),
        TasksError::NotFound
    );
    pointer(
        fx.service
            .update(&cx, &made.key, patch(json!({"assignee_id":user(4)})), None)
            .await
            .unwrap_err(),
        "/assignee_id",
    );
    pointer(
        fx.service
            .update(&cx, &made.key, patch(json!({"assignee_id":user(3)})), None)
            .await
            .unwrap_err(),
        "/assignee_id",
    );
    assert_eq!(
        fx.service.get(&cx, &made.key).await.unwrap().principals,
        made.principals
    );
}

#[tokio::test]
async fn labels_inline_are_case_insensitive_and_patch_is_a_real_merge() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let mut input = create("Tagged");
    input.labels = vec!["Backend".into(), "backend".into()];
    input.due_date = Some("2026-11-01".parse().unwrap());
    let made = fx.service.create(&cx, input).await.unwrap();
    assert_eq!(made.labels.len(), 1);
    assert_eq!(made.labels[0].name, "Backend");
    let second = fx
        .service
        .create(
            &cx,
            serde_json::from_value(json!({"title":"Second","type":"dev","labels":["BACKEND"]}))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(made.labels, second.labels);
    let same = fx
        .service
        .update(&cx, &made.key, patch(json!({"labels":["backend"]})), None)
        .await
        .unwrap();
    assert_eq!(same.version, made.version);
    let changed = fx
        .service
        .update(
            &cx,
            &made.key,
            patch(json!({"due_date":null,"custom":{"kind":"bug"},"priority":"high"})),
            None,
        )
        .await
        .unwrap();
    assert!(changed.due_date.is_none());
    assert_eq!(changed.labels, made.labels);
    assert_eq!(changed.priority, Priority::High);
    let cleared = fx
        .service
        .update(
            &cx,
            &made.key,
            patch(json!({"custom":{"kind":null},"labels":[]})),
            None,
        )
        .await
        .unwrap();
    assert!(cleared.custom.is_empty());
    assert!(cleared.labels.is_empty());
}

#[tokio::test]
async fn patch_workflow_type_change_and_graph_follow_the_locked_row() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let mut input = create("Typed");
    input.custom = serde_json::from_value(json!({"kind":"bug","component":"api"})).unwrap();
    let made = fx.service.create(&cx, input).await.unwrap();
    let changed = fx.service.update(&cx,&made.key,patch(json!({"type":"ab","title":"Experiment","status":"in_review","custom":{"hypothesis":"Fictional hypothesis"}})),Some(made.version)).await.unwrap();
    assert_eq!(
        changed.custom,
        serde_json::from_value::<serde_json::Map<String, Value>>(
            json!({"hypothesis":"Fictional hypothesis"})
        )
        .unwrap()
    );
    assert!(changed.description_md.contains("## Hypothesis"));
    assert_eq!(changed.description_rev, 1);
    assert_eq!(changed.started_at, Some(cx.now()));
    let done = fx
        .service
        .update(&cx, &made.key, patch(json!({"status":"done"})), None)
        .await
        .unwrap();
    assert!(done.completed_at.is_some());
    let canceled = fx
        .service
        .update(
            &cx,
            &made.key,
            patch(json!({"status":"canceled","cancel_reason":"wont_do"})),
            None,
        )
        .await
        .unwrap();
    assert!(canceled.completed_at.is_none());
    assert_eq!(canceled.cancel_reason, Some(CancelReason::WontDo));
    let open = fx
        .service
        .update(&cx, &made.key, patch(json!({"status":"todo"})), None)
        .await
        .unwrap();
    assert!(open.cancel_reason.is_none());
    assert!(open.canceled_at.is_none());
    assert_eq!(open.started_at, changed.started_at);
    let graph = sqlx::query("SELECT title,chip_state FROM graph.entity WHERE id=$1")
        .bind(made.id.as_uuid())
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(graph.get::<String, _>("title"), "Experiment");
    assert_eq!(graph.get::<String, _>("chip_state"), "todo");
    let events = fx.events("tasks.task.updated").await;
    let changes: Value = events[0].get("payload");
    assert_eq!(changes["changes"]["custom.kind"]["to"], Value::Null);
    assert_eq!(
        changes["changes"]["description"],
        json!({"from_rev":0,"to_rev":1})
    );
    assert!(changes.to_string().find("Fictional hypothesis").is_some());
    assert!(changes["changes"].get("description_md").is_none());
}

#[tokio::test]
async fn versions_agent_policy_and_creator_only_delete_are_enforced() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let made = fx.service.create(&cx, create("Target")).await.unwrap();
    assert_eq!(
        fx.service
            .update(&fx.agent_cx(true), &made.key, TaskPatch::default(), None)
            .await
            .unwrap_err(),
        TasksError::PreconditionRequired
    );
    assert_eq!(
        fx.service
            .update(
                &fx.agent_cx(false),
                &made.key,
                patch(json!({"title":"Review"})),
                Some(made.version)
            )
            .await
            .unwrap_err(),
        TasksError::Forbidden
    );
    let done = fx
        .service
        .update(
            &fx.agent_cx(true),
            &made.key,
            patch(json!({"status":"done"})),
            Some(made.version),
        )
        .await
        .unwrap();
    assert_eq!(
        done.updated_by.via.kind(),
        wrapt_core::actor::ActorKind::Agent
    );
    assert!(
        matches!(fx.service.update(&cx,&made.key,TaskPatch::default(),Some(made.version)).await.unwrap_err(),TasksError::VersionConflict{current} if current==done.version)
    );
    assert_eq!(
        fx.service
            .delete(&fx.agent_cx(true), &made.key, Some(done.version))
            .await
            .unwrap_err(),
        TasksError::Forbidden
    );
    assert_eq!(
        fx.service
            .delete(&fx.cx(member(2)), &made.key, None)
            .await
            .unwrap_err(),
        TasksError::Forbidden
    );
    fx.service
        .delete(&fx.cx(admin(2)), &made.key, None)
        .await
        .unwrap();
    assert_eq!(
        fx.service.get(&cx, &made.key).await.unwrap_err(),
        TasksError::NotFound
    );
}

#[tokio::test]
async fn delete_restore_window_archive_unarchive_and_top_ranks() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let made = fx.service.create(&cx, create("Lifecycle")).await.unwrap();
    let archived = fx.service.archive(&cx, &made.key, None).await.unwrap();
    assert!(archived.archived_at.is_some());
    assert_eq!(fx.service.get(&cx, &made.key).await.unwrap(), archived);
    let next = fx.service.create(&cx, create("Later")).await.unwrap();
    let live = fx.service.unarchive(&cx, &made.key, None).await.unwrap();
    assert!(live.archived_at.is_none());
    assert!(live.rank < next.rank);
    fx.service.delete(&cx, &made.key, None).await.unwrap();
    fx.clock
        .advance(jiff::SignedDuration::from_secs(29 * 86400));
    let restored = fx.service.restore(&cx, &made.key, None).await.unwrap();
    assert!(restored.deleted_at.is_none());
    assert_eq!(restored.status, TaskStatus::Todo);
    fx.service.delete(&cx, &made.key, None).await.unwrap();
    fx.clock
        .advance(jiff::SignedDuration::from_secs(30 * 86400 + 1));
    assert_eq!(
        fx.service.restore(&cx, &made.key, None).await.unwrap_err(),
        TasksError::NotFound
    );
    let state: String = sqlx::query_scalar("SELECT state FROM graph.entity WHERE id=$1")
        .bind(made.id.as_uuid())
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(state, "deleted");
}

#[tokio::test]
async fn parent_depth_self_visibility_and_derived_values_do_not_leak() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let parent = fx.service.create(&cx, create("Parent")).await.unwrap();
    let mut input = create("Child");
    input.parent = Some(parent.key.clone());
    input.visibility = Some(TaskVisibility::Restricted);
    let child = fx.service.create(&cx, input).await.unwrap();
    assert_eq!(child.parent, Some(parent.key.clone()));
    let p = fx.service.get(&cx, &parent.key).await.unwrap();
    assert_eq!(p.children.total, 1);
    assert_eq!(
        fx.service
            .get(&fx.cx(member(2)), &parent.key)
            .await
            .unwrap()
            .children
            .total,
        0
    );
    pointer(
        fx.service
            .update(&cx, &parent.key, patch(json!({"parent":parent.key})), None)
            .await
            .unwrap_err(),
        "/parent",
    );
    pointer(
        fx.service
            .update(&cx, &parent.key, patch(json!({"parent":child.key})), None)
            .await
            .unwrap_err(),
        "/parent",
    );
    let mut input = create("Too deep");
    input.parent = Some(child.key.clone());
    pointer(fx.service.create(&cx, input).await.unwrap_err(), "/parent");
    fx.service
        .update(&cx, &child.key, patch(json!({"status":"done"})), None)
        .await
        .unwrap();
    assert_eq!(
        fx.service
            .get(&cx, &parent.key)
            .await
            .unwrap()
            .children
            .done,
        1
    );
    sqlx::query("INSERT INTO tasks.relation (id,kind,from_id,to_id,created_by) VALUES ($1,'blocks',$2,$3,$4)").bind(uuid::Uuid::now_v7()).bind(child.id.as_uuid()).bind(parent.id.as_uuid()).bind(user(1).as_uuid()).execute(fx.test.admin()).await.unwrap();
    assert!(!fx.service.get(&cx, &parent.key).await.unwrap().blocked);
    fx.service
        .update(&cx, &child.key, patch(json!({"status":"todo"})), None)
        .await
        .unwrap();
    assert!(fx.service.get(&cx, &parent.key).await.unwrap().blocked);
    assert!(
        !fx.service
            .get(&fx.cx(member(2)), &parent.key)
            .await
            .unwrap()
            .blocked
    );
    fx.service.delete(&cx, &parent.key, None).await.unwrap();
    assert!(
        fx.service
            .get(&cx, &child.key)
            .await
            .unwrap()
            .parent
            .is_none()
    );
    fx.service.restore(&cx, &parent.key, None).await.unwrap();
    assert_eq!(
        fx.service.get(&cx, &child.key).await.unwrap().parent,
        Some(parent.key)
    );
}

#[tokio::test]
async fn task_made_unreadable_while_waiting_for_lock_is_not_found() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let task = fx.service.create(&cx, create("Concurrent")).await.unwrap();
    let mut tx = fx.test.admin().begin().await.unwrap();
    sqlx::query("UPDATE tasks.task SET visibility='restricted',acl_principals=$2 WHERE id=$1")
        .bind(task.id.as_uuid())
        .bind(vec![user(2).as_uuid()])
        .execute(&mut *tx)
        .await
        .unwrap();
    let service = fx.service.clone();
    let key = task.key.clone();
    let write = tokio::spawn(async move {
        service
            .update(&cx, &key, patch(json!({"title":"Refused"})), None)
            .await
    });
    // Observe the actual blocked backend before releasing the writer.
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            let waiting: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pg_stat_activity WHERE wait_event_type='Lock' AND datname=current_database() AND pid <> pg_backend_pid())").fetch_one(fx.test.admin()).await.unwrap();
            if waiting { break; } tokio::task::yield_now().await;
        }
    }).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(write.await.unwrap().unwrap_err(), TasksError::NotFound);
}

#[tokio::test]
async fn events_have_subject_version_acl_facets_and_parent_conjunction_and_activity() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let mut input = create("Private parent");
    input.visibility = Some(TaskVisibility::Restricted);
    input.principals = vec![user(2).as_uuid()];
    let parent = fx.service.create(&cx, input).await.unwrap();
    let mut input = create("Child");
    input.assignee_id = Some(user(2));
    let child = fx.service.create(&cx, input).await.unwrap();
    fx.service
        .update(
            &cx,
            &child.key,
            patch(json!({"parent":parent.key,"status":"in_progress"})),
            None,
        )
        .await
        .unwrap();
    let created = fx.events("tasks.task.created").await;
    assert_eq!(created.len(), 2);
    let e = &created[1];
    assert_eq!(e.get::<String, _>("subject_ref"), child.key);
    assert_eq!(e.get::<i64, _>("subject_version"), 1);
    assert_eq!(e.get::<Value, _>("acl")["visibility"], "org");
    assert_eq!(e.get::<Value, _>("facets")["type"], "dev");
    assert!(e.get::<Value, _>("payload").get("description_md").is_none());
    let parents = fx.events("tasks.task.parent_changed").await;
    assert_eq!(parents.len(), 1);
    let acl: Value = parents[0].get("acl");
    assert_eq!(acl["visibility"], "restricted");
    assert_eq!(
        parents[0].get::<Value, _>("payload")["acl"],
        crate::support::without_project(acl.clone())
    );
    assert_eq!(
        acl["project_id"],
        json!(wrapt_projects_api::DEFAULT_PROJECT_ID)
    );
    for e in fx.events("tasks.task.updated").await {
        assert!(
            e.get::<Value, _>("payload")["changes"]
                .get("parent")
                .is_none()
        );
    }
    let report = wrapt_testkit::events::drain(&fx.events, fx.test.db())
        .await
        .unwrap();
    assert!(report.parked.values().all(|n| *n == 0));
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM events.activity WHERE subject_ref=$1")
        .bind(child.key)
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(n, 3);
}

#[tokio::test]
async fn due_markers_clear_only_when_the_condition_ends() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let mut input = create("Due");
    input.due_date = Some("2026-10-20".parse().unwrap());
    input.assignee_id = Some(user(2));
    let task = fx.service.create(&cx, input).await.unwrap();
    sqlx::query("UPDATE tasks.task SET due_soon_notified_for=due_date,overdue_notified_for=due_date WHERE id=$1").bind(task.id.as_uuid()).execute(fx.test.admin()).await.unwrap();
    fx.service
        .update(&cx, &task.key, patch(json!({"title":"Still due"})), None)
        .await
        .unwrap();
    assert!(fx.events("tasks.task.due_cleared").await.is_empty());
    fx.service
        .update(
            &cx,
            &task.key,
            patch(json!({"due_date":"2026-12-01"})),
            None,
        )
        .await
        .unwrap();
    assert_eq!(fx.events("tasks.task.due_cleared").await.len(), 1);
    let clear:bool=sqlx::query_scalar("SELECT due_soon_notified_for IS NULL AND overdue_notified_for IS NULL FROM tasks.task WHERE id=$1").bind(task.id.as_uuid()).fetch_one(fx.test.admin()).await.unwrap();
    assert!(clear);
}

#[tokio::test]
async fn maximum_payloads_and_concurrent_creates_emit_and_keep_unique_ranks() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let mut input = create(&("🦀".repeat(253) + "\"\""));
    input.custom = serde_json::from_value(json!({"component":"x".repeat(16367)})).unwrap();
    input.description_md = Some("🦀".repeat(25600));
    let task = fx.service.create(&cx, input).await.unwrap();
    assert_eq!(task.title.chars().count(), 255);
    let (a, b) = tokio::join!(
        fx.service.create(&cx, create("Concurrent A")),
        fx.service.create(&cx, create("Concurrent B"))
    );
    let (a, b) = (a.unwrap(), b.unwrap());
    assert_ne!(a.rank, b.rank);
    fx.service
        .update(
            &cx,
            &task.key,
            patch(json!({"custom":{"component":"y".repeat(16367)}})),
            None,
        )
        .await
        .unwrap();
    assert_eq!(fx.events("tasks.task.created").await.len(), 3);
    assert_eq!(fx.events("tasks.task.updated").await.len(), 1);
}

#[tokio::test]
async fn kill_switch_is_first_for_every_service_method_and_reenables() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    fx.gate(false).await;
    assert_eq!(
        fx.service.get(&cx, "invalid").await.unwrap_err(),
        TasksError::Disabled
    );
    assert_eq!(
        fx.service.create(&cx, create("")).await.unwrap_err(),
        TasksError::Disabled
    );
    assert_eq!(
        fx.service
            .update(&cx, "invalid", TaskPatch::default(), None)
            .await
            .unwrap_err(),
        TasksError::Disabled
    );
    assert_eq!(
        fx.service.delete(&cx, "invalid", None).await.unwrap_err(),
        TasksError::Disabled
    );
    assert_eq!(
        fx.service.restore(&cx, "invalid", None).await.unwrap_err(),
        TasksError::Disabled
    );
    assert_eq!(
        fx.service.archive(&cx, "invalid", None).await.unwrap_err(),
        TasksError::Disabled
    );
    assert_eq!(
        fx.service
            .unarchive(&cx, "invalid", None)
            .await
            .unwrap_err(),
        TasksError::Disabled
    );
    fx.gate(true).await;
    assert!(fx.service.create(&cx, create("Enabled")).await.is_ok());
}

async fn rank_collision_retries_once_and_then_conflicts(constraint: &str) {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!("CREATE SEQUENCE tasks.rank_test_attempt; GRANT USAGE, SELECT ON SEQUENCE tasks.rank_test_attempt TO harness_tasks;
        CREATE FUNCTION tasks.rank_test_fail() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN
            IF nextval('tasks.rank_test_attempt') = 1 THEN RAISE unique_violation USING CONSTRAINT='{constraint}'; END IF;
            RETURN NEW; END $$;
        CREATE TRIGGER rank_test_fail BEFORE INSERT ON tasks.task FOR EACH ROW EXECUTE FUNCTION tasks.rank_test_fail();")))
        .execute(fx.test.admin()).await.unwrap();
    fx.service.create(&cx, create("One retry")).await.unwrap();
    let calls: i64 = sqlx::query_scalar("SELECT last_value FROM tasks.rank_test_attempt")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(calls, 2);
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!("CREATE OR REPLACE FUNCTION tasks.rank_test_fail() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN
        PERFORM nextval('tasks.rank_test_attempt'); RAISE unique_violation USING CONSTRAINT='{constraint}'; END $$;")))
        .execute(fx.test.admin()).await.unwrap();
    assert!(matches!(
        fx.service
            .create(&cx, create("Two refusals"))
            .await
            .unwrap_err(),
        TasksError::Conflict(_)
    ));
    let calls: i64 = sqlx::query_scalar("SELECT last_value FROM tasks.rank_test_attempt")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(
        calls, 4,
        "a persistent rank collision is retried exactly once"
    );
    assert_eq!(fx.count().await, 1);
    assert_eq!(fx.events("tasks.task.created").await.len(), 1);
}

/// The per-project index is the one that fires after PJ8a dropped the global one.
#[tokio::test]
async fn rank_unique_violation_retries_once_and_then_returns_conflict() {
    rank_collision_retries_once_and_then_conflicts("task_project_status_rank").await;
}

/// A database not yet contracted still raises the old global name.
#[tokio::test]
async fn the_old_global_rank_index_name_is_still_retried() {
    rank_collision_retries_once_and_then_conflicts("task_live_status_rank").await;
}

#[tokio::test]
async fn expired_restore_is_not_found_even_with_a_stale_precondition() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let task = fx
        .service
        .create(&cx, create("Expired trash"))
        .await
        .unwrap();
    fx.service.delete(&cx, &task.key, None).await.unwrap();
    fx.clock
        .advance(jiff::SignedDuration::from_secs(30 * 86400 + 1));
    assert_eq!(
        fx.service
            .restore(&cx, &task.key, Some(Version::INITIAL))
            .await
            .unwrap_err(),
        TasksError::NotFound
    );
}

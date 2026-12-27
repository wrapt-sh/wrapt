//! Idempotent subscriptions and atomic/non-atomic people's patches.
use crate::support::{
    Fx, create,
    http::{Api, ONE, TASKS},
    member, user,
};
use serde_json::json;
use sqlx::Row;
use wrapt_tasks_api::TasksError;

async fn batch_rank_collision_retries_once(constraint: &str) {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let task = fx.service.create(&cx, create("Rank retry")).await.unwrap();
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!("CREATE SEQUENCE tasks.batch_rank_attempt; GRANT USAGE, SELECT ON SEQUENCE tasks.batch_rank_attempt TO harness_tasks;
        CREATE FUNCTION tasks.batch_rank_fail() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN
            IF nextval('tasks.batch_rank_attempt') = 1 THEN RAISE unique_violation USING CONSTRAINT='{constraint}'; END IF;
            RETURN NEW; END $$;
        CREATE TRIGGER batch_rank_fail BEFORE UPDATE ON tasks.task FOR EACH ROW EXECUTE FUNCTION tasks.batch_rank_fail();")))
        .execute(fx.test.admin()).await.unwrap();
    let results = fx
        .service
        .batch_update(
            &cx,
            serde_json::from_value(json!({"items":[{"key":task.key,"patch":{"status":"done"}}]}))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(results[0].status, 200);
    let attempts: i64 = sqlx::query_scalar("SELECT last_value FROM tasks.batch_rank_attempt")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(attempts, 2);
    assert_eq!(fx.events("tasks.task.updated").await.len(), 1);
}

#[tokio::test]
async fn atomic_batch_rank_collision_retries_the_whole_transaction_once() {
    batch_rank_collision_retries_once("task_project_status_rank").await;
}

#[tokio::test]
async fn the_old_global_rank_name_still_retries_the_whole_batch() {
    batch_rank_collision_retries_once("task_live_status_rank").await;
}

#[tokio::test]
async fn subscriptions_are_idempotent_read_authorized_and_creator_and_assignee_start_subscribed() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let mut input = create("Subscribed");
    input.assignee_id = Some(user(2));
    let task = fx.service.create(&cx, input).await.unwrap();
    assert!(task.subscribed);
    assert!(
        fx.service
            .get(&fx.cx(member(2)), &task.key)
            .await
            .unwrap()
            .subscribed
    );
    let other = fx.cx(member(4));
    for _ in 0..2 {
        fx.service.subscribe(&other, &task.key).await.unwrap();
    }
    assert!(fx.service.get(&other, &task.key).await.unwrap().subscribed);
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM tasks.subscription WHERE task_id=$1")
        .bind(task.id.as_uuid())
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(count, 3);
    for _ in 0..2 {
        fx.service.unsubscribe(&other, &task.key).await.unwrap();
    }
    assert!(!fx.service.get(&other, &task.key).await.unwrap().subscribed);
    assert_eq!(
        fx.service.get(&cx, &task.key).await.unwrap().version,
        task.version
    );
    let private = fx
        .service
        .create(
            &cx,
            serde_json::from_value(json!({"title":"Private","visibility":"restricted"})).unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        fx.service
            .subscribe(&other, &private.key)
            .await
            .unwrap_err(),
        TasksError::NotFound
    );
    assert_eq!(
        fx.service
            .unsubscribe(&other, &private.key)
            .await
            .unwrap_err(),
        TasksError::NotFound
    );
}

#[tokio::test]
async fn subscription_routes_are_idempotent_and_do_not_bump_the_task_version() {
    let api = Api::new().await;
    api.create_ok("Subscription").await;
    for verb in ["subscribe", "subscribe", "unsubscribe", "unsubscribe"] {
        let r = api
            .call(
                "tok-bob",
                "POST",
                &format!("{ONE}:{verb}"),
                &format!("{TASKS}/T-1:{verb}"),
                &[],
                None,
            )
            .await;
        assert_eq!(r.status, 204, "{}", r.body);
    }
    let task = api.get("tok-bob", "T-1").await;
    assert_eq!(task.body["version"], 1);
    assert_eq!(task.body["subscribed"], false);
}

#[tokio::test]
async fn atomic_batch_rolls_back_every_task_and_event_on_one_bad_item() {
    let api = Api::new().await;
    api.create_ok("First").await;
    api.create_ok("Second").await;
    let path = format!("{TASKS}:batchUpdate");
    // The final field error occurs after an earlier item's successful writes in the transaction.
    let r = api
        .call(
            "tok-ann",
            "POST",
            &path,
            &path,
            &[],
            Some(json!({"items":[
        {"key":"T-1","patch":{"status":"in_progress"},"if_match":1},
        {"key":"T-2","patch":{"title":" "}}
    ],"atomic":true})),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body[0]["status"], 409);
    assert_eq!(r.body[1]["status"], 422);
    assert_eq!(r.body[1]["problem"]["code"], "validation_failed");
    for key in ["T-1", "T-2"] {
        let task = api.get("tok-ann", key).await;
        assert_eq!(task.body["version"], 1);
        assert_eq!(task.body["status"], "todo");
    }
    assert!(api.fx.events("tasks.task.updated").await.is_empty());
    let r=api.call("tok-ann","POST",&path,&path,&[],Some(json!({"items":[{"key":"T-1","patch":{"priority":"high"}},{"key":"T-999","patch":{}}]}))).await;
    assert_eq!(r.status, 200);
    assert_eq!(r.body[1]["status"], 404);
    assert_eq!(api.get("tok-ann", "T-1").await.body["version"], 1);
}

#[tokio::test]
async fn non_atomic_batch_reports_each_version_or_problem_and_events_share_correlation() {
    let api = Api::new().await;
    api.create_ok("First").await;
    api.create_ok("Second").await;
    let path = format!("{TASKS}:batchUpdate");
    let r = api
        .call(
            "tok-ann",
            "POST",
            &path,
            &path,
            &[("X-Request-Id", "019a0000-0000-7000-8000-000000000042")],
            Some(json!({"items":[
        {"key":"T-1","patch":{"priority":"high"},"if_match":1},
        {"key":"T-999","patch":{}},
        {"key":"T-2","patch":{"status":"done"},"if_match":1},
        {"key":"T-1","patch":{"priority":"low"},"if_match":1}
    ],"atomic":false})),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body[0], json!({"key":"T-1","status":200,"version":2}));
    assert_eq!(r.body[1]["problem"]["code"], "not_found");
    assert_eq!(r.body[2], json!({"key":"T-2","status":200,"version":2}));
    assert_eq!(r.body[3]["status"], 412);
    let events = api.fx.events("tasks.task.updated").await;
    assert_eq!(events.len(), 2);
    assert_eq!(
        events[0].get::<uuid::Uuid, _>("correlation_id"),
        events[1].get::<uuid::Uuid, _>("correlation_id")
    );
    assert_eq!(
        events[0].get::<uuid::Uuid, _>("correlation_id").to_string(),
        "019a0000-0000-7000-8000-000000000042"
    );
}

#[tokio::test]
async fn batches_refuse_201_items_and_agents_21_items_before_writing() {
    let api = Api::new().await;
    api.create_ok("Limit").await;
    let path = format!("{TASKS}:batchUpdate");
    for (token, count, status) in [("tok-ann", 201, 422), ("tok-agent", 21, 403)] {
        let items = vec![json!({"key":"T-1","patch":{"priority":"high"}}); count];
        let r = api
            .call(
                token,
                "POST",
                &path,
                &path,
                &[],
                Some(json!({"items":items})),
            )
            .await;
        assert_eq!(r.status, status, "{}", r.body);
    }
    assert!(api.fx.events("tasks.task.updated").await.is_empty());
}

#[tokio::test]
async fn atomic_batch_locks_all_target_columns_and_returns_only_versions() {
    let api = Api::new().await;
    api.create_ok("Todo").await;
    assert_eq!(
        api.create("tok-ann", json!({"title":"Backlog","status":"backlog"}))
            .await
            .status,
        201
    );
    let path = format!("{TASKS}:batchUpdate");
    let r = api
        .call(
            "tok-ann",
            "POST",
            &path,
            &path,
            &[],
            Some(json!({"items":[
        {"key":"T-2","patch":{"status":"todo"}},
        {"key":"T-1","patch":{"status":"backlog"}}
    ],"atomic":true})),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(
        r.body,
        json!([{"key":"T-2","status":200,"version":2},{"key":"T-1","status":200,"version":2}])
    );
    assert_eq!(api.get("tok-ann", "T-1").await.body["status"], "backlog");
    assert_eq!(api.get("tok-ann", "T-2").await.body["status"], "todo");
    let events = api.fx.events("tasks.task.updated").await;
    assert_eq!(events.len(), 2);
    assert_eq!(
        events[0].get::<uuid::Uuid, _>("correlation_id"),
        events[1].get::<uuid::Uuid, _>("correlation_id")
    );
}

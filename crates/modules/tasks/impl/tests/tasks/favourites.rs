//! Per-user task favourites: HTTP routes, readability, privacy lifecycle and purge.
use super::support::{
    Fx, create,
    http::{Api, TASKS},
    jobs::expire,
    member, user,
};
use serde_json::{Value, json};
use wrapt_privacy_api::{
    EraseAction, EraseMode, LegalHolds, PrivacyCtx, PrivacyHandler as _, SubjectIdentifiers,
    SubjectKind,
};
use wrapt_tasks::TasksPrivacy;

async fn mark(api: &Api, token: &str, key: &str, verb: &str) -> u16 {
    let uri = format!("{TASKS}/{key}:{verb}");
    let template = format!("{TASKS}/{{key}}:{verb}");
    api.call(token, "POST", &template, &uri, &[], None)
        .await
        .status
}

async fn keys(api: &Api, token: &str) -> Vec<String> {
    let uri = format!("{TASKS}:favourites");
    let reply = api.call(token, "GET", &uri, &uri, &[], None).await;
    assert_eq!(reply.status, 200, "{:?}", reply.body);
    serde_json::from_value(reply.body["keys"].clone()).unwrap()
}

#[tokio::test]
async fn favourite_and_unfavourite_are_idempotent_and_listed_per_viewer() {
    let api = Api::new().await;
    let a = api.create_ok("Fictional first").await["key"]
        .as_str()
        .unwrap()
        .to_owned();
    let b = api.create_ok("Fictional second").await["key"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(keys(&api, "tok-ann").await.is_empty());
    for _ in 0..2 {
        assert_eq!(mark(&api, "tok-ann", &a, "favourite").await, 204);
    }
    assert_eq!(mark(&api, "tok-ann", &b, "favourite").await, 204);
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM tasks.favourite")
        .fetch_one(api.fx.test.admin())
        .await
        .unwrap();
    assert_eq!(rows, 2);
    let mut got = keys(&api, "tok-ann").await;
    got.sort();
    let mut want = vec![a.clone(), b.clone()];
    want.sort();
    assert_eq!(got, want);
    // Another user's list does not show them.
    assert!(keys(&api, "tok-bob").await.is_empty());
    assert_eq!(mark(&api, "tok-bob", &a, "favourite").await, 204);
    for _ in 0..2 {
        assert_eq!(mark(&api, "tok-ann", &a, "unfavourite").await, 204);
    }
    assert_eq!(keys(&api, "tok-ann").await, vec![b]);
    assert_eq!(keys(&api, "tok-bob").await, vec![a]);
    assert_eq!(mark(&api, "tok-ann", "T-99999", "favourite").await, 404);
    assert_eq!(mark(&api, "tok-ann", "T-99999", "unfavourite").await, 404);
}

#[tokio::test]
async fn an_unreadable_task_cannot_be_favourited_and_drops_out_when_it_becomes_unreadable() {
    let api = Api::new().await;
    let fx = &api.fx;
    let secret = fx
        .service
        .create(
            &fx.cx(member(2)),
            serde_json::from_value(json!({
                "title": "Fictional restricted", "type": "dev",
                "visibility": "restricted", "principals": [user(2)]
            }))
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(mark(&api, "tok-ann", &secret.key, "favourite").await, 404);
    // Readable first, then narrowed: the stored row stays but the list hides it.
    let shared = fx
        .service
        .create(
            &fx.cx(member(2)),
            serde_json::from_value(json!({"title": "Fictional shared", "type": "dev"})).unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(mark(&api, "tok-ann", &shared.key, "favourite").await, 204);
    assert_eq!(keys(&api, "tok-ann").await, vec![shared.key.clone()]);
    sqlx::query("UPDATE tasks.task SET visibility='restricted', acl_principals=$2 WHERE id=$1")
        .bind(shared.id.as_uuid())
        .bind(vec![user(2).as_uuid()])
        .execute(fx.test.admin())
        .await
        .unwrap();
    assert!(keys(&api, "tok-ann").await.is_empty());
}

#[tokio::test]
async fn a_deleted_task_drops_out_of_the_list() {
    let api = Api::new().await;
    let key = api.create_ok("Fictional doomed").await["key"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(mark(&api, "tok-ann", &key, "favourite").await, 204);
    let cx = api.fx.cx(member(1));
    api.fx.service.delete(&cx, &key, None).await.unwrap();
    assert!(keys(&api, "tok-ann").await.is_empty());
}

fn subject(n: u128) -> SubjectIdentifiers {
    let mut s = SubjectIdentifiers::new(SubjectKind::Staff);
    s.user_ids = vec![user(n).as_uuid()];
    s.normalized()
}

fn handler(f: &Fx) -> TasksPrivacy {
    TasksPrivacy::new(f.deps.clone())
}

fn pcx(f: &Fx) -> PrivacyCtx {
    PrivacyCtx::system("tasks", f.clock.clone(), LegalHolds::empty(), None)
}

#[tokio::test]
async fn privacy_discovers_exports_and_erases_favourites() {
    let f = Fx::new().await;
    let task = f
        .service
        .create(&f.cx(member(1)), create("Fictional fav"))
        .await
        .unwrap();
    for n in [2, 3] {
        sqlx::query("INSERT INTO tasks.favourite (task_id, user_id) VALUES ($1, $2)")
            .bind(task.id.as_uuid())
            .bind(user(n).as_uuid())
            .execute(f.test.admin())
            .await
            .unwrap();
    }
    let h = handler(&f);
    let cx = pcx(&f);
    let found = h.find(&cx, &subject(2)).await.unwrap();
    let hit = found
        .iter()
        .find(|x| x.store == "tasks.favourite")
        .expect("favourites are discovered");
    assert_eq!(hit.count, 1);
    let bundle = h.export(&cx, &subject(2)).await.unwrap();
    let section = bundle
        .sections
        .iter()
        .find(|s| s.store == "tasks.favourite")
        .expect("favourites are exported");
    assert_eq!(section.rows.len(), 1);
    assert_eq!(section.rows[0].data["ref"], Value::String(task.key.clone()));
    assert!(section.rows[0].acl.is_some());

    let kept = h
        .erase(&cx, &subject(2), EraseMode::Pseudonymize)
        .await
        .unwrap();
    assert!(
        kept.entries
            .iter()
            .all(|e| !(e.store == "tasks.favourite" && e.action == EraseAction::Deleted))
    );
    let report = h.erase(&cx, &subject(2), EraseMode::Delete).await.unwrap();
    let deleted: u64 = report
        .entries
        .iter()
        .filter(|e| e.store == "tasks.favourite" && e.action == EraseAction::Deleted)
        .map(|e| e.count)
        .sum();
    assert_eq!(deleted, 1);
    let left: Vec<uuid::Uuid> = sqlx::query_scalar("SELECT user_id FROM tasks.favourite")
        .fetch_all(f.test.admin())
        .await
        .unwrap();
    assert_eq!(left, vec![user(3).as_uuid()]);
}

#[tokio::test]
async fn purging_a_favourited_task_removes_its_favourites() {
    let f = Fx::new().await;
    f.clock.set("2026-10-01T12:00:00Z".parse().unwrap());
    let cx = f.cx(member(1));
    let task = f
        .service
        .create(&cx, create("Fictional purged"))
        .await
        .unwrap();
    for n in [1, 2] {
        sqlx::query("INSERT INTO tasks.favourite (task_id, user_id) VALUES ($1, $2)")
            .bind(task.id.as_uuid())
            .bind(user(n).as_uuid())
            .execute(f.test.admin())
            .await
            .unwrap();
    }
    f.service.delete(&cx, &task.key, None).await.unwrap();
    f.clock.set("2026-11-15T12:00:00Z".parse().unwrap());
    expire(&f, Default::default()).await;
    let gone: bool = sqlx::query_scalar("SELECT NOT EXISTS(SELECT 1 FROM tasks.task WHERE id=$1)")
        .bind(task.id.as_uuid())
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert!(gone);
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM tasks.favourite")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(left, 0);
}

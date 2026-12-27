//! The demo dataset in Tasks (OS6f, ADR-0120 section 7): apply, tags, removal and what a person
//! changed. Fictional data only.
use super::support::{Fx, admin, create, member};
use wrapt_tasks_api::{Priority, TaskPatch, TasksError};

const COUNT: u32 = 8;

async fn tags(f: &Fx) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM tasks.demo_record")
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

async fn live_tagged(f: &Fx) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM tasks.task t JOIN tasks.demo_record d ON d.entity_key = 'T-' || t.number \
         WHERE t.deleted_at IS NULL",
    )
    .fetch_one(f.test.admin())
    .await
    .unwrap()
}

async fn live_tasks(f: &Fx) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM tasks.task WHERE deleted_at IS NULL")
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

async fn key_of(f: &Fx, slug: &str) -> String {
    sqlx::query_scalar("SELECT entity_key FROM tasks.demo_record WHERE slug = $1")
        .bind(slug)
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn apply_creates_the_documented_tasks_all_tagged_in_the_first_project() {
    let f = Fx::new().await;
    let cx = f.cx(admin(1));
    let created = wrapt_tasks::apply_demo(&f.deps, &cx).await.unwrap();
    assert_eq!(created, COUNT);
    assert_eq!(tags(&f).await, i64::from(COUNT));
    assert_eq!(live_tagged(&f).await, i64::from(COUNT));
    let outside: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM tasks.task WHERE platform_project_id IS DISTINCT FROM $1",
    )
    .bind(wrapt_projects_api::DEFAULT_PROJECT_ID)
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert_eq!(outside, 0);
    let others: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM tasks.task WHERE assignee_id IS NOT NULL AND assignee_id <> $1",
    )
    .bind(admin(1).user_id.as_uuid())
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert_eq!(others, 0, "no assignee but the caller");
    let (versions_match,): (bool,) = sqlx::query_as(
        "SELECT bool_and(t.version = d.version) FROM tasks.task t \
         JOIN tasks.demo_record d ON d.entity_key = 'T-' || t.number",
    )
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert!(versions_match, "each tag holds the version the seeder left");
    assert_eq!(
        wrapt_tasks::demo_status(&f.deps).await.unwrap(),
        u64::from(COUNT)
    );
}

#[tokio::test]
async fn a_second_apply_creates_nothing() {
    let f = Fx::new().await;
    let cx = f.cx(admin(1));
    wrapt_tasks::apply_demo(&f.deps, &cx).await.unwrap();
    assert_eq!(wrapt_tasks::apply_demo(&f.deps, &cx).await.unwrap(), 0);
    assert_eq!(tags(&f).await, i64::from(COUNT));
    assert_eq!(live_tasks(&f).await, i64::from(COUNT));
}

#[tokio::test]
async fn two_concurrent_applies_create_each_slug_once() {
    let f = Fx::new().await;
    let (a, b) = (f.cx(admin(1)), f.cx(admin(1)));
    let (x, y) = tokio::join!(
        wrapt_tasks::apply_demo(&f.deps, &a),
        wrapt_tasks::apply_demo(&f.deps, &b)
    );
    assert_eq!(x.unwrap() + y.unwrap(), COUNT);
    assert_eq!(tags(&f).await, i64::from(COUNT));
    assert_eq!(live_tasks(&f).await, i64::from(COUNT));
}

#[tokio::test]
async fn remove_leaves_no_active_demo_task_and_no_tag() {
    let f = Fx::new().await;
    let cx = f.cx(admin(1));
    wrapt_tasks::apply_demo(&f.deps, &cx).await.unwrap();
    let out = wrapt_tasks::remove_demo(&f.deps, &cx).await.unwrap();
    assert_eq!((out.removed, out.kept), (COUNT, 0));
    assert_eq!(tags(&f).await, 0);
    assert_eq!(live_tasks(&f).await, 0);
    // A re-apply after removal creates fresh records.
    assert_eq!(wrapt_tasks::apply_demo(&f.deps, &cx).await.unwrap(), COUNT);
    assert_eq!(live_tasks(&f).await, i64::from(COUNT));
}

#[tokio::test]
async fn a_task_a_person_edited_is_kept_reported_and_its_tag_dropped() {
    let f = Fx::new().await;
    let cx = f.cx(admin(1));
    wrapt_tasks::apply_demo(&f.deps, &cx).await.unwrap();
    let key = key_of(&f, "plan").await;
    let before = f.service.get(&cx, &key).await.unwrap();
    f.service
        .update(
            &cx,
            &key,
            TaskPatch {
                priority: Some(Priority::Low),
                ..Default::default()
            },
            Some(before.version),
        )
        .await
        .unwrap();
    let out = wrapt_tasks::remove_demo(&f.deps, &cx).await.unwrap();
    assert_eq!((out.removed, out.kept), (COUNT - 1, 1));
    assert_eq!(tags(&f).await, 0);
    assert_eq!(live_tasks(&f).await, 1);
    assert!(f.service.get(&cx, &key).await.is_ok());
}

#[tokio::test]
async fn a_task_created_by_a_person_is_untouched() {
    let f = Fx::new().await;
    let cx = f.cx(admin(1));
    let mine = f
        .service
        .create(&f.cx(member(2)), create("A task of my own"))
        .await
        .unwrap();
    wrapt_tasks::apply_demo(&f.deps, &cx).await.unwrap();
    wrapt_tasks::remove_demo(&f.deps, &cx).await.unwrap();
    let after = f.service.get(&cx, &mine.key).await.unwrap();
    assert!(after.deleted_at.is_none());
    assert_eq!(after.version, mine.version);
    assert_eq!(live_tasks(&f).await, 1);
}

#[tokio::test]
async fn a_demo_parent_with_a_person_made_subtask_is_kept() {
    let f = Fx::new().await;
    let cx = f.cx(admin(1));
    wrapt_tasks::apply_demo(&f.deps, &cx).await.unwrap();
    let parent = key_of(&f, "plan").await;
    let mut input = create("A subtask I added");
    input.parent = Some(parent.clone());
    let child = f.service.create(&cx, input).await.unwrap();
    // The person's subtask bumps nothing the tag compares, but the parent must stay.
    let out = wrapt_tasks::remove_demo(&f.deps, &cx).await.unwrap();
    assert_eq!(out.kept, 1);
    assert_eq!(out.removed, COUNT - 1);
    assert_eq!(tags(&f).await, 0);
    assert!(
        f.service
            .get(&cx, &parent)
            .await
            .unwrap()
            .deleted_at
            .is_none()
    );
    assert!(
        f.service
            .get(&cx, &child.key)
            .await
            .unwrap()
            .deleted_at
            .is_none()
    );
}

#[tokio::test]
async fn an_edit_between_the_check_and_the_removal_keeps_the_task() {
    let f = Fx::new().await;
    let cx = f.cx(admin(1));
    wrapt_tasks::apply_demo(&f.deps, &cx).await.unwrap();
    let key = key_of(&f, "plan").await;
    // A person's edit holds the row; the removal waits for it and then sees the new version.
    let mut tx = f.test.admin().begin().await.unwrap();
    sqlx::query("SELECT 1 FROM tasks.task WHERE number = $1 FOR UPDATE")
        .bind(key.trim_start_matches("T-").parse::<i64>().unwrap())
        .execute(&mut *tx)
        .await
        .unwrap();
    let (deps, cx2) = (f.deps.clone(), f.cx(admin(1)));
    let removal = tokio::spawn(async move { wrapt_tasks::remove_demo(&deps, &cx2).await });
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    sqlx::query(
        "UPDATE tasks.task SET version = version + 1, title = 'Edited meanwhile' WHERE number = $1",
    )
    .bind(key.trim_start_matches("T-").parse::<i64>().unwrap())
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let out = removal.await.unwrap().unwrap();
    assert_eq!((out.removed, out.kept), (COUNT - 1, 1));
    assert!(f.service.get(&cx, &key).await.unwrap().deleted_at.is_none());
}

#[tokio::test]
async fn a_fenced_module_answers_unavailable() {
    let f = Fx::new().await;
    let cx = f.cx(admin(1));
    sqlx::query("UPDATE tasks.purge_fence SET purging_since = now()")
        .execute(f.test.admin())
        .await
        .unwrap();
    assert_eq!(
        wrapt_tasks::apply_demo(&f.deps, &cx).await,
        Err(TasksError::Unavailable)
    );
    assert_eq!(
        wrapt_tasks::remove_demo(&f.deps, &cx).await.map(|_| ()),
        Err(TasksError::Unavailable)
    );
    assert_eq!(
        wrapt_tasks::demo_status(&f.deps).await,
        Err(TasksError::Unavailable)
    );
    assert_eq!(tags(&f).await, 0);
}

/// A person edits `plan` (SQL stands in for a service update) right after the seeder tagged
/// `feedback`, while apply is still creating the remaining fixtures.
#[tokio::test]
async fn an_edit_made_while_apply_is_still_creating_is_not_adopted_by_its_tag() {
    let f = Fx::new().await;
    let cx = f.cx(admin(1));
    sqlx::raw_sql(
        "CREATE FUNCTION tasks.test_person_edit() RETURNS trigger LANGUAGE plpgsql AS $$ \
         BEGIN \
           UPDATE tasks.task SET version = version + 1 \
            WHERE 'T-' || number = (SELECT entity_key FROM tasks.demo_record WHERE slug = 'plan'); \
           RETURN NEW; \
         END $$; \
         CREATE TRIGGER test_person_edit AFTER INSERT ON tasks.demo_record \
           FOR EACH ROW WHEN (NEW.slug = 'feedback') EXECUTE FUNCTION tasks.test_person_edit()",
    )
    .execute(f.test.admin())
    .await
    .unwrap();
    wrapt_tasks::apply_demo(&f.deps, &cx).await.unwrap();
    let key = key_of(&f, "plan").await;
    let out = wrapt_tasks::remove_demo(&f.deps, &cx).await.unwrap();
    assert!(out.kept >= 1, "the edited task is reported kept: {out:?}");
    assert!(
        f.service.get(&cx, &key).await.is_ok(),
        "the edit is not deleted"
    );
    assert_eq!(tags(&f).await, 0);
}

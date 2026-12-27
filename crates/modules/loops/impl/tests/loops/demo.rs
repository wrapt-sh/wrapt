//! The demo dataset in Loops (OS6f, ADR-0120 section 7): one draft loop that needs a Notes space,
//! tagged, archived again on removal. Loops has no purge fence. Fictional data only.
use super::support::{Fx, member, sandbox_def};
use wrapt_loops_api::UpdateLoop;

const SPACE: &str = "019a0000-0000-7000-8000-0000000000a1";

async fn tags(f: &Fx) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM loops.demo_record")
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

async fn status_of_tagged(f: &Fx) -> String {
    sqlx::query_scalar(
        "SELECT l.status FROM loops.loop l JOIN loops.demo_record d ON d.entity_key = 'L-' || l.number",
    )
    .fetch_one(f.test.admin())
    .await
    .unwrap()
}

async fn live_loops(f: &Fx) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM loops.loop WHERE status <> 'archived'")
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn apply_creates_one_tagged_draft_loop_in_the_first_project() {
    let f = Fx::new().await;
    let cx = f.admin_cx();
    let out = wrapt_loops::apply_demo(&f.deps, &cx, Some(SPACE.to_owned()))
        .await
        .unwrap();
    assert_eq!((out.created, out.skipped), (1, None));
    assert_eq!(tags(&f).await, 1);
    assert_eq!(status_of_tagged(&f).await, "draft");
    let project: Option<uuid::Uuid> = sqlx::query_scalar("SELECT project_id FROM loops.loop")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(project, Some(wrapt_projects_api::DEFAULT_PROJECT_ID));
    let (matches,): (bool,) = sqlx::query_as(
        "SELECT l.version = d.version FROM loops.loop l \
         JOIN loops.demo_record d ON d.entity_key = 'L-' || l.number",
    )
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert!(matches);
    assert_eq!(wrapt_loops::demo_status(&f.deps).await.unwrap(), 1);
}

#[tokio::test]
async fn a_second_apply_creates_nothing() {
    let f = Fx::new().await;
    let cx = f.admin_cx();
    wrapt_loops::apply_demo(&f.deps, &cx, Some(SPACE.to_owned()))
        .await
        .unwrap();
    let again = wrapt_loops::apply_demo(&f.deps, &cx, Some(SPACE.to_owned()))
        .await
        .unwrap();
    assert_eq!(again.created, 0);
    assert_eq!(tags(&f).await, 1);
    assert_eq!(live_loops(&f).await, 1);
}

#[tokio::test]
async fn two_concurrent_applies_create_the_loop_once() {
    let f = Fx::new().await;
    let (a, b) = (f.admin_cx(), f.admin_cx());
    let space = Some(SPACE.to_owned());
    let (x, y) = tokio::join!(
        wrapt_loops::apply_demo(&f.deps, &a, space.clone()),
        wrapt_loops::apply_demo(&f.deps, &b, space.clone())
    );
    assert_eq!(x.unwrap().created + y.unwrap().created, 1);
    assert_eq!(tags(&f).await, 1);
    assert_eq!(live_loops(&f).await, 1);
}

#[tokio::test]
async fn without_a_notes_space_apply_skips_with_a_reason() {
    let f = Fx::new().await;
    let out = wrapt_loops::apply_demo(&f.deps, &f.admin_cx(), None)
        .await
        .unwrap();
    assert_eq!((out.created, out.skipped), (0, Some("no_space")));
    assert_eq!(tags(&f).await, 0);
    assert_eq!(live_loops(&f).await, 0);
}

#[tokio::test]
async fn remove_archives_the_loop_and_leaves_no_tag() {
    let f = Fx::new().await;
    let cx = f.admin_cx();
    wrapt_loops::apply_demo(&f.deps, &cx, Some(SPACE.to_owned()))
        .await
        .unwrap();
    let out = wrapt_loops::remove_demo(&f.deps, &cx).await.unwrap();
    assert_eq!((out.removed, out.kept), (1, 0));
    assert_eq!(tags(&f).await, 0);
    assert_eq!(live_loops(&f).await, 0);
    // A re-apply after removal creates a fresh loop.
    let again = wrapt_loops::apply_demo(&f.deps, &cx, Some(SPACE.to_owned()))
        .await
        .unwrap();
    assert_eq!(again.created, 1);
    assert_eq!(live_loops(&f).await, 1);
}

#[tokio::test]
async fn a_loop_a_person_edited_is_kept_reported_and_its_tag_dropped() {
    let f = Fx::new().await;
    let cx = f.admin_cx();
    wrapt_loops::apply_demo(&f.deps, &cx, Some(SPACE.to_owned()))
        .await
        .unwrap();
    let key: String = sqlx::query_scalar("SELECT entity_key FROM loops.demo_record")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    f.service
        .update(
            &cx,
            &key,
            UpdateLoop {
                name: Some("My own digest".into()),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    let out = wrapt_loops::remove_demo(&f.deps, &cx).await.unwrap();
    assert_eq!((out.removed, out.kept), (0, 1));
    assert_eq!(tags(&f).await, 0);
    assert_eq!(live_loops(&f).await, 1);
}

#[tokio::test]
async fn a_loop_created_by_a_person_is_untouched() {
    let f = Fx::new().await;
    let mine = f.create("A loop of my own", sandbox_def("x")).await;
    let cx = f.admin_cx();
    wrapt_loops::apply_demo(&f.deps, &cx, Some(SPACE.to_owned()))
        .await
        .unwrap();
    wrapt_loops::remove_demo(&f.deps, &cx).await.unwrap();
    let after = f
        .service
        .get(&f.cx(member(1)), &mine.loop_.key)
        .await
        .unwrap();
    assert_eq!(after.loop_.version, mine.loop_.version);
    assert_ne!(after.loop_.status.as_str(), "archived");
    assert_eq!(live_loops(&f).await, 1);
}

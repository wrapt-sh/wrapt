//! The demo dataset in Meetings (OS6f, ADR-0120 section 7): two fictional meetings with a
//! transcript and a summary, tagged, removed through the module's own delete (the tombstone
//! stays). Fictional data only.
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::principal::Role;
use wrapt_meetings_api::MeetingsError;

use super::support::Fx;

const ADMIN: u128 = 4;
const COUNT: u32 = 2;

async fn tags(f: &Fx) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM meetings.demo_record")
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

async fn count(f: &Fx, sql: &'static str) -> i64 {
    sqlx::query_scalar(sql)
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

async fn live(f: &Fx) -> i64 {
    count(
        f,
        "SELECT count(*) FROM meetings.meeting WHERE deleted_at IS NULL",
    )
    .await
}

#[tokio::test]
async fn apply_creates_two_tagged_meetings_with_transcript_and_no_media_or_tasks() {
    let f = Fx::new().await;
    let cx = f.session(ADMIN, Role::Admin);
    let created = wrapt_meetings::apply_demo(&f.deps, &cx).await.unwrap();
    assert_eq!(created, COUNT);
    assert_eq!(tags(&f).await, i64::from(COUNT));
    assert_eq!(live(&f).await, i64::from(COUNT));
    let rows = sqlx::query(
        "SELECT m.status, m.owner_user_id, m.version = d.version AS tagged, \
                (SELECT count(*) FROM meetings.transcript_segment s \
                   JOIN meetings.transcript t ON t.id = s.transcript_id \
                  WHERE t.capture_id = m.primary_capture_id) AS lines \
         FROM meetings.meeting m JOIN meetings.demo_record d ON d.entity_key = 'M-' || m.number",
    )
    .fetch_all(f.test.admin())
    .await
    .unwrap();
    assert_eq!(rows.len(), 2);
    for r in rows {
        assert_eq!(r.get::<String, _>("status"), "imported");
        assert_eq!(
            r.get::<Option<Uuid>, _>("owner_user_id"),
            Some(super::support::user(ADMIN).as_uuid())
        );
        assert!(r.get::<bool, _>("tagged"), "the tag holds the version left");
        assert!(r.get::<i64, _>("lines") > 0);
    }
    assert_eq!(
        count(&f, "SELECT count(*) FROM meetings.recording").await,
        0
    );
    assert_eq!(
        count(&f, "SELECT count(*) FROM meetings.action_item").await,
        0
    );
    let emails: Vec<Option<String>> = sqlx::query_scalar("SELECT email FROM meetings.participant")
        .fetch_all(f.test.admin())
        .await
        .unwrap();
    assert!(
        emails.iter().flatten().all(|e| e.ends_with(".example")),
        "{emails:?}"
    );
    assert_eq!(
        wrapt_meetings::demo_status(&f.deps).await.unwrap(),
        u64::from(COUNT)
    );
}

#[tokio::test]
async fn a_second_apply_creates_nothing() {
    let f = Fx::new().await;
    let cx = f.session(ADMIN, Role::Admin);
    wrapt_meetings::apply_demo(&f.deps, &cx).await.unwrap();
    assert_eq!(wrapt_meetings::apply_demo(&f.deps, &cx).await.unwrap(), 0);
    assert_eq!(tags(&f).await, i64::from(COUNT));
    assert_eq!(live(&f).await, i64::from(COUNT));
}

#[tokio::test]
async fn two_concurrent_applies_create_each_meeting_once() {
    let f = Fx::new().await;
    let (a, b) = (f.session(ADMIN, Role::Admin), f.session(ADMIN, Role::Admin));
    let (x, y) = tokio::join!(
        wrapt_meetings::apply_demo(&f.deps, &a),
        wrapt_meetings::apply_demo(&f.deps, &b)
    );
    assert_eq!(x.unwrap() + y.unwrap(), COUNT);
    assert_eq!(tags(&f).await, i64::from(COUNT));
    assert_eq!(live(&f).await, i64::from(COUNT));
}

#[tokio::test]
async fn remove_deletes_through_the_module_and_leaves_tombstones_and_no_tag() {
    let f = Fx::new().await;
    let cx = f.session(ADMIN, Role::Admin);
    wrapt_meetings::apply_demo(&f.deps, &cx).await.unwrap();
    let out = wrapt_meetings::remove_demo(&f.deps, &cx).await.unwrap();
    assert_eq!((out.removed, out.kept), (COUNT, 0));
    assert_eq!(tags(&f).await, 0);
    assert_eq!(live(&f).await, 0);
    // The tombstone stays (key, title, date); the content is gone.
    assert_eq!(
        count(
            &f,
            "SELECT count(*) FROM meetings.meeting WHERE deleted_at IS NOT NULL"
        )
        .await,
        2
    );
    assert_eq!(
        count(&f, "SELECT count(*) FROM meetings.transcript_segment").await,
        0
    );
    // A re-apply after removal creates fresh meetings.
    assert_eq!(
        wrapt_meetings::apply_demo(&f.deps, &cx).await.unwrap(),
        COUNT
    );
    assert_eq!(live(&f).await, i64::from(COUNT));
}

#[tokio::test]
async fn a_meeting_a_person_edited_is_kept_reported_and_its_tag_dropped() {
    let f = Fx::new().await;
    let cx = f.session(ADMIN, Role::Admin);
    wrapt_meetings::apply_demo(&f.deps, &cx).await.unwrap();
    sqlx::query(
        "UPDATE meetings.meeting SET version = version + 1 WHERE id = \
         (SELECT id FROM meetings.meeting ORDER BY number LIMIT 1)",
    )
    .execute(f.test.admin())
    .await
    .unwrap();
    let out = wrapt_meetings::remove_demo(&f.deps, &cx).await.unwrap();
    assert_eq!((out.removed, out.kept), (COUNT - 1, 1));
    assert_eq!(tags(&f).await, 0);
    assert_eq!(live(&f).await, 1);
}

#[tokio::test]
async fn a_meeting_under_a_legal_hold_is_kept() {
    let f = Fx::new().await;
    let cx = f.session(ADMIN, Role::Admin);
    wrapt_meetings::apply_demo(&f.deps, &cx).await.unwrap();
    let held: Uuid = sqlx::query_scalar("SELECT id FROM meetings.meeting ORDER BY number LIMIT 1")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    f.privacy.held_ids.lock().unwrap().push(held);
    let out = wrapt_meetings::remove_demo(&f.deps, &cx).await.unwrap();
    assert_eq!((out.removed, out.kept), (COUNT - 1, 1));
    assert_eq!(tags(&f).await, 0);
    assert_eq!(live(&f).await, 1);
}

#[tokio::test]
async fn a_meeting_made_by_a_person_is_untouched() {
    let f = Fx::new().await;
    let mine = f
        .process(
            &super::support::notes::NoteSpec::growth("not_mine", "evt-mine"),
            super::support::ai::growth_insights(),
        )
        .await;
    let before = f.meeting(mine).await.get::<i64, _>("version");
    let cx = f.session(ADMIN, Role::Admin);
    wrapt_meetings::apply_demo(&f.deps, &cx).await.unwrap();
    wrapt_meetings::remove_demo(&f.deps, &cx).await.unwrap();
    let after = f.meeting(mine).await;
    assert_eq!(after.get::<i64, _>("version"), before);
    assert!(
        after
            .get::<Option<wrapt_core::Timestamp>, _>("deleted_at")
            .is_none()
    );
}

#[tokio::test]
async fn a_fenced_module_answers_disabled() {
    let f = Fx::new().await;
    let cx = f.session(ADMIN, Role::Admin);
    sqlx::query("UPDATE meetings.purge_fence SET purging_since = now()")
        .execute(f.test.admin())
        .await
        .unwrap();
    assert_eq!(
        wrapt_meetings::apply_demo(&f.deps, &cx).await,
        Err(MeetingsError::Disabled)
    );
    assert_eq!(
        wrapt_meetings::remove_demo(&f.deps, &cx).await.map(|_| ()),
        Err(MeetingsError::Disabled)
    );
    assert_eq!(
        wrapt_meetings::demo_status(&f.deps).await,
        Err(MeetingsError::Disabled)
    );
    assert_eq!(tags(&f).await, 0);
}

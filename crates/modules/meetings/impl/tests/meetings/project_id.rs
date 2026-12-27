//! `meetings.meeting.project_id`, `meetings.series.project_id` and
//! `meetings.user_pref.import_project_id` (ADR-0112, PJ4 T1 and T2): indexed; `meeting` is NOT NULL
//! since PJ8a and `series` since PJ8b (the preference stays nullable), the frozen meeting and series
//! statements of the previous binary (N-1) are refused loudly (the known limit of a contract step, ADR-0003), and
//! every insert writes the project chosen for the person behind it.

use sqlx::query_scalar;
use uuid::Uuid;
use wrapt_db::Schema;
use wrapt_meetings::{CreatedFrom, NewMeeting, create_meeting};
use wrapt_projects_api::DEFAULT_PROJECT_ID;
use wrapt_testkit::TestDb;

use super::support::google::Cal;
use super::support::notes::{BEN, NoteSpec, PAT};
use super::support::{Fx, user};

/// The previous binary's meeting INSERT, frozen: do not edit it to fit a later schema.
const FROZEN_N1_MEETING: &str = "INSERT INTO meetings.meeting \
     (id, number, visibility, acl_principals, data_class, title, source_event_id, created_from, \
      status, created_at, updated_at, created_by, updated_by, created_via, updated_via) \
     VALUES ($1, 1, 'org', '{}', NULL, 'Old meeting', NULL, 'granola', 'awaiting_notes', now(), \
             now(), '00000000-0000-7000-8000-000000000001', \
             '00000000-0000-7000-8000-000000000001', '{}', '{}')";
/// The previous binary's series upsert, frozen.
const FROZEN_N1_SERIES: &str = "INSERT INTO meetings.series \
     (id, ical_uid, master_event_id, title, organiser_email) \
     VALUES ($1, 'uid-old', NULL, COALESCE('Old series', ''), NULL)";
/// The previous binary's series upsert as main writes it (the frozen one plus the project).
const N1_SERIES_WITH_PROJECT: &str = "INSERT INTO meetings.series \
     (id, ical_uid, master_event_id, title, organiser_email, project_id) \
     VALUES ($1, 'uid-old', NULL, COALESCE('Old series', ''), NULL, $2)";

async fn nullable_and_indexed(
    t: &TestDb,
    table: &str,
    column: &str,
    expected_nullable: &str,
    index_like: bool,
) {
    let nullable: String = query_scalar(
        "SELECT is_nullable FROM information_schema.columns WHERE table_schema = 'meetings' \
         AND table_name = $1 AND column_name = $2",
    )
    .bind(table)
    .bind(column)
    .fetch_one(t.admin())
    .await
    .unwrap();
    assert_eq!(nullable, expected_nullable, "{table}.{column}");
    let indexed: i64 = query_scalar(
        "SELECT count(*) FROM pg_indexes WHERE schemaname = 'meetings' AND tablename = $1 \
         AND indexdef LIKE '%(project_id)%'",
    )
    .bind(table)
    .fetch_one(t.admin())
    .await
    .unwrap();
    assert_eq!(indexed > 0, index_like, "{table} index");
}

#[tokio::test]
async fn the_meeting_and_series_columns_are_not_null_the_preference_stays_nullable_and_the_roots_are_indexed()
 {
    let t = TestDb::new().await.unwrap();
    nullable_and_indexed(&t, "meeting", "project_id", "NO", true).await;
    nullable_and_indexed(&t, "series", "project_id", "NO", true).await;
    let nullable: String = query_scalar(
        "SELECT is_nullable FROM information_schema.columns WHERE table_schema = 'meetings' \
         AND table_name = 'user_pref' AND column_name = 'import_project_id'",
    )
    .fetch_one(t.admin())
    .await
    .unwrap();
    assert_eq!(nullable, "YES");
}

#[tokio::test]
async fn frozen_n1_meeting_and_series_are_refused_and_the_series_with_a_project_works() {
    let t = TestDb::new().await.unwrap();
    let (m, s) = (Uuid::now_v7(), Uuid::now_v7());
    let error = sqlx::query(FROZEN_N1_MEETING)
        .bind(m)
        .execute(t.admin())
        .await
        .unwrap_err();
    assert_eq!(
        error.as_database_error().unwrap().code().as_deref(),
        Some("23502")
    );
    let error = sqlx::query(FROZEN_N1_SERIES)
        .bind(s)
        .execute(t.admin())
        .await
        .unwrap_err();
    assert_eq!(
        error.as_database_error().unwrap().code().as_deref(),
        Some("23502")
    );
    sqlx::query(N1_SERIES_WITH_PROJECT)
        .bind(s)
        .bind(DEFAULT_PROJECT_ID)
        .execute(t.admin())
        .await
        .unwrap();
    let p: Uuid = query_scalar("SELECT project_id FROM meetings.series WHERE id = $1")
        .bind(s)
        .fetch_one(t.admin())
        .await
        .unwrap();
    assert_eq!(p, DEFAULT_PROJECT_ID);
}

#[tokio::test]
async fn a_new_row_must_name_a_project_that_exists() {
    let t = TestDb::new().await.unwrap();
    let err = sqlx::query(
        "INSERT INTO meetings.series (id, ical_uid, project_id) VALUES ($1, 'uid-x', $2)",
    )
    .bind(Uuid::now_v7())
    .bind(Uuid::now_v7())
    .execute(t.admin())
    .await
    .unwrap_err();
    assert_eq!(
        err.as_database_error().unwrap().code().as_deref(),
        Some("23503")
    );
}

// ---- T2: writes carry the project --------------------------------------------------------------

async fn project(f: &Fx, slug: &str) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO projects.project (id, slug, name) VALUES ($1, $2, $2)")
        .bind(id)
        .bind(slug)
        .execute(f.test.admin())
        .await
        .unwrap();
    id
}

async fn meeting_project(f: &Fx, id: Uuid) -> Option<Uuid> {
    query_scalar("SELECT project_id FROM meetings.meeting WHERE id = $1")
        .bind(id)
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

async fn entity_project(f: &Fx, id: Uuid) -> Option<Uuid> {
    query_scalar("SELECT project_id FROM graph.entity WHERE id = $1")
        .bind(id)
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

async fn made(f: &Fx, project_id: Option<Uuid>) -> Uuid {
    let cx = f.cx();
    let mut tx = wrapt_db::Tx::begin(&f.deps.db, Schema::new("meetings"), &cx)
        .await
        .unwrap();
    let (id, _) = create_meeting(
        &f.graph,
        &mut tx,
        &cx,
        NewMeeting {
            title: "Fictional sync".to_owned(),
            created_from: CreatedFrom::Granola,
            source_event_id: None,
            acl: wrapt_graph::Acl::org(),
            project_id,
        },
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    id.as_uuid()
}

#[tokio::test]
async fn create_meeting_stores_the_project_in_the_row_and_the_graph() {
    let f = Fx::new().await;
    let b = project(&f, "beta").await;
    let id = made(&f, Some(b)).await;
    assert_eq!(meeting_project(&f, id).await, Some(b));
    assert_eq!(entity_project(&f, id).await, Some(b));
}

#[tokio::test]
async fn create_meeting_without_a_project_stores_the_default_project() {
    let f = Fx::new().await;
    let id = made(&f, None).await;
    assert_eq!(meeting_project(&f, id).await, Some(DEFAULT_PROJECT_ID));
    assert_eq!(entity_project(&f, id).await, Some(DEFAULT_PROJECT_ID));
}

fn ada() -> Uuid {
    user(1).as_uuid()
}

#[tokio::test]
async fn an_import_goes_to_the_note_takers_earliest_project_when_they_are_not_in_default() {
    let f = Fx::new().await;
    let (a, b) = (project(&f, "alpha").await, project(&f, "beta").await);
    f.projects.isolation(true);
    f.projects.member_of(ada(), &[a, b]);
    f.put_and_sync(&NoteSpec::growth("not_p1", "evt-p1")).await;
    let m = f.meeting_of_note("not_p1").await;
    assert_eq!(meeting_project(&f, m).await, Some(a));
    assert_eq!(entity_project(&f, m).await, Some(a));
}

#[tokio::test]
async fn the_preference_wins_while_it_is_a_membership_and_a_stale_one_falls_through() {
    let f = Fx::new().await;
    let (a, b, c) = (
        project(&f, "alpha").await,
        project(&f, "beta").await,
        project(&f, "gamma").await,
    );
    f.projects.isolation(true);
    f.projects.member_of(ada(), &[a, b]);
    sqlx::query("INSERT INTO meetings.user_pref (user_id, import_project_id) VALUES ($1, $2)")
        .bind(ada())
        .bind(b)
        .execute(f.test.admin())
        .await
        .unwrap();
    f.put_and_sync(&NoteSpec::growth("not_p2", "evt-p2")).await;
    assert_eq!(
        meeting_project(&f, f.meeting_of_note("not_p2").await).await,
        Some(b)
    );
    // Ada leaves B and the preference names a project she is not in: back to her only project.
    f.projects.member_of(ada(), &[a]);
    f.put_and_sync(&NoteSpec::growth("not_p3", "evt-p3")).await;
    assert_eq!(
        meeting_project(&f, f.meeting_of_note("not_p3").await).await,
        Some(a)
    );
    // And a preference for a project that no longer counts at all (not a membership of two).
    f.projects.member_of(ada(), &[a, c]);
    f.put_and_sync(&NoteSpec::growth("not_p4", "evt-p4")).await;
    assert_eq!(
        meeting_project(&f, f.meeting_of_note("not_p4").await).await,
        Some(a)
    );
}

#[tokio::test]
async fn a_member_of_default_and_another_project_imports_into_default() {
    let f = Fx::new().await;
    let a = project(&f, "alpha").await;
    f.projects.isolation(true);
    f.projects.member_of(ada(), &[a, DEFAULT_PROJECT_ID]);
    f.put_and_sync(&NoteSpec::growth("not_p5", "evt-p5")).await;
    assert_eq!(
        meeting_project(&f, f.meeting_of_note("not_p5").await).await,
        Some(DEFAULT_PROJECT_ID)
    );
}

#[tokio::test]
async fn two_note_owners_on_one_connection_land_in_their_own_projects() {
    let f = Fx::new().await;
    let (a, b) = (project(&f, "alpha").await, project(&f, "beta").await);
    f.projects.isolation(true);
    f.projects.member_of(ada(), &[a]);
    f.projects.member_of(user(2).as_uuid(), &[b]);
    f.put_and_sync(&NoteSpec::growth("not_p6", "evt-p6")).await;
    let mut ben = NoteSpec::growth("not_p7", "evt-p7");
    ben.owner = BEN;
    f.put_and_sync(&ben).await;
    assert_eq!(
        meeting_project(&f, f.meeting_of_note("not_p6").await).await,
        Some(a)
    );
    assert_eq!(
        meeting_project(&f, f.meeting_of_note("not_p7").await).await,
        Some(b)
    );
}

#[tokio::test]
async fn an_unmapped_owner_and_isolation_off_go_to_default() {
    let f = Fx::new().await;
    let a = project(&f, "alpha").await;
    f.projects.member_of(ada(), &[a]);
    // Isolation off: everything is Default whatever the memberships say.
    f.put_and_sync(&NoteSpec::growth("not_p8", "evt-p8")).await;
    assert_eq!(
        meeting_project(&f, f.meeting_of_note("not_p8").await).await,
        Some(DEFAULT_PROJECT_ID)
    );
    // Isolation on, a note-taker who is no user of ours: Default, not a project of an attendee.
    f.projects.isolation(true);
    let mut stranger = NoteSpec::growth("not_p9", "evt-p9");
    stranger.owner = PAT;
    f.put_and_sync(&stranger).await;
    assert_eq!(
        meeting_project(&f, f.meeting_of_note("not_p9").await).await,
        Some(DEFAULT_PROJECT_ID)
    );
}

#[tokio::test]
async fn a_calendar_meeting_and_its_series_land_in_the_event_owners_project() {
    let f = Fx::new().await;
    let a = project(&f, "alpha").await;
    f.projects.isolation(true);
    f.projects.member_of(ada(), &[a]);
    f.google.set_instances(
        "evt-pm",
        vec![
            Cal::new("evt-pm_1", "2026-10-21T10:00:00Z", "2026-10-21T10:30:00Z")
                .ical("uid-pm")
                .instance_of("evt-pm", "2026-10-21T10:00:00Z")
                .event(),
        ],
    );
    f.cal(
        &Cal::new("evt-pm", "2026-10-21T10:00:00Z", "2026-10-21T10:30:00Z")
            .ical("uid-pm")
            .master()
            .titled("Weekly growth"),
    )
    .await;
    let live = f.live_meetings().await;
    assert_eq!(live.len(), 1);
    assert_eq!(meeting_project(&f, live[0]).await, Some(a));
    assert_eq!(entity_project(&f, live[0]).await, Some(a));
    let series: Option<Uuid> =
        query_scalar("SELECT project_id FROM meetings.series WHERE ical_uid = 'uid-pm'")
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(
        series,
        Some(a),
        "a series takes its first meeting's project"
    );
}

/// A master creates its series before any occurrence exists. The series takes the
/// calendar owner's project at once, so a backfill that runs before the first occurrence cannot
/// hand it the Default project for good.
#[tokio::test]
async fn a_master_series_keeps_the_owners_project_through_a_backfill_before_its_first_occurrence() {
    let f = Fx::new().await;
    let a = project(&f, "alpha").await;
    f.projects.isolation(true);
    f.projects.member_of(ada(), &[a]);
    f.cal(
        &Cal::new("evt-pm", "2026-10-21T10:00:00Z", "2026-10-21T10:30:00Z")
            .ical("uid-pm")
            .master()
            .titled("Weekly growth"),
    )
    .await;
    let series = || async {
        query_scalar::<_, Option<Uuid>>(
            "SELECT project_id FROM meetings.series WHERE ical_uid = 'uid-pm'",
        )
        .fetch_one(f.test.admin())
        .await
        .unwrap()
    };
    assert_eq!(
        series().await,
        Some(a),
        "the master's series has the owner's project"
    );
    f.enqueue(wrapt_meetings::PROJECT_BACKFILL_KIND, serde_json::json!({}))
        .await;
    f.drain_jobs_now().await;
    assert_eq!(series().await, Some(a), "a backfill leaves it alone");
    f.cal(
        &Cal::new("evt-pm_1", "2026-10-21T10:00:00Z", "2026-10-21T10:30:00Z")
            .ical("uid-pm")
            .instance_of("evt-pm", "2026-10-21T10:00:00Z")
            .titled("Weekly growth"),
    )
    .await;
    let live = f.live_meetings().await;
    assert_eq!(live.len(), 1);
    assert_eq!(meeting_project(&f, live[0]).await, Some(a));
    assert_eq!(series().await, Some(a));
}

// ---- PJ8c (drop): the global unique is gone, the per-project one is the arbiter ----------------

#[tokio::test]
async fn the_series_global_unique_is_gone_and_the_per_project_one_is_the_arbiter() {
    let t = TestDb::new().await.unwrap();
    let row: (bool, bool, String) = sqlx::query_as(
        "SELECT i.indisunique, i.indisvalid,
                (SELECT string_agg(a.attname::text, ',' ORDER BY k.ord)
                   FROM unnest(i.indkey) WITH ORDINALITY k(attnum, ord)
                   JOIN pg_attribute a ON a.attrelid = i.indrelid AND a.attnum = k.attnum)
           FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid
          WHERE c.relname = 'series_project_ical_uid_key'",
    )
    .fetch_one(t.admin())
    .await
    .unwrap();
    assert_eq!(row, (true, true, "project_id,ical_uid".to_string()));
    let global: i64 = query_scalar(
        "SELECT count(*) FROM pg_constraint WHERE conname = 'series_ical_uid_key' \
         AND conrelid = 'meetings.series'::regclass",
    )
    .fetch_one(t.admin())
    .await
    .unwrap();
    assert_eq!(global, 0, "series_ical_uid_key is dropped");
    let second = Uuid::now_v7();
    sqlx::query("INSERT INTO projects.project (id, slug, name) VALUES ($1, 'halcyon', 'Halcyon')")
        .bind(second)
        .execute(t.admin())
        .await
        .unwrap();
    let insert =
        "INSERT INTO meetings.series (id, ical_uid, project_id) VALUES ($1, 'uid-shared', $2)";
    for project in [DEFAULT_PROJECT_ID, second] {
        sqlx::query(insert)
            .bind(Uuid::now_v7())
            .bind(project)
            .execute(t.admin())
            .await
            .unwrap();
    }
    let error = sqlx::query(insert)
        .bind(Uuid::now_v7())
        .bind(second)
        .execute(t.admin())
        .await
        .unwrap_err();
    assert_eq!(
        error.as_database_error().unwrap().constraint(),
        Some("series_project_ical_uid_key")
    );
}

/// The previous binary's arbiter (PJ8c writers, N-1) upserts against the schema; the binary from
/// before it (N-2, `ON CONFLICT (ical_uid)`) has no arbiter any more: 42P10, the documented limit.
#[tokio::test]
async fn the_previous_arbiter_upserts_and_the_n_minus_2_arbiter_fails_with_42p10() {
    let t = TestDb::new().await.unwrap();
    let n1 = "INSERT INTO meetings.series (id, ical_uid, project_id) VALUES ($1, 'uid-n1', $2) \
              ON CONFLICT (project_id, ical_uid) DO UPDATE SET title = 'again' RETURNING title";
    for _ in 0..2 {
        let title: String = query_scalar(n1)
            .bind(Uuid::now_v7())
            .bind(DEFAULT_PROJECT_ID)
            .fetch_one(t.admin())
            .await
            .unwrap();
        assert!(title == "again" || title.is_empty());
    }
    let rows: i64 = query_scalar("SELECT count(*) FROM meetings.series WHERE ical_uid = 'uid-n1'")
        .fetch_one(t.admin())
        .await
        .unwrap();
    assert_eq!(rows, 1);
    let n2 = "INSERT INTO meetings.series (id, ical_uid, project_id) VALUES ($1, 'uid-n1', $2) \
              ON CONFLICT (ical_uid) DO UPDATE SET title = 'again' RETURNING title";
    let error = sqlx::query(n2)
        .bind(Uuid::now_v7())
        .bind(DEFAULT_PROJECT_ID)
        .execute(t.admin())
        .await
        .unwrap_err();
    assert_eq!(
        error.as_database_error().unwrap().code().as_deref(),
        Some("42P10")
    );
}

/// The same UID in two projects gives two rows, each in its own project, through the real writer.
#[tokio::test]
async fn a_series_uid_in_two_projects_gives_each_project_its_own_row() {
    let f = Fx::new().await;
    let a = project(&f, "alpha").await;
    let b = project(&f, "bravo").await;
    f.projects.isolation(true);
    for (member, event) in [(a, "evt-pm"), (b, "evt-pm-2")] {
        f.projects.member_of(ada(), &[member]);
        f.cal(
            &Cal::new(event, "2026-10-21T10:00:00Z", "2026-10-21T10:30:00Z")
                .ical("uid-pm")
                .master()
                .titled("Weekly growth"),
        )
        .await;
    }
    let mut projects: Vec<Uuid> =
        sqlx::query_scalar("SELECT project_id FROM meetings.series WHERE ical_uid = 'uid-pm'")
            .fetch_all(f.test.admin())
            .await
            .unwrap();
    projects.sort();
    let mut expected = vec![a, b];
    expected.sort();
    assert_eq!(projects, expected, "one series per project and UID");
}

/// The same project and UID twice gives one row (the writer no longer needs a savepoint, so the
/// sync's transaction goes on after the upsert).
#[tokio::test]
async fn a_series_uid_in_the_same_project_upserts_one_row_and_the_transaction_stays_usable() {
    let f = Fx::new().await;
    let a = project(&f, "alpha").await;
    f.projects.isolation(true);
    f.projects.member_of(ada(), &[a]);
    for title in ["One", "Two"] {
        f.cal(
            &Cal::new("evt-pm", "2026-10-21T10:00:00Z", "2026-10-21T10:30:00Z")
                .ical("uid-pm")
                .master()
                .titled(title),
        )
        .await;
    }
    let rows: Vec<(Option<Uuid>, String)> =
        sqlx::query_as("SELECT project_id, title FROM meetings.series WHERE ical_uid = 'uid-pm'")
            .fetch_all(f.test.admin())
            .await
            .unwrap();
    assert_eq!(rows, vec![(Some(a), "Two".to_string())]);
}

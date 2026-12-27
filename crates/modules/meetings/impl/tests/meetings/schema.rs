//! The Meetings schema, constraints and seeds on a real Postgres database.

use sqlx::Row;
use wrapt_testkit::TestDb;

const TABLES: &[&str] = &[
    "action_item",
    "action_item_followup",
    "apply_ledger",
    "calendar_event",
    "calendar_event_link",
    "capture",
    "capture_event",
    "chapter",
    "decision",
    "demo_record",
    "directory_merged_state",
    "feedback",
    "insight_run",
    "meeting",
    "meeting_company",
    "meeting_draft",
    "meeting_project",
    "meeting_topic",
    "mention",
    "merge_move",
    "note_sync",
    "participant",
    "process_run",
    "processed_event",
    "purge_fence",
    "recording",
    "recording_ingest",
    "recording_source",
    "series",
    "topic",
    "transcript",
    "transcript_segment",
    "transcript_speaker",
    "user_pref",
];

#[tokio::test]
async fn every_table_of_d2_exists() {
    let test = TestDb::new().await.unwrap();
    let found: Vec<String> = sqlx::query_scalar(
        "SELECT table_name::text FROM information_schema.tables
         WHERE table_schema = 'meetings' AND table_name NOT LIKE '\\_%' ORDER BY table_name",
    )
    .fetch_all(test.admin())
    .await
    .unwrap();
    assert_eq!(found, TABLES);
}

async fn meeting(test: &TestDb, number: i64, source_event: Option<&str>) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO meetings.meeting
         (id, number, title, source_event_id, created_from,
          created_by, updated_by, created_via, updated_via, project_id)
         VALUES (gen_random_uuid(), $1, 'Fictional sync', $2, 'granola',
          '00000000-0000-7000-8000-000000000001', '00000000-0000-7000-8000-000000000001', '{}', '{}', '01930000-0000-7000-8000-00000000de01')",
    )
    .bind(number)
    .bind(source_event)
    .execute(test.admin())
    .await
    .map(|_| ())
}

#[tokio::test]
async fn live_meetings_have_unique_source_events_but_merged_ones_free_them() {
    let test = TestDb::new().await.unwrap();
    meeting(&test, 1, Some("evt-1")).await.unwrap();
    let err = meeting(&test, 2, Some("evt-1")).await.unwrap_err();
    assert_eq!(
        err.as_database_error().unwrap().code().as_deref(),
        Some("23505")
    );
    // Ad-hoc meetings have no event id and never collide.
    meeting(&test, 3, None).await.unwrap();
    meeting(&test, 4, None).await.unwrap();
    // A merged meeting releases its event id.
    sqlx::query(
        "UPDATE meetings.meeting SET merged_into = (SELECT id FROM meetings.meeting WHERE number = 3)
         WHERE number = 1",
    )
    .execute(test.admin())
    .await
    .unwrap();
    meeting(&test, 5, Some("evt-1")).await.unwrap();
}

#[tokio::test]
async fn meeting_checks_refuse_bad_rows() {
    let test = TestDb::new().await.unwrap();
    meeting(&test, 1, None).await.unwrap();
    for (assignment, constraint) in [
        ("visibility = 'secret'", "meeting_visibility_check"),
        ("record_decision = 'maybe'", "meeting_record_decision_check"),
        ("insights_state = 'weird'", "meeting_insights_state_check"),
        ("status = 'weird'", "meeting_status_check"),
        ("platform = 'teams'", "meeting_platform_check"),
        ("created_from = 'email'", "meeting_created_from_check"),
        (
            "decision_reason = 'whim'",
            "meeting_decision_reason_v2_check",
        ),
        ("privacy = 'secret'", "meeting_privacy_check"),
    ] {
        let sql = format!("UPDATE meetings.meeting SET {assignment}");
        let error = sqlx::query(sqlx::AssertSqlSafe(sql))
            .execute(test.admin())
            .await
            .unwrap_err();
        let error = error.as_database_error().unwrap();
        assert_eq!(error.code().as_deref(), Some("23514"), "{assignment}");
        assert_eq!(error.constraint(), Some(constraint));
    }
}

#[tokio::test]
async fn a_note_belongs_to_one_capture() {
    let test = TestDb::new().await.unwrap();
    meeting(&test, 1, None).await.unwrap();
    let insert = "INSERT INTO meetings.capture (id, meeting_id, provider, provider_ref, status)
                  SELECT gen_random_uuid(), id, 'granola', $1, 'imported' FROM meetings.meeting";
    sqlx::query(insert)
        .bind("not_abc")
        .execute(test.admin())
        .await
        .unwrap();
    let err = sqlx::query(insert)
        .bind("not_abc")
        .execute(test.admin())
        .await
        .unwrap_err();
    assert_eq!(
        err.as_database_error().unwrap().code().as_deref(),
        Some("23505")
    );
}

#[tokio::test]
async fn the_acl_column_is_indexed_and_defaults_are_org() {
    let test = TestDb::new().await.unwrap();
    meeting(&test, 1, None).await.unwrap();
    let row = sqlx::query("SELECT visibility, data_class, acl_principals, insights_state, processing_generation FROM meetings.meeting")
        .fetch_one(test.admin())
        .await
        .unwrap();
    assert_eq!(row.get::<String, _>("visibility"), "org");
    assert_eq!(row.get::<Option<String>, _>("data_class"), None);
    assert!(row.get::<Vec<uuid::Uuid>, _>("acl_principals").is_empty());
    assert_eq!(row.get::<String, _>("insights_state"), "none");
    assert_eq!(row.get::<i64, _>("processing_generation"), 0);
    let gin: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_indexes WHERE schemaname = 'meetings'
         AND tablename = 'meeting' AND indexdef LIKE '%gin%acl_principals%'",
    )
    .fetch_one(test.admin())
    .await
    .unwrap();
    assert_eq!(gin, 1);
}

#[tokio::test]
async fn the_generic_themes_are_seeded() {
    let test = TestDb::new().await.unwrap();
    let themes: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM meetings.topic WHERE kind = 'theme' ORDER BY position",
    )
    .fetch_all(test.admin())
    .await
    .unwrap();
    assert_eq!(themes.len(), 25);
    for expected in [
        "Pricing",
        "Onboarding",
        "Security & compliance",
        "Hiring",
        "Roadmap",
        "Pilot",
        "Analytics",
    ] {
        assert!(themes.iter().any(|t| t == expected), "{expected}");
    }
    let free: i64 = sqlx::query_scalar("SELECT count(*) FROM meetings.topic WHERE kind <> 'theme'")
        .fetch_one(test.admin())
        .await
        .unwrap();
    assert_eq!(free, 0);
}

#[tokio::test]
async fn note_sync_and_dedupe_keys() {
    let test = TestDb::new().await.unwrap();
    sqlx::query("INSERT INTO meetings.note_sync (note_id, seen_version) VALUES ('not_a', 2)")
        .execute(test.admin())
        .await
        .unwrap();
    let imported: Option<i64> = sqlx::query_scalar(
        "SELECT imported_version FROM meetings.note_sync WHERE note_id = 'not_a'",
    )
    .fetch_one(test.admin())
    .await
    .unwrap();
    assert_eq!(imported, None);
    sqlx::query(
        "INSERT INTO meetings.processed_event (consumer, event_id) VALUES ('c', gen_random_uuid())",
    )
    .execute(test.admin())
    .await
    .unwrap();
}

#[tokio::test]
async fn privacy_defaults_to_standard_and_not_manual() {
    let test = TestDb::new().await.unwrap();
    meeting(&test, 1, None).await.unwrap();
    let row = sqlx::query("SELECT privacy, privacy_manual FROM meetings.meeting")
        .fetch_one(test.admin())
        .await
        .unwrap();
    assert_eq!(row.get::<String, _>("privacy"), "standard");
    assert!(!row.get::<bool, _>("privacy_manual"));
}

#[tokio::test]
async fn series_and_item_checks_refuse_bad_rows_and_the_new_reasons_are_accepted() {
    let test = TestDb::new().await.unwrap();
    meeting(&test, 1, None).await.unwrap();
    for reason in ["keyword_rule", "series_rule"] {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE meetings.meeting SET record_decision = 'skip', decision_reason = '{reason}'"
        )))
        .execute(test.admin())
        .await
        .unwrap();
    }
    sqlx::query("INSERT INTO meetings.series (id, ical_uid, project_id) VALUES (gen_random_uuid(), 'uid-s', '01930000-0000-7000-8000-00000000de01')")
        .execute(test.admin())
        .await
        .unwrap();
    let row: (String, bool, bool, i64) = sqlx::query_as(
        "SELECT import_mode, one_on_one_standard, auto_create_tasks, version FROM meetings.series",
    )
    .fetch_one(test.admin())
    .await
    .unwrap();
    assert_eq!(row, ("default".into(), false, false, 1));
    sqlx::query(
        "INSERT INTO meetings.action_item (id, meeting_id, text) \
         SELECT gen_random_uuid(), id, 'Do it' FROM meetings.meeting",
    )
    .execute(test.admin())
    .await
    .unwrap();
    for (sql, constraint) in [
        (
            "UPDATE meetings.series SET import_mode = 'weird'",
            "series_import_mode_check",
        ),
        (
            "UPDATE meetings.action_item SET task_status = 'weird'",
            "action_item_task_status_check",
        ),
    ] {
        let error = sqlx::query(sql).execute(test.admin()).await.unwrap_err();
        let error = error.as_database_error().unwrap();
        assert_eq!(error.constraint(), Some(constraint), "{sql}");
    }
    let bad = sqlx::query(
        "INSERT INTO meetings.action_item_followup \
           (meeting_id, previous_action_item_id, status, prompt_version) \
         SELECT meeting_id, id, 'weird', 'x' FROM meetings.action_item",
    )
    .execute(test.admin())
    .await
    .unwrap_err();
    assert_eq!(
        bad.as_database_error().unwrap().code().as_deref(),
        Some("23514")
    );
}

/// PF-28: the hot-row table keeps free page space and vacuums early (reloptions migration).
#[tokio::test]
async fn meeting_sets_hot_row_reloptions() {
    let test = TestDb::new().await.unwrap();
    let options: Vec<String> = sqlx::query_scalar(
        "SELECT unnest(reloptions) FROM pg_class WHERE oid = 'meetings.meeting'::regclass ORDER BY 1",
    )
    .fetch_all(test.admin())
    .await
    .unwrap();
    assert!(
        options.iter().any(|o| o.starts_with("fillfactor=")),
        "{options:?}"
    );
    assert!(
        options
            .iter()
            .any(|o| o.starts_with("autovacuum_vacuum_scale_factor=")),
        "{options:?}"
    );
}

/// Retention plan D7: the autovacuum and fillfactor profile of every approved `meetings` table, and the
/// storage options of the TOAST table where the plan names them.
#[tokio::test]
async fn meetings_tables_carry_their_autovacuum_profile() {
    let test = wrapt_testkit::TestDb::new().await.unwrap();
    let cases: [(&str, &[&str], &[&str]); 6] = [
        (
            "meetings.capture",
            &["autovacuum_vacuum_scale_factor=0.02", "fillfactor=80"],
            &[],
        ),
        (
            "meetings.note_sync",
            &["autovacuum_vacuum_scale_factor=0.02", "fillfactor=80"],
            &[],
        ),
        (
            "meetings.recording",
            &[
                "autovacuum_analyze_scale_factor=0.05",
                "autovacuum_vacuum_scale_factor=0.05",
            ],
            &[],
        ),
        (
            "meetings.recording_ingest",
            &[
                "autovacuum_analyze_scale_factor=0.05",
                "autovacuum_vacuum_scale_factor=0.05",
            ],
            &[],
        ),
        (
            "meetings.calendar_event",
            &[
                "autovacuum_analyze_scale_factor=0.05",
                "autovacuum_vacuum_scale_factor=0.05",
            ],
            &[],
        ),
        (
            "meetings.processed_event",
            &[
                "autovacuum_analyze_scale_factor=0.1",
                "autovacuum_vacuum_insert_scale_factor=0.05",
                "autovacuum_vacuum_scale_factor=0.02",
            ],
            &[],
        ),
    ];
    for (table, expected, toast) in cases {
        let mut options: Vec<String> =
            sqlx::query_scalar("SELECT unnest(reloptions) FROM pg_class WHERE oid = $1::regclass")
                .bind(table)
                .fetch_all(test.admin())
                .await
                .unwrap();
        options.sort();
        let mut expected: Vec<&str> = expected.to_vec();
        expected.sort_unstable();
        assert_eq!(options, expected, "{table}");
        let mut toast_options: Vec<String> = sqlx::query_scalar(
            "SELECT unnest(t.reloptions) FROM pg_class c JOIN pg_class t ON t.oid = c.reltoastrelid \
             WHERE c.oid = $1::regclass",
        )
        .bind(table)
        .fetch_all(test.admin())
        .await
        .unwrap();
        toast_options.sort();
        assert_eq!(toast_options, toast, "{table} toast");
    }
}

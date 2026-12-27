//! The Tasks schema, constraints and migration seeds on a real Postgres database.

use rstest::rstest;
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::fields::FieldDef;
use wrapt_testkit::TestDb;

async fn insert(test: &TestDb, number: i64, rank: &str) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO tasks.task
         (id, number, type_key, title, status, rank, origin_channel,
          created_by, updated_by, created_via, updated_via, platform_project_id)
         VALUES ($1, $2, 'dev', 'Fictional task', 'todo', $3, 'api',
          '00000000-0000-7000-8000-000000000001',
          '00000000-0000-7000-8000-000000000001', '{}', '{}',
          '01930000-0000-7000-8000-00000000de01')",
    )
    .bind(id)
    .bind(number)
    .bind(rank)
    .execute(test.admin())
    .await
    .unwrap();
    id
}

#[tokio::test]
async fn task_numeric_columns_use_bigint() {
    let test = TestDb::new().await.unwrap();
    let columns: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT table_name, column_name, data_type FROM information_schema.columns
         WHERE table_schema = 'tasks' AND
           (column_name = 'position' OR
            (table_name = 'task' AND column_name IN ('description_rev', 'priority')) OR
            (table_name = 'description_history' AND column_name = 'rev'))
         ORDER BY table_name, column_name",
    )
    .fetch_all(test.admin())
    .await
    .unwrap();
    assert_eq!(
        columns,
        [
            ("custom_field_def", "position"),
            ("description_history", "rev"),
            ("task", "description_rev"),
            ("task", "priority"),
            ("task_type", "position"),
            ("type_field", "position"),
        ]
        .map(|(table, column)| (table.to_owned(), column.to_owned(), "bigint".to_owned()))
    );
}

#[rstest]
#[case::status("status = 'unknown'", "task_status_check")]
#[case::priority_low("priority = -1", "task_priority_check")]
#[case::priority_high("priority = 5", "task_priority_check")]
#[case::canceled_without_reason("status = 'canceled'", "task_cancel_reason_presence_check")]
#[case::reason_without_canceled("cancel_reason = 'obsolete'", "task_cancel_reason_presence_check")]
#[case::unknown_reason(
    "status = 'canceled', cancel_reason = 'unknown'",
    "task_cancel_reason_check"
)]
#[case::done_without_completed("status = 'done'", "task_completed_at_check")]
#[case::empty_title("title = ''", "task_title_check")]
#[case::long_title("title = repeat('🦀', 256)", "task_title_check")]
#[case::description_bytes("description_md = repeat('🦀', 25601)", "task_description_md_check")]
#[case::custom_bytes(
    "custom = jsonb_build_object('text', repeat('x', 16384))",
    "task_custom_check"
)]
#[case::excerpt("source_excerpt = repeat('🦀', 501)", "task_source_excerpt_check")]
#[case::origin("origin_channel = 'unknown'", "task_origin_channel_check")]
#[case::visibility("visibility = 'private'", "task_visibility_check")]
#[tokio::test]
async fn task_checks_refuse_bad_rows(#[case] assignment: &str, #[case] constraint: &str) {
    let test = TestDb::new().await.unwrap();
    let id = insert(&test, 1, "a0").await;
    // Only fixed test cases supply SQL; entity values remain bound.
    let sql = format!("UPDATE tasks.task SET {assignment} WHERE id = $1");
    let error = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(id)
        .execute(test.admin())
        .await
        .unwrap_err();
    let error = error.as_database_error().unwrap();
    assert_eq!(error.code().as_deref(), Some("23514"));
    assert_eq!(error.constraint(), Some(constraint));
}

#[tokio::test]
async fn live_ranks_are_unique_within_status_and_reusable_in_archive_or_trash() {
    let test = TestDb::new().await.unwrap();
    let first = insert(&test, 1, "a0").await;
    let second = insert(&test, 2, "a1").await;
    let error = sqlx::query("UPDATE tasks.task SET rank = 'a0' WHERE id = $1")
        .bind(second)
        .execute(test.admin())
        .await
        .unwrap_err();
    assert_eq!(
        error.as_database_error().unwrap().code().as_deref(),
        Some("23505")
    );
    sqlx::query("UPDATE tasks.task SET archived_at = now() WHERE id = $1")
        .bind(second)
        .execute(test.admin())
        .await
        .unwrap();
    sqlx::query("UPDATE tasks.task SET rank = 'a0' WHERE id = $1")
        .bind(second)
        .execute(test.admin())
        .await
        .unwrap();
    sqlx::query("UPDATE tasks.task SET deleted_at = now() WHERE id = $1")
        .bind(first)
        .execute(test.admin())
        .await
        .unwrap();
    insert(&test, 3, "a0").await;
    sqlx::query("UPDATE tasks.task SET status = 'backlog' WHERE number = 3")
        .execute(test.admin())
        .await
        .unwrap();
    insert(&test, 4, "a0").await;
}

#[tokio::test]
async fn the_six_types_have_the_prd_templates() {
    let test = TestDb::new().await.unwrap();
    let rows = sqlx::query("SELECT key, label, template_md FROM tasks.task_type ORDER BY position")
        .fetch_all(test.admin())
        .await
        .unwrap();
    let expected = [
        (
            "dev",
            "Development",
            vec!["Problem", "Proposal", "Acceptance criteria"],
        ),
        (
            "ab",
            "A/B test",
            vec![
                "Hypothesis",
                "Evidence",
                "Metric and guardrails",
                "Variants",
                "Risks",
            ],
        ),
        ("sales", "Sales", vec!["Context", "Ask", "Next step"]),
        (
            "mkt",
            "Marketing",
            vec!["Goal", "Audience", "Channels", "Measurement"],
        ),
        (
            "infra",
            "Infrastructure",
            vec!["Change", "Risk", "Rollback", "Verification"],
        ),
        ("harness", "Harness", vec!["Problem", "Proposal"]),
    ];
    assert_eq!(rows.len(), expected.len());
    for (row, (key, label, headings)) in rows.iter().zip(expected) {
        assert_eq!(row.get::<String, _>("key"), key);
        assert_eq!(row.get::<String, _>("label"), label);
        let template: String = row.get("template_md");
        assert_eq!(
            template
                .lines()
                .filter_map(|s| s.strip_prefix("## "))
                .collect::<Vec<_>>(),
            headings
        );
    }
}

#[tokio::test]
async fn seeded_fields_parse_and_type_mappings_resolve() {
    let test = TestDb::new().await.unwrap();
    let rows = sqlx::query("SELECT key, label, type, options, required FROM tasks.custom_field_def WHERE entity_type = 'task'")
        .fetch_all(test.admin()).await.unwrap();
    assert_eq!(rows.len(), 16);
    for row in rows {
        let key: String = row.get("key");
        let def = FieldDef::parse(
            &key,
            &row.get::<String, _>("label"),
            &row.get::<String, _>("type"),
            row.get("options"),
            row.get("required"),
        )
        .unwrap();
        match key.as_str() {
            "repos" => assert!(def.options.allow_other),
            "surface" => {
                assert!(!def.options.allow_other);
                assert_eq!(def.options.choices, ["web", "app", "email", "api", "other"]);
            }
            "expected_effect" => {
                assert!(!def.options.integer);
                assert_eq!(def.options.min.unwrap().as_i64(), Some(-100));
                assert_eq!(def.options.max.unwrap().as_i64(), Some(1000));
            }
            "hypothesis" => assert_eq!(def.options.max_len, Some(2000)),
            "guardrails" => assert_eq!(def.options.max_lines, Some(2)),
            _ => {}
        }
    }
    let mappings: Vec<(String, String)> = sqlx::query_as(
        "SELECT tf.type_key, tf.field_key FROM tasks.type_field tf
         JOIN tasks.task_type tt ON tt.key = tf.type_key
         JOIN tasks.custom_field_def f ON f.entity_type = 'task' AND f.key = tf.field_key
         ORDER BY tf.type_key, tf.position",
    )
    .fetch_all(test.admin())
    .await
    .unwrap();
    assert_eq!(
        mappings,
        [
            ("ab", "hypothesis"),
            ("ab", "primary_metric"),
            ("ab", "guardrails"),
            ("ab", "surface"),
            ("ab", "audience"),
            ("ab", "expected_effect"),
            ("dev", "kind"),
            ("dev", "repos"),
            ("dev", "component"),
            ("mkt", "channels"),
            ("mkt", "campaign"),
            ("mkt", "launch_date"),
            ("mkt", "target_metric"),
            ("sales", "company"),
            ("sales", "contact"),
            ("sales", "next_action_kind"),
        ]
        .map(|(t, f)| (t.to_owned(), f.to_owned()))
    );
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM tasks.type_field")
        .fetch_one(test.admin())
        .await
        .unwrap();
    assert_eq!(count, 16);
}

#[rstest]
#[case::kind("kind = 'unknown'", "relation_kind_check")]
#[case::self_relation("to_id = from_id", "relation_check")]
#[tokio::test]
async fn relation_checks_refuse_bad_rows(#[case] assignment: &str, #[case] constraint: &str) {
    let test = TestDb::new().await.unwrap();
    let from = insert(&test, 1, "a0").await;
    let to = insert(&test, 2, "a1").await;
    sqlx::query("INSERT INTO tasks.relation (id, kind, from_id, to_id, created_by) VALUES ($1, 'blocks', $2, $3, '00000000-0000-7000-8000-000000000001')")
        .bind(Uuid::now_v7()).bind(from).bind(to).execute(test.admin()).await.unwrap();
    let error = sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE tasks.relation SET {assignment} WHERE from_id = $1"
    )))
    .bind(from)
    .execute(test.admin())
    .await
    .unwrap_err();
    assert_eq!(
        error.as_database_error().unwrap().constraint(),
        Some(constraint)
    );
}

#[tokio::test]
async fn task_dependants_have_no_implicit_delete_action_and_rank_uses_c_collation() {
    let test = TestDb::new().await.unwrap();
    let actions: Vec<String> = sqlx::query_scalar(
        "SELECT c.confdeltype::text FROM pg_constraint c
         JOIN pg_class r ON r.oid = c.conrelid JOIN pg_namespace n ON n.oid = r.relnamespace
         WHERE n.nspname = 'tasks' AND c.contype = 'f' AND c.confrelid = 'tasks.task'::regclass",
    )
    .fetch_all(test.admin())
    .await
    .unwrap();
    assert_eq!(actions.len(), 8);
    assert!(actions.iter().all(|a| a == "a"));
    let collation: String = sqlx::query_scalar("SELECT c.collname FROM pg_attribute a JOIN pg_collation c ON c.oid = a.attcollation WHERE a.attrelid = 'tasks.task'::regclass AND a.attname = 'rank'")
        .fetch_one(test.admin()).await.unwrap();
    assert_eq!(collation, "C");
}

async fn link(
    test: &TestDb,
    task: Uuid,
    kind: &str,
    number: Option<i32>,
    branch: Option<&str>,
    tombstone: Option<(bool, Option<&str>)>,
) -> Result<(), sqlx::Error> {
    let (removed, reason) = tombstone.unwrap_or((false, None));
    sqlx::query(
        "INSERT INTO tasks.code_link
         (id, task_id, repo_id, repo_full_name, kind, number, branch, url, state, closing,
          source, created_at, updated_at, removed_at, removed_reason)
         VALUES ($1, $2, 1001, 'acme-example/app', $3, $4, $5,
          'https://github.com/acme-example/app', 'open', true, 'title', now(), now(),
          CASE WHEN $6 THEN now() END, $7)",
    )
    .bind(Uuid::now_v7())
    .bind(task)
    .bind(kind)
    .bind(number)
    .bind(branch)
    .bind(removed)
    .bind(reason)
    .execute(test.admin())
    .await
    .map(|_| ())
}

fn constraint(error: &sqlx::Error) -> String {
    error
        .as_database_error()
        .and_then(|e| e.constraint())
        .unwrap_or_default()
        .to_owned()
}

#[tokio::test]
async fn code_link_pr_identity_is_per_task_repo_and_number() {
    let test = TestDb::new().await.unwrap();
    let a = insert(&test, 1, "a").await;
    let b = insert(&test, 2, "b").await;
    link(&test, a, "pr", Some(418), Some("t-1/x"), None)
        .await
        .unwrap();
    let dup = link(&test, a, "pr", Some(418), Some("other"), None)
        .await
        .unwrap_err();
    assert_eq!(constraint(&dup), "code_link_pr_key");
    // The same number on another task, and another number on the same task, are allowed.
    link(&test, b, "pr", Some(418), Some("t-1/x"), None)
        .await
        .unwrap();
    link(&test, a, "pr", Some(419), Some("t-1/x"), None)
        .await
        .unwrap();
}

#[tokio::test]
async fn code_link_branch_identity_and_checks() {
    let test = TestDb::new().await.unwrap();
    let a = insert(&test, 1, "a").await;
    let b = insert(&test, 2, "b").await;
    link(&test, a, "branch", None, Some("t-1/x"), None)
        .await
        .unwrap();
    let dup = link(&test, a, "branch", None, Some("t-1/x"), None)
        .await
        .unwrap_err();
    assert_eq!(constraint(&dup), "code_link_branch_key");
    link(&test, b, "branch", None, Some("t-1/x"), None)
        .await
        .unwrap();
    // A branch row needs its branch, a pull request needs its number, a branch has none.
    let no_branch = link(&test, a, "branch", None, None, None)
        .await
        .unwrap_err();
    assert_eq!(constraint(&no_branch), "code_link_branch_check");
    let no_number = link(&test, a, "pr", None, Some("x"), None)
        .await
        .unwrap_err();
    assert_eq!(constraint(&no_number), "code_link_pr_number_check");
    let numbered = link(&test, a, "branch", Some(3), Some("y"), None)
        .await
        .unwrap_err();
    assert_eq!(constraint(&numbered), "code_link_pr_number_check");
}

#[tokio::test]
async fn code_link_tombstones_carry_both_or_neither_of_time_and_reason() {
    let test = TestDb::new().await.unwrap();
    let a = insert(&test, 1, "a").await;
    link(
        &test,
        a,
        "pr",
        Some(1),
        Some("x"),
        Some((true, Some("unlinked"))),
    )
    .await
    .unwrap();
    let only_time = link(&test, a, "pr", Some(2), Some("x"), Some((true, None)))
        .await
        .unwrap_err();
    assert_eq!(constraint(&only_time), "code_link_tombstone_check");
    let only_reason = link(
        &test,
        a,
        "pr",
        Some(3),
        Some("x"),
        Some((false, Some("key_removed"))),
    )
    .await
    .unwrap_err();
    assert_eq!(constraint(&only_reason), "code_link_tombstone_check");
    let bad_reason = link(
        &test,
        a,
        "pr",
        Some(4),
        Some("x"),
        Some((true, Some("gone"))),
    )
    .await
    .unwrap_err();
    assert_eq!(constraint(&bad_reason), "code_link_removed_reason_check");
    let state = sqlx::query("UPDATE tasks.code_link SET state = 'unknown'")
        .execute(test.admin())
        .await
        .unwrap_err();
    assert_eq!(constraint(&state), "code_link_state_check");
}

/// PF-28: the hot-row table keeps free page space and vacuums early (reloptions migration).
#[tokio::test]
async fn task_sets_hot_row_reloptions() {
    let test = TestDb::new().await.unwrap();
    let options: Vec<String> = sqlx::query_scalar(
        "SELECT unnest(reloptions) FROM pg_class WHERE oid = 'tasks.task'::regclass ORDER BY 1",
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

/// Retention plan D7: the autovacuum and fillfactor profile of every approved `tasks` table, and the
/// storage options of the TOAST table where the plan names them.
#[tokio::test]
async fn tasks_tables_carry_their_autovacuum_profile() {
    let test = wrapt_testkit::TestDb::new().await.unwrap();
    let cases: [(&str, &[&str], &[&str]); 3] = [
        (
            "tasks.tool_request",
            &[
                "autovacuum_vacuum_scale_factor=0.01",
                "autovacuum_vacuum_threshold=100",
                "fillfactor=70",
            ],
            &[],
        ),
        (
            "tasks.code_link",
            &[
                "autovacuum_analyze_scale_factor=0.05",
                "autovacuum_vacuum_scale_factor=0.05",
            ],
            &[],
        ),
        (
            "tasks.processed_event",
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

//! The shell schema as migrated: every table and index exists, and every CHECK refuses what it
//! guards (ADR-0090, plan SV8a D2). Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use sqlx::{AssertSqlSafe, PgPool};
use wrapt_testkit::TestDb;

/// The system user (`identity."user"`, seeded by the identity migration).
const USER: &str = "00000000-0000-7000-8000-000000000001";
const ITEM: &str = "01a16ac7-0000-7000-8000-000000000001";
const ENTITY: &str = "01a16ac7-0000-7000-8000-0000000000e1";

const TABLES: [&str; 8] = [
    "inbox_item",
    "inbox_occurrence",
    "comment",
    "saved_view",
    "user_pref",
    "notification_pref",
    "processed_event",
    "tool_request",
];

/// The notification email table of SV8c (its checks are tested at the end of this file).
const DELIVERY_TABLES: [&str; 1] = ["delivery"];

/// The first-run checklist table of OB1 (ADR-0109).
const ONBOARDING_TABLES: [&str; 4] = [
    "onboarding_tick",
    "onboarding_step_policy",
    "onboarding_policy_init",
    "instance_step",
];

/// The Web Push tables of OS3f (ADR-0116).
const PUSH_TABLES: [&str; 2] = ["push_vapid_key", "push_subscription"];

/// The visits table of home-launchpad HL1 (its behaviour is tested in `visits.rs`).
const VISIT_TABLES: [&str; 1] = ["visit"];

/// The proposal tables of SV8b (their own checks are in `review/schema.rs`).
const REVIEW_TABLES: [&str; 3] = ["proposal", "proposal_transition", "run_counter"];

/// The Ask tables of HL2 (ADR-0129).
const ASK_TABLES: [&str; 2] = ["ask", "ask_turn"];

const INDEXES: [&str; 16] = [
    "inbox_item_recipient_idx",
    "inbox_item_dedupe_idx",
    "inbox_item_snoozed_until_idx",
    "inbox_item_subject_idx",
    "inbox_item_rate_idx",
    "inbox_occurrence_folded_item_idx",
    "comment_subject_idx",
    "comment_parent_idx",
    "saved_view_owner_idx",
    "saved_view_shared_idx",
    "tool_request_created_at",
    "ask_one_running_idx",
    "ask_user_created_idx",
    "ask_created_idx",
    "ask_turn_started_idx",
    "visit_user_project_visited_idx",
];

async fn db() -> TestDb {
    let test = TestDb::new().await.unwrap();
    sqlx::query(
        "INSERT INTO graph.entity (id, external_key, module, entity_type, title, visibility) \
         VALUES ($1::uuid, 'gx:shell-schema', 'tasks', 'thing', 'Row', 'org')",
    )
    .bind(ENTITY)
    .execute(test.admin())
    .await
    .unwrap();
    test
}

/// The inbox item columns with `column = value` overridden.
fn item_sql(id: &str, overrides: &[(&str, &str)]) -> String {
    let mut cols = vec![
        ("id", format!("'{id}'")),
        ("recipient_id", format!("'{USER}'")),
        ("type_id", "'comments.mention'".to_owned()),
        ("class", "'mention'".to_owned()),
        ("severity", "'info'".to_owned()),
        ("actor", "'{}'".to_owned()),
        ("title", "'Maya mentioned you'".to_owned()),
        ("primary_action", "'open'".to_owned()),
        ("lifecycle", "'event'".to_owned()),
    ];
    for (name, value) in overrides {
        if let Some(c) = cols.iter_mut().find(|(n, _)| n == name) {
            c.1 = (*value).to_owned();
        } else {
            cols.push((name, (*value).to_owned()));
        }
    }
    let names: Vec<&str> = cols.iter().map(|(n, _)| *n).collect();
    let values: Vec<&str> = cols.iter().map(|(_, v)| v.as_str()).collect();
    format!(
        "INSERT INTO shell.inbox_item ({}) VALUES ({})",
        names.join(", "),
        values.join(", ")
    )
}

fn comment_sql(overrides: &[(&str, &str)]) -> String {
    let mut cols = vec![
        ("id", "'01a16ac7-0000-7000-8000-0000000000c1'".to_owned()),
        ("subject_id", format!("'{ENTITY}'")),
        ("subject_ref", "'gx:shell-schema'".to_owned()),
        ("body_md", "'hello'".to_owned()),
        ("author_user_id", format!("'{USER}'")),
    ];
    for (name, value) in overrides {
        if let Some(c) = cols.iter_mut().find(|(n, _)| n == name) {
            c.1 = (*value).to_owned();
        } else {
            cols.push((name, (*value).to_owned()));
        }
    }
    let names: Vec<&str> = cols.iter().map(|(n, _)| *n).collect();
    let values: Vec<&str> = cols.iter().map(|(_, v)| v.as_str()).collect();
    format!(
        "INSERT INTO shell.comment ({}) VALUES ({})",
        names.join(", "),
        values.join(", ")
    )
}

fn view_sql(overrides: &[(&str, &str)]) -> String {
    let mut cols = vec![
        ("id", "'01a16ac7-0000-7000-8000-0000000000a1'".to_owned()),
        ("collection", "'tasks'".to_owned()),
        ("owner_id", format!("'{USER}'")),
        ("name", "'Mine'".to_owned()),
        ("query", "'{}'".to_owned()),
    ];
    for (name, value) in overrides {
        if let Some(c) = cols.iter_mut().find(|(n, _)| n == name) {
            c.1 = (*value).to_owned();
        } else {
            cols.push((name, (*value).to_owned()));
        }
    }
    let names: Vec<&str> = cols.iter().map(|(n, _)| *n).collect();
    let values: Vec<&str> = cols.iter().map(|(_, v)| v.as_str()).collect();
    format!(
        "INSERT INTO shell.saved_view ({}) VALUES ({})",
        names.join(", "),
        values.join(", ")
    )
}

/// Runs `sql`; `None` when it succeeded, else the violated constraint.
async fn violated(pool: &PgPool, sql: String) -> Option<String> {
    match sqlx::query(AssertSqlSafe(sql)).execute(pool).await {
        Ok(_) => None,
        Err(sqlx::Error::Database(e)) => Some(
            e.constraint()
                .map_or_else(|| e.message().to_owned(), str::to_owned),
        ),
        Err(other) => panic!("{other}"),
    }
}

async fn refused(pool: &PgPool, sql: String, constraint: &str) {
    let got = violated(pool, sql.clone()).await;
    assert_eq!(got.as_deref(), Some(constraint), "{sql}");
}

#[tokio::test]
async fn every_table_and_index_exists() {
    let test = db().await;
    for t in TABLES.iter().chain(&VISIT_TABLES).chain(ASK_TABLES.iter()) {
        let n: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM information_schema.tables \
             WHERE table_schema = 'shell' AND table_name = $1",
        )
        .bind(t)
        .fetch_one(test.admin())
        .await
        .unwrap();
        assert_eq!(n, 1, "table shell.{t}");
    }
    for i in INDEXES {
        let n: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_indexes WHERE schemaname = 'shell' AND indexname = $1",
        )
        .bind(i)
        .fetch_one(test.admin())
        .await
        .unwrap();
        assert_eq!(n, 1, "index shell.{i}");
    }
}

#[tokio::test]
async fn the_shell_role_can_use_its_tables() {
    let test = db().await;
    let n: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM information_schema.role_table_grants \
         WHERE grantee = 'harness_shell' AND table_schema = 'shell' AND privilege_type = 'INSERT'",
    )
    .fetch_one(test.admin())
    .await
    .unwrap();
    assert_eq!(
        n,
        i64::try_from(
            TABLES.len()
                + REVIEW_TABLES.len()
                + DELIVERY_TABLES.len()
                + ONBOARDING_TABLES.len()
                + PUSH_TABLES.len()
                + ASK_TABLES.len()
                + VISIT_TABLES.len()
        )
        .unwrap()
    );
}

#[tokio::test]
async fn a_valid_row_of_every_table_is_accepted() {
    let test = db().await;
    let p = test.admin();
    assert_eq!(violated(p, item_sql(ITEM, &[])).await, None);
    assert_eq!(violated(p, comment_sql(&[])).await, None);
    assert_eq!(violated(p, view_sql(&[])).await, None);
    assert_eq!(
        violated(
            p,
            format!("INSERT INTO shell.user_pref (user_id) VALUES ('{USER}')")
        )
        .await,
        None
    );
    assert_eq!(
        violated(
            p,
            format!(
                "INSERT INTO shell.notification_pref VALUES ('{USER}', 'mention', 'email_digest', false)"
            )
        )
        .await,
        None
    );
    assert_eq!(
        violated(
            p,
            format!(
                "INSERT INTO shell.inbox_occurrence (event_id, recipient_id, type_id, subject_id) \
                 VALUES ('{ITEM}', '{USER}', 'comments.mention', '{ENTITY}')"
            )
        )
        .await,
        None
    );
    assert_eq!(
        violated(
            p,
            format!(
                "INSERT INTO shell.processed_event (consumer, event_id) VALUES ('c', '{ITEM}')"
            )
        )
        .await,
        None
    );
}

#[tokio::test]
async fn inbox_item_checks_refuse_bad_values() {
    let test = db().await;
    let p = test.admin();
    let cases: [(&str, &str, &str); 12] = [
        ("type_id", "'Comments.mention'", "inbox_item_type_id_check"),
        ("type_id", "'mention'", "inbox_item_type_id_check"),
        ("class", "'notice'", "inbox_item_class_check"),
        ("severity", "'high'", "inbox_item_severity_check"),
        (
            "primary_action",
            "'delete'",
            "inbox_item_primary_action_check",
        ),
        ("lifecycle", "'timer'", "inbox_item_lifecycle_check"),
        ("state", "'archived'", "inbox_item_state_check"),
        ("state", "'snoozed'", "inbox_item_snoozed_until_check"),
        ("title", "''", "inbox_item_title_check"),
        ("title", "repeat('x', 301)", "inbox_item_title_check"),
        ("body_md", "repeat('x', 2049)", "inbox_item_body_md_check"),
        (
            "recipient_id",
            "'01a16ac7-0000-7000-8000-00000000dead'",
            "inbox_item_recipient_id_fkey",
        ),
    ];
    for (column, value, constraint) in cases {
        refused(p, item_sql(ITEM, &[(column, value)]), constraint).await;
    }
    refused(
        p,
        item_sql(
            ITEM,
            &[("subject_id", "'01a16ac7-0000-7000-8000-00000000dead'")],
        ),
        "inbox_item_subject_id_fkey",
    )
    .await;
    // the boundary values are accepted
    assert_eq!(
        violated(
            p,
            item_sql(
                ITEM,
                &[
                    ("title", "repeat('x', 300)"),
                    ("body_md", "repeat('x', 2048)")
                ]
            )
        )
        .await,
        None
    );
}

#[tokio::test]
async fn the_dedupe_index_allows_one_live_item_per_key_and_reuse_after_done() {
    let test = db().await;
    let p = test.admin();
    let a = "01a16ac7-0000-7000-8000-0000000000d1";
    let b = "01a16ac7-0000-7000-8000-0000000000d2";
    let c = "01a16ac7-0000-7000-8000-0000000000d3";
    assert_eq!(
        violated(p, item_sql(a, &[("dedupe_key", "'k1'")])).await,
        None
    );
    refused(
        p,
        item_sql(b, &[("dedupe_key", "'k1'")]),
        "inbox_item_dedupe_idx",
    )
    .await;
    // another key, and no key at all, are unaffected
    assert_eq!(
        violated(p, item_sql(b, &[("dedupe_key", "'k2'")])).await,
        None
    );
    assert_eq!(violated(p, item_sql(c, &[])).await, None);
    // a done item frees the key
    sqlx::query(AssertSqlSafe(format!(
        "UPDATE shell.inbox_item SET state = 'done' WHERE id = '{a}'"
    )))
    .execute(p)
    .await
    .unwrap();
    let d = "01a16ac7-0000-7000-8000-0000000000d4";
    assert_eq!(
        violated(p, item_sql(d, &[("dedupe_key", "'k1'")])).await,
        None
    );
}

#[tokio::test]
async fn comment_checks_refuse_bad_values() {
    let test = db().await;
    let p = test.admin();
    refused(
        p,
        comment_sql(&[("body_md", "repeat('x', 65537)")]),
        "comment_body_md_check",
    )
    .await;
    refused(
        p,
        comment_sql(&[("parent_id", "'01a16ac7-0000-7000-8000-0000000000c1'")]),
        "comment_parent_check",
    )
    .await;
    refused(
        p,
        comment_sql(&[("deleted_at", "now()")]),
        "comment_deleted_body_check",
    )
    .await;
    refused(p, comment_sql(&[("version", "0")]), "comment_version_check").await;
    // resolved state: both columns or neither, and only on a root
    refused(
        p,
        comment_sql(&[("resolved_at", "now()")]),
        "comment_resolved_root_check",
    )
    .await;
    refused(
        p,
        comment_sql(&[
            ("resolved_at", "now()"),
            ("resolved_by", &format!("'{USER}'")),
            ("parent_id", "'01a16ac7-0000-7000-8000-0000000000c2'"),
        ]),
        "comment_resolved_root_check",
    )
    .await;
    refused(
        p,
        comment_sql(&[("subject_id", "'01a16ac7-0000-7000-8000-00000000dead'")]),
        "comment_subject_id_fkey",
    )
    .await;
    refused(
        p,
        comment_sql(&[("author_user_id", "'01a16ac7-0000-7000-8000-00000000dead'")]),
        "comment_author_user_id_fkey",
    )
    .await;
    // a tombstone has an empty body
    assert_eq!(
        violated(
            p,
            comment_sql(&[("deleted_at", "now()"), ("body_md", "''")])
        )
        .await,
        None
    );
}

#[tokio::test]
async fn saved_view_checks_refuse_bad_values() {
    let test = db().await;
    let p = test.admin();
    refused(
        p,
        view_sql(&[("collection", "'Tasks'")]),
        "saved_view_collection_check",
    )
    .await;
    refused(
        p,
        view_sql(&[("collection", "'1tasks'")]),
        "saved_view_collection_check",
    )
    .await;
    refused(
        p,
        view_sql(&[("collection", "repeat('a', 65)")]),
        "saved_view_collection_check",
    )
    .await;
    refused(p, view_sql(&[("name", "''")]), "saved_view_name_check").await;
    refused(
        p,
        view_sql(&[("name", "repeat('x', 121)")]),
        "saved_view_name_check",
    )
    .await;
    refused(
        p,
        view_sql(&[("layout", "to_jsonb(repeat('x', 16384))")]),
        "saved_view_layout_check",
    )
    .await;
    refused(p, view_sql(&[("version", "0")]), "saved_view_version_check").await;
    refused(
        p,
        view_sql(&[("owner_id", "'01a16ac7-0000-7000-8000-00000000dead'")]),
        "saved_view_owner_id_fkey",
    )
    .await;
}

#[tokio::test]
async fn user_pref_checks_refuse_bad_values() {
    let test = db().await;
    let p = test.admin();
    let pref = |set: &str, value: &str| {
        format!("INSERT INTO shell.user_pref (user_id, {set}) VALUES ('{USER}', {value})")
    };
    refused(p, pref("theme", "'sepia'"), "user_pref_theme_check").await;
    refused(
        p,
        pref("working_days", "'{0,1}'"),
        "user_pref_working_days_check",
    )
    .await;
    refused(
        p,
        pref("working_days", "'{1,8}'"),
        "user_pref_working_days_check",
    )
    .await;
    refused(
        p,
        pref("recent_refs", "array_fill('T-1'::text, ARRAY[51])"),
        "user_pref_recent_refs_check",
    )
    .await;
    refused(p, pref("version", "0"), "user_pref_version_check").await;
    assert_eq!(
        violated(p, pref("recent_refs", "array_fill('T-1'::text, ARRAY[50])")).await,
        None
    );
}

#[tokio::test]
async fn notification_pref_checks_refuse_bad_values() {
    let test = db().await;
    let p = test.admin();
    let pref = |channel: &str, enabled: &str| {
        format!(
            "INSERT INTO shell.notification_pref VALUES ('{USER}', 'mention', '{channel}', {enabled})"
        )
    };
    refused(p, pref("sms", "true"), "notification_pref_channel_check").await;
    // in_app is always on
    refused(p, pref("in_app", "false"), "notification_pref_in_app_check").await;
    assert_eq!(violated(p, pref("in_app", "true")).await, None);
    assert_eq!(violated(p, pref("email_immediate", "false")).await, None);
    // one row per (user, type or class, channel)
    refused(p, pref("email_immediate", "true"), "notification_pref_pkey").await;
}

/// Squawk's `prefer-bigint-over-smallint` and `prefer-bigint-over-int`: no column of the shell
/// schema is a (small)int or an array of them.
#[tokio::test]
async fn no_column_is_a_smallint_or_an_int() {
    let test = db().await;
    let narrow: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT table_name::text, column_name::text, udt_name::text \
         FROM information_schema.columns \
         WHERE table_schema = 'shell' AND udt_name IN ('int2', 'int4', '_int2', '_int4') \
         ORDER BY 1, 2",
    )
    .fetch_all(test.admin())
    .await
    .unwrap();
    assert!(narrow.is_empty(), "{narrow:?}");
    let days: String = sqlx::query_scalar(
        "SELECT udt_name::text FROM information_schema.columns \
         WHERE table_schema = 'shell' AND table_name = 'user_pref' AND column_name = 'working_days'",
    )
    .fetch_one(test.admin())
    .await
    .unwrap();
    assert_eq!(days, "_int8");
}

// shell.delivery (plan SV8c D6)

const DELIVERY: &str = "01a16ac7-0000-7000-8000-0000000000d1";

/// A `delivery` insert with `column = value` overridden. The default is a valid `pending` row;
/// values are SQL literals.
fn delivery_sql(overrides: &[(&str, &str)]) -> String {
    let mut cols: Vec<(&str, String)> = vec![
        ("id", format!("'{DELIVERY}'")),
        ("user_id", format!("'{USER}'")),
        ("channel", "'email_immediate'".into()),
        ("key", "'shell.immediate:1'".into()),
        ("status", "'pending'".into()),
        ("created_at", "'2026-10-24T10:00:00Z'".into()),
        ("updated_at", "'2026-10-24T10:00:00Z'".into()),
    ];
    for (name, value) in overrides {
        match cols.iter_mut().find(|(n, _)| n == name) {
            Some(slot) => slot.1 = (*value).to_owned(),
            None => cols.push((name, (*value).to_owned())),
        }
    }
    let names: Vec<&str> = cols.iter().map(|(n, _)| *n).collect();
    let values: Vec<&str> = cols.iter().map(|(_, v)| v.as_str()).collect();
    format!(
        "INSERT INTO shell.delivery (\"{}\") VALUES ({})",
        names.join("\", \""),
        values.join(", ")
    )
}

const FINAL: [(&str, &str); 2] = [
    ("updated_at", "'2026-10-24T10:16:00Z'"),
    ("finished_at", "'2026-10-24T10:16:00Z'"),
];

fn with<'a>(base: &[(&'a str, &'a str)], extra: &[(&'a str, &'a str)]) -> Vec<(&'a str, &'a str)> {
    let mut v = base.to_vec();
    v.extend_from_slice(extra);
    v
}

#[tokio::test]
async fn delivery_columns_have_the_planned_types() {
    let test = db().await;
    let cols: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT column_name::text, udt_name::text, is_nullable::text \
         FROM information_schema.columns WHERE table_schema = 'shell' AND table_name = 'delivery' \
         ORDER BY ordinal_position",
    )
    .fetch_all(test.admin())
    .await
    .unwrap();
    let got: Vec<(&str, &str, &str)> = cols
        .iter()
        .map(|(a, b, c)| (a.as_str(), b.as_str(), c.as_str()))
        .collect();
    let want = [
        ("id", "uuid", "NO"),
        ("user_id", "uuid", "NO"),
        ("channel", "text", "NO"),
        ("key", "text", "NO"),
        ("item_ids", "_uuid", "NO"),
        ("status", "text", "NO"),
        ("reason", "text", "YES"),
        ("content", "jsonb", "YES"),
        ("mail_generation", "int8", "NO"),
        ("email_id", "uuid", "YES"),
        ("provider_id", "text", "YES"),
        ("created_at", "timestamptz", "NO"),
        ("updated_at", "timestamptz", "NO"),
        ("sent_at", "timestamptz", "YES"),
        ("finished_at", "timestamptz", "YES"),
    ];
    assert_eq!(got, want);
    // Every time comes from the injected clock: no column defaults to now().
    let defaults: Vec<String> = sqlx::query_scalar(
        "SELECT column_name::text FROM information_schema.columns \
         WHERE table_schema = 'shell' AND table_name = 'delivery' AND column_default LIKE '%now()%'",
    )
    .fetch_all(test.admin())
    .await
    .unwrap();
    assert!(defaults.is_empty(), "{defaults:?}");
}

#[tokio::test]
async fn delivery_accepts_good_rows_and_keeps_the_key_unique() {
    let test = db().await;
    let p = test.admin();
    assert_eq!(violated(p, delivery_sql(&[])).await, None);
    let other = "'01a16ac7-0000-7000-8000-0000000000d2'";
    refused(p, delivery_sql(&[("id", other)]), "delivery_key_unique").await;
    let sent = with(
        &FINAL,
        &[
            ("id", other),
            ("key", "'shell.digest:2026-10-24'"),
            ("channel", "'email_digest'"),
            ("status", "'sent'"),
            ("sent_at", "'2026-10-24T10:16:00Z'"),
        ],
    );
    assert_eq!(violated(p, delivery_sql(&sent)).await, None);
}

#[tokio::test]
async fn delivery_checks_refuse_bad_values() {
    let test = db().await;
    let p = test.admin();
    let sent = with(
        &FINAL,
        &[("status", "'sent'"), ("sent_at", "'2026-10-24T10:16:00Z'")],
    );
    let skipped = with(&FINAL, &[("status", "'skipped'"), ("reason", "'seen'")]);
    let cases: Vec<(Vec<(&str, &str)>, &str)> = vec![
        (vec![("channel", "'sms'")], "delivery_channel_check"),
        (
            with(&skipped, &[("status", "'done'")]),
            "delivery_status_check",
        ),
        (
            with(&skipped, &[("reason", "'because'")]),
            "delivery_reason_check",
        ),
        (vec![("key", "'has space'")], "delivery_key_check"),
        (vec![("key", "''")], "delivery_key_check"),
        (vec![("key", "repeat('k', 201)")], "delivery_key_check"),
        (
            vec![("finished_at", "'2026-10-24T10:16:00Z'")],
            "delivery_finished_check",
        ),
        (
            with(&skipped, &[("finished_at", "NULL")]),
            "delivery_finished_check",
        ),
        (
            with(&skipped, &[("content", "'{}'")]),
            "delivery_content_final_check",
        ),
        (
            with(&sent, &[("content", "'{}'")]),
            "delivery_content_final_check",
        ),
        (
            with(&sent, &[("sent_at", "NULL")]),
            "delivery_sent_at_check",
        ),
        (
            vec![("sent_at", "'2026-10-24T10:16:00Z'")],
            "delivery_sent_at_check",
        ),
        (
            with(&skipped, &[("reason", "NULL")]),
            "delivery_reason_status_check",
        ),
        (vec![("reason", "'seen'")], "delivery_reason_status_check"),
        (
            with(&sent, &[("reason", "'seen'")]),
            "delivery_reason_status_check",
        ),
        (
            vec![("mail_generation", "4")],
            "delivery_mail_generation_check",
        ),
        (
            vec![("mail_generation", "-1")],
            "delivery_mail_generation_check",
        ),
        (
            vec![("content", "jsonb_build_object('t', repeat('x', 262144))")],
            "delivery_content_size_check",
        ),
    ];
    for (overrides, constraint) in cases {
        refused(p, delivery_sql(&overrides), constraint).await;
    }
    // Accepted: the largest allowed content, a generation of 3, and every reason on a failed row.
    let big = "jsonb_build_object('t', repeat('x', 262100))";
    assert_eq!(
        violated(
            p,
            delivery_sql(&[("content", big), ("mail_generation", "3")])
        )
        .await,
        None
    );
    for (n, reason) in [
        "gone",
        "not_open",
        "seen",
        "recipient_inactive",
        "not_readable",
        "channel_off",
        "address_changed",
        "redaction_changed",
        "empty",
        "mail_disabled",
        "rejected",
        "invalid",
        "content_changed",
        "gave_up",
        "abandoned",
    ]
    .iter()
    .enumerate()
    {
        let id = format!("'01a16ac7-0000-7000-8000-00000000f{n:03}'");
        let key = format!("'k{n}'");
        let reason = format!("'{reason}'");
        let row = with(
            &FINAL,
            &[
                ("id", &id),
                ("key", &key),
                ("status", "'failed'"),
                ("reason", &reason),
            ],
        );
        assert_eq!(violated(p, delivery_sql(&row)).await, None, "{reason}");
    }
}

#[tokio::test]
async fn delivery_indexes_exist() {
    let test = db().await;
    let defs: Vec<(String, String)> = sqlx::query_as(
        "SELECT indexname::text, indexdef::text FROM pg_indexes \
         WHERE schemaname = 'shell' AND tablename = 'delivery' ORDER BY 1",
    )
    .fetch_all(test.admin())
    .await
    .unwrap();
    let names: Vec<&str> = defs.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(
        names,
        [
            "delivery_finished_idx",
            "delivery_key_unique",
            "delivery_pending_idx",
            "delivery_pkey",
            "delivery_user_idx"
        ]
    );
    let def = |n: &str| defs.iter().find(|(x, _)| x == n).unwrap().1.clone();
    assert!(def("delivery_finished_idx").contains("WHERE (finished_at IS NOT NULL)"));
    assert!(def("delivery_pending_idx").contains("WHERE (status = 'pending'::text)"));
    assert!(def("delivery_user_idx").contains("(user_id, channel, created_at DESC)"));
}

#[tokio::test]
async fn the_application_role_can_insert_update_and_delete_deliveries() {
    let test = db().await;
    // The pool of `TestDb::db` logs in as `harness_app`, which has no table privileges of its
    // own; inside a transaction it works as the shell's role, as the module's handlers do.
    let mut tx = test.db().pool().begin().await.unwrap();
    sqlx::query("SET LOCAL ROLE harness_shell")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query(AssertSqlSafe(delivery_sql(&[])))
        .execute(&mut *tx)
        .await
        .unwrap();
    let updated = sqlx::query(
        "UPDATE shell.delivery SET status = 'skipped', reason = 'seen', \
         finished_at = '2026-10-24T10:16:00Z' WHERE key = 'shell.immediate:1'",
    )
    .execute(&mut *tx)
    .await
    .unwrap();
    assert_eq!(updated.rows_affected(), 1);
    let deleted = sqlx::query("DELETE FROM shell.delivery WHERE key = 'shell.immediate:1'")
        .execute(&mut *tx)
        .await
        .unwrap();
    assert_eq!(deleted.rows_affected(), 1);
    tx.rollback().await.unwrap();
}

/// PF-28: the hot-row table keeps free page space and vacuums early (reloptions migration).
#[tokio::test]
async fn inbox_item_sets_hot_row_reloptions() {
    let test = TestDb::new().await.unwrap();
    let options: Vec<String> = sqlx::query_scalar(
        "SELECT unnest(reloptions) FROM pg_class WHERE oid = 'shell.inbox_item'::regclass ORDER BY 1",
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

#[tokio::test]
async fn onboarding_tick_accepts_the_optional_step_once_per_person() {
    let test = db().await;
    let p = test.admin();
    let insert = |step: &str, user: &str| {
        format!(
            "INSERT INTO shell.onboarding_tick (user_id, step_id, ticked_at) VALUES ('{user}', '{step}', now())"
        )
    };
    assert_eq!(violated(p, insert("granola", USER)).await, None);
    refused(p, insert("granola", USER), "onboarding_tick_pkey").await;
    // PL6-1 widened the check to plugin step ids (`<plugin>.<step>`); a bare id other than
    // `granola` is still refused, by the new constraint.
    refused(
        p,
        insert("google", USER),
        "onboarding_tick_step_format_check",
    )
    .await;
    refused(
        p,
        insert("granola", "01a16ac7-0000-7000-8000-00000000dead"),
        "onboarding_tick_user_id_fkey",
    )
    .await;
}

#[tokio::test]
async fn push_tables_hold_one_active_key_and_valid_subscriptions() {
    let test = db().await;
    let p = test.admin();
    let key = |id: &str, retired: &str, public: usize| {
        format!(
            "INSERT INTO shell.push_vapid_key (id, public_key, private_key, created_at, retired_at) \
             VALUES ('{id}', decode(repeat('04', {public}), 'hex'), decode(repeat('09', 32), 'hex'), now(), {retired})"
        )
    };
    let (a, b, c) = (
        "01a16ac7-0000-7000-8000-0000000000a1",
        "01a16ac7-0000-7000-8000-0000000000a2",
        "01a16ac7-0000-7000-8000-0000000000a3",
    );
    refused(p, key(a, "NULL", 64), "push_vapid_key_public_check").await;
    assert_eq!(violated(p, key(a, "NULL", 65)).await, None);
    refused(p, key(b, "NULL", 65), "push_vapid_key_active_idx").await;
    assert_eq!(
        violated(p, key(c, "now()", 65)).await,
        None,
        "retired keys are unlimited"
    );
    let sub = |endpoint: &str, auth: usize, user: &str| {
        format!(
            "INSERT INTO shell.push_subscription (id, user_id, endpoint, p256dh, auth, vapid_key_id, created_at) \
             VALUES ('{}', '{user}', '{endpoint}', decode(repeat('04', 65), 'hex'), \
                     decode(repeat('07', {auth}), 'hex'), '{a}', now())",
            uuid::Uuid::now_v7()
        )
    };
    assert_eq!(
        violated(p, sub("https://push.example/1", 16, USER)).await,
        None
    );
    refused(
        p,
        sub("https://push.example/1", 16, USER),
        "push_subscription_endpoint_unique",
    )
    .await;
    refused(
        p,
        sub("http://push.example/2", 16, USER),
        "push_subscription_endpoint_check",
    )
    .await;
    refused(
        p,
        sub("https://push.example/3", 15, USER),
        "push_subscription_auth_check",
    )
    .await;
    refused(
        p,
        sub(
            "https://push.example/4",
            16,
            "01a16ac7-0000-7000-8000-00000000dead",
        ),
        "push_subscription_user_id_fkey",
    )
    .await;
    refused(
        p,
        format!("INSERT INTO shell.user_pref (user_id, push_title) VALUES ('{USER}', 'full')"),
        "user_pref_push_title_check",
    )
    .await;
}

/// Retention plan D7: the autovacuum and fillfactor profile of every approved `shell` table, and the
/// storage options of the TOAST table where the plan names them.
#[tokio::test]
async fn shell_tables_carry_their_autovacuum_profile() {
    let test = wrapt_testkit::TestDb::new().await.unwrap();
    let cases: [(&str, &[&str], &[&str]); 8] = [
        (
            "shell.tool_request",
            &[
                "autovacuum_vacuum_scale_factor=0.01",
                "autovacuum_vacuum_threshold=100",
                "fillfactor=70",
            ],
            &[],
        ),
        (
            "shell.push_subscription",
            &["autovacuum_vacuum_scale_factor=0.02", "fillfactor=80"],
            &[],
        ),
        (
            "shell.run_counter",
            &["autovacuum_vacuum_scale_factor=0.02", "fillfactor=80"],
            &[],
        ),
        (
            "shell.user_pref",
            &["autovacuum_vacuum_scale_factor=0.02", "fillfactor=80"],
            &[],
        ),
        (
            "shell.inbox_occurrence",
            &[
                "autovacuum_analyze_scale_factor=0.05",
                "autovacuum_vacuum_scale_factor=0.05",
            ],
            &[],
        ),
        (
            "shell.delivery",
            &[
                "autovacuum_analyze_scale_factor=0.05",
                "autovacuum_vacuum_scale_factor=0.05",
            ],
            &[],
        ),
        (
            "shell.proposal",
            &[
                "autovacuum_analyze_scale_factor=0.05",
                "autovacuum_vacuum_scale_factor=0.05",
            ],
            &[],
        ),
        (
            "shell.processed_event",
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

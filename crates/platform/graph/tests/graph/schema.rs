//! The graph schema (ADR-0008, plan D2): tables, shapes, uniqueness and CHECK constraints, and the
//! derived grants of a module role. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use sqlx::{AssertSqlSafe, PgPool, query_scalar};
use wrapt_testkit::TestDb;

const E1: &str = "00000000-0000-7000-8000-000000000001";
const E2: &str = "00000000-0000-7000-8000-000000000002";
const E3: &str = "00000000-0000-7000-8000-000000000003";
const E4: &str = "00000000-0000-7000-8000-000000000004";
const USER: &str = "00000000-0000-7000-8000-0000000000aa";

/// Runs a statement as the superuser; `Err` carries the SQLSTATE and the constraint (if any).
async fn run(pool: &PgPool, sql: &str) -> Result<(), (String, Option<String>)> {
    sqlx::raw_sql(AssertSqlSafe(sql.to_owned()))
        .execute(pool)
        .await
        .map(|_| ())
        .map_err(|e| {
            let db = e.as_database_error().expect("a database error");
            (
                db.code().expect("a sqlstate").to_string(),
                db.constraint().map(str::to_owned),
            )
        })
}

async fn ok(pool: &PgPool, sql: &str) {
    if let Err(e) = run(pool, sql).await {
        panic!("expected success, got {e:?}: {sql}");
    }
}

async fn code(pool: &PgPool, sql: &str) -> String {
    match run(pool, sql).await {
        Ok(()) => panic!("expected a failure: {sql}"),
        Err((code, _)) => code,
    }
}

async fn fresh() -> TestDb {
    let test = TestDb::new().await.unwrap();
    // `created_by` and mentioned users reference `identity."user"` (ADR-0009 D14)
    ok(
        test.admin(),
        &format!(
            "INSERT INTO identity.\"user\" (id, email, handle, display_name, role, status, created_at, updated_at) \
             VALUES ('{USER}', 'schema@wrapt.example', '@schema', 'Schema Test', 'member', 'active', now(), now())"
        ),
    )
    .await;
    ok(
        test.admin(),
        "INSERT INTO graph.prefix VALUES ('WG', 'widgets', 'widget', true, '{part}'), \
         ('GD', 'gadgets', 'gadget', false, '{}')",
    )
    .await;
    test
}

fn entity(id: &str, prefix: &str, number: i64) -> String {
    format!(
        "INSERT INTO graph.entity (id, prefix, number, module, entity_type, title, visibility) \
         VALUES ('{id}', '{prefix}', {number}, 'widgets', 'widget', 'A widget', 'org')"
    )
}

#[tokio::test]
async fn the_seven_tables_exist_in_graph_and_none_in_public() {
    let test = TestDb::new().await.unwrap();
    let names = [
        "prefix",
        "entity",
        "alias",
        "link_kind",
        "link",
        "user_mention",
        "child_counter",
    ];
    for name in names {
        let in_graph: i64 = query_scalar(
            "SELECT count(*) FROM pg_tables WHERE schemaname = 'graph' AND tablename = $1",
        )
        .bind(name)
        .fetch_one(test.admin())
        .await
        .unwrap();
        let in_public: i64 = query_scalar(
            "SELECT count(*) FROM pg_tables WHERE schemaname = 'public' AND tablename = $1",
        )
        .bind(name)
        .fetch_one(test.admin())
        .await
        .unwrap();
        assert_eq!((in_graph, in_public), (1, 0), "{name}");
    }
}

#[tokio::test]
async fn the_check_accepts_the_three_entity_shapes() {
    let test = fresh().await;
    let p = test.admin();
    ok(p, &entity(E1, "WG", 1)).await;
    ok(
        p,
        &format!(
            "INSERT INTO graph.entity (id, prefix, parent_id, child_kind, child_number, module, \
             entity_type, title, visibility) \
             VALUES ('{E2}', 'WG', '{E1}', 'part', 1, 'widgets', 'widget_part', 'A part', 'org')"
        ),
    )
    .await;
    ok(
        p,
        &format!(
            "INSERT INTO graph.entity (id, external_key, module, entity_type, title, visibility) \
             VALUES ('{E3}', 'gx:acct-1', 'gadgets', 'gadget_account', 'An account', 'org')"
        ),
    )
    .await;
}

#[tokio::test]
async fn the_check_rejects_mixed_shapes() {
    let test = fresh().await;
    let p = test.admin();
    ok(p, &entity(E1, "WG", 1)).await;
    let insert = |cols: &str, vals: &str| {
        format!(
            "INSERT INTO graph.entity (id, {cols}, module, entity_type, title, visibility) \
             VALUES ('{E4}', {vals}, 'widgets', 'widget', 't', 'org')"
        )
    };
    let cases = [
        // keyed with a parent
        insert(
            "prefix, number, parent_id, child_kind, child_number",
            &format!("'WG', 2, '{E1}', 'part', 1"),
        ),
        // child without a prefix
        insert(
            "parent_id, child_kind, child_number",
            &format!("'{E1}', 'part', 1"),
        ),
        // child with a number
        insert(
            "prefix, number, parent_id, child_kind, child_number",
            &format!("'WG', 9, '{E1}', 'part', 1"),
        ),
        // child missing its kind
        insert(
            "prefix, parent_id, child_number",
            &format!("'WG', '{E1}', 1"),
        ),
        // external with a prefix
        insert("prefix, external_key", "'WG', 'gx:acct-2'"),
        // external with a number
        insert("external_key, number", "'gx:acct-2', 5"),
        // keyed without a number
        insert("prefix", "'WG'"),
        // nothing at all
        format!(
            "INSERT INTO graph.entity (id, module, entity_type, title, visibility) \
             VALUES ('{E4}', 'widgets', 'widget', 't', 'org')"
        ),
    ];
    for sql in cases {
        assert_eq!(code(p, &sql).await, "23514", "{sql}");
    }
}

#[tokio::test]
async fn keys_and_child_numbers_are_unique() {
    let test = fresh().await;
    let p = test.admin();
    ok(p, &entity(E1, "WG", 1)).await;
    assert_eq!(code(p, &entity(E2, "WG", 1)).await, "23505");
    let child = |id: &str, n: i64| {
        format!(
            "INSERT INTO graph.entity (id, prefix, parent_id, child_kind, child_number, module, \
             entity_type, title, visibility) \
             VALUES ('{id}', 'WG', '{E1}', 'part', {n}, 'widgets', 'widget_part', 'p', 'org')"
        )
    };
    ok(p, &child(E2, 1)).await;
    assert_eq!(code(p, &child(E3, 1)).await, "23505");
    ok(p, &child(E3, 2)).await;
}

#[tokio::test]
async fn state_and_visibility_reject_unknown_values() {
    let test = fresh().await;
    let p = test.admin();
    let with = |col: &str, val: &str| {
        format!(
            "INSERT INTO graph.entity (id, prefix, number, module, entity_type, title, visibility, \
             {col}) VALUES ('{E1}', 'WG', 1, 'widgets', 'widget', 't', 'org', {val})"
        )
    };
    assert_eq!(code(p, &with("state", "'gone'")).await, "23514");
    let bad_vis = "INSERT INTO graph.entity (id, prefix, number, module, entity_type, title, \
                   visibility) VALUES ('00000000-0000-7000-8000-000000000001', 'WG', 1, 'widgets', \
                   'widget', 't', 'public')";
    assert_eq!(code(p, bad_vis).await, "23514");
    for state in ["active", "archived", "deleted", "erased", "purged"] {
        ok(p, &with("state", &format!("'{state}'"))).await;
        ok(p, "DELETE FROM graph.entity").await;
    }
}

#[tokio::test]
async fn merged_requires_merged_into_and_the_reverse() {
    let test = fresh().await;
    let p = test.admin();
    ok(p, &entity(E1, "WG", 1)).await;
    let ent = |id: &str, n: i64, state: &str, into: &str| {
        format!(
            "INSERT INTO graph.entity (id, prefix, number, module, entity_type, title, \
             visibility, state, merged_into) \
             VALUES ('{id}', 'WG', {n}, 'widgets', 'widget', 't', 'org', '{state}', {into})"
        )
    };
    assert_eq!(code(p, &ent(E2, 2, "merged", "null")).await, "23514");
    assert_eq!(
        code(p, &ent(E2, 2, "active", &format!("'{E1}'"))).await,
        "23514"
    );
    ok(p, &ent(E2, 2, "merged", &format!("'{E1}'"))).await;
    // merged into itself
    assert_eq!(
        code(
            p,
            &format!(
                "UPDATE graph.entity SET merged_into = id, state = 'merged' WHERE id = '{E1}'"
            )
        )
        .await,
        "23514"
    );
}

async fn link_setup(p: &PgPool) {
    ok(p, &entity(E1, "WG", 1)).await;
    ok(p, &entity(E2, "WG", 2)).await;
    ok(
        p,
        "INSERT INTO graph.link_kind (kind, label, inverse_label, \"symmetric\", owner_module) \
         VALUES ('mentions', 'mentions', 'mentioned in', false, 'graph')",
    )
    .await;
}

fn link(id: &str, from: &str, to: &str, source: &str, anchor_key: &str) -> String {
    format!(
        "INSERT INTO graph.link (id, from_id, to_id, kind, source, anchor_key, created_by, created_via) \
         VALUES ('{id}', '{from}', '{to}', 'mentions', '{source}', '{anchor_key}', '{USER}', '{{}}')"
    )
}

#[tokio::test]
async fn links_reject_self_links_and_distinguish_anchors() {
    let test = fresh().await;
    let p = test.admin();
    link_setup(p).await;
    assert_eq!(
        code(
            p,
            &link("00000000-0000-7000-8000-0000000000f1", E1, E1, "user", "")
        )
        .await,
        "23514"
    );
    let l = |n: u8, key: &str| {
        link(
            &format!("00000000-0000-7000-8000-0000000000f{n}"),
            E1,
            E2,
            "mention:body",
            key,
        )
    };
    ok(p, &l(1, "t:100")).await;
    ok(p, &l(2, "t:300")).await;
    assert_eq!(code(p, &l(3, "t:100")).await, "23505");
    // the same pair from another field is another link
    ok(
        p,
        &link(
            "00000000-0000-7000-8000-0000000000f4",
            E1,
            E2,
            "mention:notes",
            "t:100",
        ),
    )
    .await;
}

#[tokio::test]
async fn alias_reason_is_checked() {
    let test = fresh().await;
    let p = test.admin();
    ok(p, &entity(E1, "WG", 1)).await;
    let alias = |a: &str, r: &str| {
        format!("INSERT INTO graph.alias (alias, entity_id, reason) VALUES ('{a}', '{E1}', '{r}')")
    };
    ok(p, &alias("ENG-1", "imported")).await;
    ok(p, &alias("ENG-2", "merged")).await;
    ok(p, &alias("C-kestrel", "slug")).await;
    assert_eq!(code(p, &alias("ENG-3", "typo")).await, "23514");
    assert_eq!(code(p, &alias("ENG-1", "imported")).await, "23505");
}

#[tokio::test]
async fn user_mentions_are_unique_and_need_an_entity() {
    let test = fresh().await;
    let p = test.admin();
    ok(p, &entity(E1, "WG", 1)).await;
    let m = |entity: &str, field: &str| {
        format!(
            "INSERT INTO graph.user_mention (entity_id, user_id, field) VALUES ('{entity}', '{USER}', '{field}')"
        )
    };
    ok(p, &m(E1, "body")).await;
    ok(p, &m(E1, "comment:x")).await;
    assert_eq!(code(p, &m(E1, "body")).await, "23505");
    assert_eq!(code(p, &m(E2, "body")).await, "23503");
}

#[tokio::test]
async fn prefixes_are_one_to_four_capitals() {
    let test = TestDb::new().await.unwrap();
    for bad in ["wg", "ABCDE", "A1", ""] {
        let sql = format!("INSERT INTO graph.prefix VALUES ('{bad}', 'm', 't', false)");
        assert_eq!(code(test.admin(), &sql).await, "23514", "{bad}");
    }
}

/// Retention plan D7: the autovacuum and fillfactor profile of every approved `graph` table.
#[tokio::test]
async fn graph_tables_carry_their_autovacuum_profile() {
    let test = wrapt_testkit::TestDb::new().await.unwrap();
    let cases: [(&str, &[&str]); 2] = [
        (
            "graph.child_counter",
            &["autovacuum_vacuum_scale_factor=0.02", "fillfactor=80"],
        ),
        ("graph.entity", &[]),
    ];
    for (table, expected) in cases {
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
    }
}

//! The web schema as migrated: the CHECKs, unique keys and the property-scoped foreign key
//! refuse what they guard (plan DT5 D2, D3, D4, D7). Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use sqlx::PgPool;
use wrapt_testkit::TestDb;

/// The system user (`identity."user"`, seeded by the identity migration).
const USER: &str = "00000000-0000-7000-8000-000000000001";

fn id(n: u32) -> String {
    format!("01a16ac7-0000-7000-8000-{n:012}")
}

async fn exec(pool: &PgPool, sql: String) -> Result<(), sqlx::Error> {
    sqlx::query(sqlx::AssertSqlSafe(sql)).execute(pool).await?;
    Ok(())
}

async fn virtual_event(
    pool: &PgPool,
    n: u32,
    property: i16,
    slug: &str,
) -> Result<(), sqlx::Error> {
    exec(
        pool,
        format!(
            "INSERT INTO web.virtual_event (id, property_id, slug, name, event, rules, created_at, \
             updated_at, created_by, created_via, updated_by, updated_via) VALUES ('{}', {property}, \
             '{slug}', 'Name', '$click', '[]', now(), now(), '{USER}', '{{}}', '{USER}', '{{}}')",
            id(n)
        ),
    )
    .await
}

async fn goal(
    pool: &PgPool,
    n: u32,
    property: i16,
    slug: &str,
    kind: &str,
    virtual_event: Option<u32>,
) -> Result<(), sqlx::Error> {
    let definition = if kind == "virtual_event" {
        "NULL".to_owned()
    } else {
        "'{\"event\":\"signup\"}'".to_owned()
    };
    let ve = virtual_event.map_or("NULL".to_owned(), |v| format!("'{}'", id(v)));
    exec(
        pool,
        format!(
            "INSERT INTO web.goal (id, property_id, slug, name, kind, definition, virtual_event_id, \
             created_at, updated_at, created_by, created_via, updated_by, updated_via) VALUES \
             ('{}', {property}, '{slug}', 'Goal', '{kind}', {definition}, {ve}, now(), now(), \
             '{USER}', '{{}}', '{USER}', '{{}}')",
            id(n)
        ),
    )
    .await
}

async fn rebuild(pool: &PgPool, n: u32, property: i16, status: &str) -> Result<(), sqlx::Error> {
    exec(
        pool,
        format!(
            "INSERT INTO web.session_rebuild (id, property_id, from_day, to_day, status, days_total, \
             created_at, created_by, created_via) VALUES ('{}', {property}, '2026-10-01', \
             '2026-10-02', '{status}', 2, now(), '{USER}', '{{}}')",
            id(n)
        ),
    )
    .await
}

#[tokio::test]
async fn goal_checks_and_keys() {
    let test = TestDb::new().await.unwrap();
    let pool = test.admin();

    goal(pool, 1, 1, "signup", "event", None).await.unwrap();
    goal(pool, 2, 1, "pricing", "path", None).await.unwrap();
    assert!(
        goal(pool, 3, 1, "bad", "bogus", None).await.is_err(),
        "bad kind"
    );
    assert!(
        goal(pool, 4, 1, "Bad-Slug", "event", None).await.is_err(),
        "bad slug"
    );
    assert!(
        goal(pool, 5, 1, "signup", "event", None).await.is_err(),
        "duplicate slug in one property"
    );
    goal(pool, 6, 2, "signup", "event", None)
        .await
        .expect("the same slug in another property is allowed");
    assert!(
        goal(pool, 7, 1, "vegoal", "virtual_event", None)
            .await
            .is_err(),
        "a virtual-event goal needs virtual_event_id"
    );
    assert!(
        goal(pool, 8, 1, "evgoal", "event", Some(99)).await.is_err(),
        "an event goal must not carry virtual_event_id"
    );
}

#[tokio::test]
async fn virtual_event_goal_foreign_key_is_property_scoped() {
    let test = TestDb::new().await.unwrap();
    let pool = test.admin();

    virtual_event(pool, 10, 1, "toggle").await.unwrap();
    assert!(
        virtual_event(pool, 11, 1, "toggle").await.is_err(),
        "duplicate virtual event slug in one property"
    );
    virtual_event(pool, 12, 2, "toggle").await.unwrap();
    goal(pool, 20, 1, "toggled", "virtual_event", Some(10))
        .await
        .expect("a goal may point at a virtual event of its own property");
    assert!(
        goal(pool, 21, 2, "toggled", "virtual_event", Some(10))
            .await
            .is_err(),
        "a goal must not point at another property's virtual event"
    );
}

#[tokio::test]
async fn rebuild_status_check_and_single_active() {
    let test = TestDb::new().await.unwrap();
    let pool = test.admin();

    assert!(rebuild(pool, 30, 1, "bogus").await.is_err(), "bad status");
    rebuild(pool, 31, 1, "queued").await.unwrap();
    assert!(
        rebuild(pool, 32, 1, "running").await.is_err(),
        "one queued or running rebuild per property"
    );
    rebuild(pool, 33, 2, "running").await.unwrap();
    rebuild(pool, 34, 1, "done").await.unwrap();
}

#[tokio::test]
async fn the_purge_delete_order_names_every_data_table_of_the_schema() {
    let test = TestDb::new().await.unwrap();
    let mut tables: Vec<String> = sqlx::query_scalar(
        "SELECT table_name::text FROM information_schema.tables \
         WHERE table_schema = 'web' AND table_type = 'BASE TABLE' \
           AND table_name NOT IN ('purge_fence', '_sqlx_migrations')",
    )
    .fetch_all(test.admin())
    .await
    .unwrap();
    let mut ordered: Vec<String> = wrapt_web::DELETE_ORDER
        .iter()
        .map(|t| (*t).to_owned())
        .collect();
    tables.sort();
    ordered.sort();
    assert_eq!(ordered, tables);
}

/// Retention plan D7: the autovacuum and fillfactor profile of every approved `web` table.
#[tokio::test]
async fn web_tables_carry_their_autovacuum_profile() {
    let test = wrapt_testkit::TestDb::new().await.unwrap();
    let cases: &[(&str, &[&str])] = &[
        (
            "web.handoff_cursor",
            &[
                "autovacuum_analyze_scale_factor=0.5",
                "autovacuum_vacuum_scale_factor=0",
                "autovacuum_vacuum_threshold=50",
                "fillfactor=50",
            ],
        ),
        (
            "web.tool_request",
            &[
                "autovacuum_vacuum_scale_factor=0.01",
                "autovacuum_vacuum_threshold=100",
                "fillfactor=70",
            ],
        ),
    ];
    for (table, expected) in cases {
        let mut options: Vec<String> =
            sqlx::query_scalar("SELECT unnest(reloptions) FROM pg_class WHERE oid = $1::regclass")
                .bind(table)
                .fetch_all(test.admin())
                .await
                .unwrap();
        options.sort();
        assert_eq!(options, *expected, "{table}");
    }
}

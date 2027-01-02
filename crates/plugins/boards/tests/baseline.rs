//! The package brings the tables of Boards in one file, and the module in the server makes them with
//! its own migrations. The two are the same.

#![cfg(feature = "bundled-plugins")]
#![allow(clippy::unwrap_used)]

use sqlx::PgPool;
use wrapt_testkit::TestDb;

const BASELINE: &str = include_str!("../package/migrations/20270102090000_baseline.sql");

/// Everything in the schema that the code of Boards or the database could tell apart. The list of
/// the migrations that ran is Wrapt's, which keeps it elsewhere for a plugin.
async fn tables(pool: &PgPool) -> Vec<String> {
    sqlx::query_scalar(
        "WITH t AS (SELECT c.oid, c.relname, c.relkind FROM pg_class c \
                    JOIN pg_namespace n ON n.oid = c.relnamespace WHERE n.nspname = 'boards' \
                      AND c.relname NOT LIKE '\\_sqlx%') \
         SELECT line FROM ( \
           SELECT format('%s %s (%s)', t.relkind, t.relname, string_agg(format('%s %s%s%s%s', \
                a.attname, format_type(a.atttypid, a.atttypmod), \
                CASE WHEN a.attnotnull THEN ' not null' END, \
                CASE WHEN a.attidentity <> '' THEN ' identity ' || a.attidentity::text END, \
                CASE WHEN a.attgenerated <> '' THEN ' generated ' || a.attgenerated::text ELSE ' default' \
                END || ' ' || pg_get_expr(d.adbin, d.adrelid)), ', ' ORDER BY a.attname)) AS line \
           FROM t JOIN pg_attribute a ON a.attrelid = t.oid AND a.attnum > 0 AND NOT a.attisdropped \
           LEFT JOIN pg_attrdef d ON d.adrelid = t.oid AND d.adnum = a.attnum \
           WHERE t.relkind <> 'i' GROUP BY t.relkind, t.relname \
           UNION ALL SELECT format('constraint %s %s: %s', t.relname, k.conname, \
                pg_get_constraintdef(k.oid)) FROM t JOIN pg_constraint k ON k.conrelid = t.oid \
           UNION ALL SELECT pg_get_indexdef(t.oid) FROM t WHERE t.relkind = 'i' \
           UNION ALL SELECT pg_get_triggerdef(g.oid) FROM t JOIN pg_trigger g ON g.tgrelid = t.oid \
                WHERE NOT g.tgisinternal \
           UNION ALL SELECT pg_get_functiondef(p.oid) FROM pg_proc p \
                JOIN pg_namespace n ON n.oid = p.pronamespace WHERE n.nspname = 'boards' \
         ) lines ORDER BY line",
    )
    .fetch_all(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn the_package_has_the_tables_of_the_module() {
    let test = TestDb::new().await.unwrap();
    let module = tables(test.admin()).await;
    assert!(
        module.iter().any(|l| l.starts_with("r board (")),
        "{module:#?}"
    );

    sqlx::raw_sql("DROP SCHEMA boards CASCADE; CREATE SCHEMA boards;")
        .execute(test.admin())
        .await
        .unwrap();
    sqlx::raw_sql(BASELINE).execute(test.admin()).await.unwrap();
    let package = tables(test.admin()).await;

    let only = |a: &[String], b: &[String]| -> Vec<String> {
        a.iter().filter(|l| !b.contains(l)).cloned().collect()
    };
    let (module, package) = (only(&module, &package), only(&package, &module));
    assert!(
        module.is_empty() && package.is_empty(),
        "only the module has {module:#?}, and only the package has {package:#?}"
    );
}

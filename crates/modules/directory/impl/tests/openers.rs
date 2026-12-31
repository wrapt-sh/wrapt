//! Who may open a contact, by what the plugins state about it (`directory_api_v1._openers`).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod support;

use support::Fx;
use uuid::Uuid;
use wrapt_directory_api::DirectoryWrites;

/// The openers of a person with these sources and class, of whom each plugin states an address in
/// the given class.
async fn openers(
    fx: &Fx,
    sources: &[&str],
    class: Option<&str>,
    stated: &[(&str, Option<&str>)],
) -> Vec<String> {
    let person = fx.person(1, "Ada Example");
    let mut tx = fx.begin().await;
    Fx::crm().upsert_person(&mut tx, &person).await.unwrap();
    tx.commit().await.unwrap();
    let mut tx = fx.test.admin().begin().await.unwrap();
    for (n, (plugin, class)) in stated.iter().enumerate() {
        let identifier = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO directory.identifier (id, project_id, kind, value_norm, entity_id, is_primary) \
             VALUES ($1, $2, 'email', $3, $4, false)",
        )
        .bind(identifier)
        .bind(fx.project)
        .bind(format!("p{n}@alpha.example"))
        .bind(person.id)
        .execute(&mut *tx)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO directory.identifier_assertion (id, identifier_id, project_id, source_plugin, method, evidence, data_class) \
             VALUES ($1, $2, $5, $3, 'manual', '{}', $4)",
        )
        .bind(Uuid::now_v7())
        .bind(identifier)
        .bind(plugin)
        .bind(class)
        .bind(fx.project)
        .execute(&mut *tx)
        .await
        .unwrap();
    }
    sqlx::query("UPDATE directory.person SET sources = $2, data_class = $3 WHERE id = $1")
        .bind(person.id)
        .bind(sources)
        .bind(class)
        .execute(&mut *tx)
        .await
        .unwrap();
    let found = sqlx::query_scalar("SELECT openers FROM directory_api_v1._openers(ARRAY[$1])")
        .bind(person.id)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    let mut tx = fx.begin().await;
    Fx::crm().purge_entity(&mut tx, person.id).await.unwrap();
    tx.commit().await.unwrap();
    found
}

/// The sources, the class of the record, what plugins stated with which class, and the openers.
type Case<'a> = (
    &'a [&'a str],
    Option<&'a str>,
    &'a [(&'a str, Option<&'a str>)],
    &'a [&'a str],
);

#[tokio::test]
async fn each_source_gives_its_modules_and_the_classes_it_stated() {
    let fx = Fx::new().await;
    let cases: [Case<'_>; 7] = [
        (&["crm"], None, &[], &["crm/crm/"]),
        (
            &["crm"],
            Some("analytics.pii"),
            &[],
            &["crm/crm/analytics.pii"],
        ),
        // A plugin that is no source any more opens nothing.
        (
            &["crm", "web-analytics"],
            None,
            &[
                ("web-analytics", Some("analytics.pii")),
                ("web-analytics", Some("crm.pii")),
                ("meetings", Some("crm.pii")),
            ],
            &[
                "crm/crm/",
                "web-analytics/web/analytics.pii",
                "web-analytics/web/crm.pii",
            ],
        ),
        // A plugin that stated nothing of its own counts as personal data.
        (
            &["analytics", "revenue"],
            None,
            &[("revenue", Some("revenue"))],
            &[
                "analytics/product/crm.pii",
                "analytics/web/crm.pii",
                "revenue/revenue/revenue",
            ],
        ),
        // So does a statement without a class.
        (
            &["meetings"],
            None,
            &[("meetings", None)],
            &["meetings/meetings/crm.pii"],
        ),
        (&[], None, &[], &["//crm.pii"]),
        (&[], Some("analytics.pii"), &[], &["//analytics.pii"]),
    ];
    for (sources, class, stated, expected) in cases {
        let found = openers(&fx, sources, class, stated).await;
        assert_eq!(found, expected, "{sources:?} {class:?} {stated:?}");
    }
}

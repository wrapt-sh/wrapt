//! Upgrading from release R1 (plan DR5b task 6): the index of an existing installation holds the
//! people and company documents of module `crm`; release R2's migration marks the two kinds for
//! the missing-kinds backfill, which re-indexes each entity with the Directory's provider (module
//! `directory`). An entity's documents are replaced in one transaction, so a person never leaves
//! the search; until the run reaches an entity its old documents keep answering. A second run has
//! nothing to do. Needs `WRAPT_TEST_DATABASE_URL`.

use serde_json::Value;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use wrapt_search::{BackfillMode, KindOutcome};

use super::search_results_equivalent::World;

const MIGRATION: &str =
    "crates/services/search/impl/migrations/20261208100400_reindex_people_and_organizations.sql";

#[tokio::test]
async fn release_r2_reindexes_the_documents_release_r1_wrote() {
    let w = World::new().await;
    let db = w.t.test.admin();
    // The Directory's copy of the CRM is complete on an installation that ran release R1.
    let p = &w.t.app.platform;
    let cx = wrapt_core::Ctx::system("search.upgrade", p.clock.clone());
    assert!(
        wrapt_app::modules::crm::directory_backfill(p)
            .run(&cx, 7, || false)
            .await
            .unwrap()
            .done
    );
    let before = w.index_rows().await;
    assert!(before.as_array().is_some_and(|a| a.len() >= 12));

    // The installation as R1 left it: the CRM's provider wrote the documents of people and
    // companies (module `crm`, hashes computed with that module), and both kinds had completed.
    sqlx::query(
        "UPDATE search.document SET module = 'crm', doc_sha256 = '\\x00'::bytea \
         WHERE ref ~ '^[PC]-'",
    )
    .execute(db)
    .await
    .unwrap();
    for kind in ["person", "company"] {
        sqlx::query(
            "INSERT INTO search.backfill (kind, completed_at, updated_at) VALUES ($1, now(), now()) \
             ON CONFLICT (kind) DO UPDATE SET completed_at = now(), run_id = NULL, \
               after_id = NULL, lease_until = NULL",
        )
        .bind(kind)
        .execute(db)
        .await
        .unwrap();
    }
    // R2's migration runs on deploy.
    sqlx::raw_sql(sqlx::AssertSqlSafe(super::flip::migration(MIGRATION)))
        .execute(db)
        .await
        .unwrap();

    // Before the backfill reaches them the old documents still answer: nobody vanishes.
    let found = w.found_by_shapes("zephyr").await;
    assert!(
        found["admin_session"].contains(&"P-1".to_owned()),
        "{found:?}"
    );
    assert!(
        found["admin_session"].contains(&"C-1".to_owned()),
        "{found:?}"
    );

    // The missing-kinds backfill takes the two kinds again and the Directory's provider replaces
    // the documents.
    let indexer = p.search_providers.indexer(&p.db);
    for (kind, prefix) in [("person", "P"), ("company", "C")] {
        let provider = p.search_providers.by_kind(kind).unwrap();
        let outcome = wrapt_search::run_kind(
            &indexer,
            &cx,
            provider.as_ref(),
            kind,
            BackfillMode::Missing,
            Uuid::now_v7(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        assert!(
            matches!(outcome, KindOutcome::Completed { indexed, removed: 0, skipped: 0 } if indexed > 0),
            "{kind}: {outcome:?}"
        );
        let modules: Vec<String> =
            sqlx::query_scalar("SELECT DISTINCT module FROM search.document WHERE ref LIKE $1")
                .bind(format!("{prefix}-%"))
                .fetch_all(db)
                .await
                .unwrap();
        assert_eq!(modules, ["directory"], "{kind}");
        // A second run has nothing to do.
        let again = wrapt_search::run_kind(
            &indexer,
            &cx,
            provider.as_ref(),
            kind,
            BackfillMode::Missing,
            Uuid::now_v7(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(again, KindOutcome::AlreadyComplete);
    }
    // The documents say what they said, and everyone still finds what they found.
    let after: Value = w.index_rows().await;
    assert_eq!(after, before);
    assert_eq!(w.found_by_shapes("zephyr").await, found);
}

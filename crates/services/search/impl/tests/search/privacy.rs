//! The search service on the C15 trait (ADR-0019, SV7 G3): matching documents are re-indexed
//! from their (already redacted) sources or deleted when the source is gone.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::collections::BTreeSet;
use std::sync::Arc;

use support::{Env, Fixture, FixtureProvider, env};
use uuid::Uuid;
use wrapt_core::time::SystemClock;
use wrapt_privacy_api::{
    Cutoffs, EraseAction, EraseMode, LegalHolds, PrivacyCtx, PrivacyError, PrivacyHandler,
    SubjectIdentifiers, SubjectKind,
};
use wrapt_search::{Providers, SearchPrivacy, privacy_entry};
use wrapt_search_api::{DocAcl, SearchDoc};

fn pcx(holds: LegalHolds) -> PrivacyCtx {
    PrivacyCtx::system("search", Arc::new(SystemClock), holds, None)
}

fn subject() -> SubjectIdentifiers {
    let mut s = SubjectIdentifiers::new(SubjectKind::ExternalPerson);
    s.emails = vec!["maya.vale@wrapt.example".to_owned()];
    s.names = vec!["Maya Vale".to_owned()];
    s
}

fn handler(e: &Env, provider: &Arc<FixtureProvider>) -> SearchPrivacy {
    SearchPrivacy::new(
        e.indexer.clone(),
        Providers::new(vec![provider.clone()]).unwrap(),
    )
}

fn changed(report: &wrapt_privacy_api::EraseReport, action: &EraseAction) -> u64 {
    report
        .entries
        .iter()
        .filter(|x| &x.action == action)
        .map(|x| x.count)
        .sum()
}

async fn index(e: &Env, p: &Arc<FixtureProvider>, n: u64, title: &str, body: &str) -> Uuid {
    let id = Uuid::now_v7();
    p.put(
        id,
        Fixture::widget(n, title).docs(vec![SearchDoc::main(title, DocAcl::org()).with_body(body)]),
    );
    e.indexer.index_entity(&e.cx, p.as_ref(), id).await.unwrap();
    id
}

#[tokio::test]
async fn find_counts_documents_by_text_and_export_is_empty() {
    let e = env().await;
    let p = FixtureProvider::widgets();
    index(&e, &p, 1, "Call with Maya Vale", "notes").await;
    index(&e, &p, 2, "Roadmap", "ask maya.vale@wrapt.example").await;
    index(&e, &p, 3, "Unrelated", "nothing").await;
    let h = handler(&e, &p);
    let found = h.find(&pcx(LegalHolds::empty()), &subject()).await.unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(
        (
            found[0].store.as_str(),
            found[0].relation.as_str(),
            found[0].count
        ),
        ("search.document", "text", 2)
    );
    let bundle = h
        .export(&pcx(LegalHolds::empty()), &subject())
        .await
        .unwrap();
    assert_eq!((bundle.module.as_str(), bundle.row_count()), ("search", 0));
}

#[tokio::test]
async fn erase_reindexes_redacted_sources_and_deletes_documents_of_gone_entities() {
    let e = env().await;
    let p = FixtureProvider::widgets();
    let redacted = index(
        &e,
        &p,
        1,
        "Call with Maya Vale",
        "email maya.vale@wrapt.example",
    )
    .await;
    let gone = index(&e, &p, 2, "Maya Vale visit", "x").await;
    let other = index(&e, &p, 3, "Unrelated", "nothing").await;
    // Phase 1 redacted the first source; the second entity was purged.
    p.put(
        redacted,
        Fixture::widget(1, "Call with [erased]")
            .version(2)
            .docs(vec![
                SearchDoc::main("Call with [erased]", DocAcl::org()).with_body("email [erased]"),
            ]),
    );
    p.remove(gone);
    let other_doc = e.doc_ids(other).await;
    let h = handler(&e, &p);

    let report = h
        .erase(&pcx(LegalHolds::empty()), &subject(), EraseMode::Delete)
        .await
        .unwrap();
    assert_eq!(changed(&report, &EraseAction::Redacted), 1);
    assert_eq!(changed(&report, &EraseAction::Deleted), 1);
    assert_eq!(e.docs_of(redacted).await[0].2, "Call with [erased]");
    assert!(e.docs_of(gone).await.is_empty());
    assert_eq!(
        e.doc_ids(other).await,
        other_doc,
        "unrelated documents are untouched"
    );
    assert!(
        h.find(&pcx(LegalHolds::empty()), &subject())
            .await
            .unwrap()
            .is_empty()
    );
    // idempotent
    let again = h
        .erase(&pcx(LegalHolds::empty()), &subject(), EraseMode::Delete)
        .await
        .unwrap();
    assert_eq!(again.total_changed(), 0);
}

#[tokio::test]
async fn documents_without_a_provider_or_after_a_permanent_failure_are_deleted() {
    let e = env().await;
    let p = FixtureProvider::widgets();
    let kept_by_provider = index(&e, &p, 1, "Maya Vale", "x").await;
    // A document whose reference no provider owns.
    let orphan = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO search.document (doc_id, entity_id, ref, module, kind, part, title, body, \
         source_version, updated_at, doc_sha256, visibility) \
         SELECT gen_random_uuid(), $1, 'ZZ-1', 'zz', 'zz', part, title, body, \
                source_version, updated_at, doc_sha256, visibility \
         FROM search.document WHERE entity_id = $2",
    )
    .bind(orphan)
    .bind(kept_by_provider)
    .execute(e.pool())
    .await
    .unwrap();
    p.fail_next_documents(wrapt_search_api::ProviderError::Permanent("broken".into()));
    let h = handler(&e, &p);
    let report = h
        .erase(&pcx(LegalHolds::empty()), &subject(), EraseMode::Delete)
        .await
        .unwrap();
    assert_eq!(changed(&report, &EraseAction::Deleted), 2);
    assert_eq!(e.doc_count().await, 0);
}

#[tokio::test]
async fn a_retryable_provider_failure_is_unavailable_and_held_entities_are_kept() {
    let e = env().await;
    let p = FixtureProvider::widgets();
    let held = index(&e, &p, 1, "Maya Vale (held)", "x").await;
    let live = index(&e, &p, 2, "Maya Vale", "x").await;
    let h = handler(&e, &p);
    p.fail_next_documents(wrapt_search_api::ProviderError::Retryable("later".into()));
    let err = h
        .erase(&pcx(LegalHolds::new([held])), &subject(), EraseMode::Delete)
        .await
        .err();
    assert!(matches!(err, Some(PrivacyError::Unavailable(_))), "{err:?}");
    // the retry works; the held entity's documents stay and are reported as retained
    p.put(
        live,
        Fixture::widget(2, "[erased]")
            .version(2)
            .docs(vec![SearchDoc::main("[erased]", DocAcl::org())]),
    );
    let report = h
        .erase(&pcx(LegalHolds::new([held])), &subject(), EraseMode::Delete)
        .await
        .unwrap();
    assert_eq!(changed(&report, &EraseAction::Redacted), 1);
    assert_eq!(
        changed(
            &report,
            &EraseAction::Retained {
                reason: "legal hold".to_owned()
            }
        ),
        1
    );
    assert_eq!(e.docs_of(held).await[0].2, "Maya Vale (held)");
}

#[tokio::test]
async fn an_erasure_does_not_wait_for_a_plugin_that_is_away() {
    let e = env().await;
    let p = FixtureProvider::widgets();
    let id = index(&e, &p, 1, "Maya Vale", "x").await;
    p.elsewhere(true);
    let h = handler(&e, &p);
    let report = h
        .erase(&pcx(LegalHolds::empty()), &subject(), EraseMode::Delete)
        .await
        .unwrap();
    assert_eq!(changed(&report, &EraseAction::Deleted), 1);
    assert_eq!(e.doc_count().await, 0);

    // The plugin erased its own copy when it came back. Now the record is found again.
    p.put(
        id,
        Fixture::widget(1, "[erased]")
            .version(2)
            .docs(vec![SearchDoc::main("[erased]", DocAcl::org())]),
    );
    p.elsewhere(false);
    let runner = wrapt_search::QueueRunner::new(
        Providers::new(vec![p.clone()]).unwrap(),
        e.db.clone(),
        support::system_cx(),
        wrapt_jobs::JobWakes::new(),
    );
    runner.run_once().await.unwrap();
    assert_eq!(e.docs_of(id).await[0].2, "[erased]");
}

#[tokio::test]
async fn expire_is_a_no_op_and_non_system_callers_are_refused() {
    let e = env().await;
    let p = FixtureProvider::widgets();
    index(&e, &p, 1, "Maya Vale", "x").await;
    let h = handler(&e, &p);
    let cutoffs = Cutoffs {
        now: e.cx.now(),
        before: Default::default(),
        holds: LegalHolds::empty(),
    };
    assert_eq!(
        h.expire(&pcx(LegalHolds::empty()), &cutoffs)
            .await
            .unwrap()
            .total_deleted(),
        0
    );
    let member = PrivacyCtx {
        ctx: wrapt_testkit::user_ctx(wrapt_testkit::manual_clock()),
        holds: LegalHolds::empty(),
        request: None,
    };
    assert_eq!(
        h.find(&member, &subject()).await,
        Err(PrivacyError::Forbidden)
    );
    assert_eq!(
        h.export(&member, &subject()).await.err(),
        Some(PrivacyError::Forbidden)
    );
    assert_eq!(
        h.erase(&member, &subject(), EraseMode::Delete).await.err(),
        Some(PrivacyError::Forbidden)
    );
    assert_eq!(
        h.expire(&member, &cutoffs).await.err(),
        Some(PrivacyError::Forbidden)
    );
}

#[tokio::test]
async fn the_entry_lists_every_table_and_runs_in_phase_two() {
    let e = env().await;
    let p = FixtureProvider::widgets();
    let entry = privacy_entry(Arc::new(handler(&e, &p)));
    assert_eq!(entry.module, "search");
    assert_eq!(entry.phase, wrapt_privacy_api::Phase::Derived);
    assert!(entry.retention.is_empty());
    let listed: BTreeSet<String> = entry
        .categories
        .iter()
        .flat_map(|c| c.stores.iter())
        .chain(entry.not_personal.iter())
        .map(|s| (*s).to_owned())
        .collect();
    let tables: BTreeSet<String> = sqlx::query_scalar(
        "SELECT 'search.' || table_name FROM information_schema.tables \
         WHERE table_schema = 'search' AND table_type = 'BASE TABLE' AND table_name <> '_sqlx_migrations'",
    )
    .fetch_all(e.pool())
    .await
    .unwrap()
    .into_iter()
    .collect();
    assert_eq!(listed, tables);
}

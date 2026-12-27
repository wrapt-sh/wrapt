//! `search.indexer` (plan T3.2, D8) with real graph, events and a fixture `widgets` module.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use sqlx::query_as;
use support::widgets::{alice, widgets_env};
use support::{WIDGET_CREATED, WIDGET_DELETED, WIDGET_UPDATED};
use uuid::Uuid;
use wrapt_authz::Visibility;
use wrapt_events::EventFilter;
use wrapt_graph::Acl;
use wrapt_testkit::events::{drain, replay};

const INDEXER: &str = "search.indexer";

#[tokio::test]
async fn the_consumer_listens_to_the_triggers_and_acl_changes() {
    let w = widgets_env().await;
    assert_eq!(w.events.consumer_names(), [INDEXER]);
    let spec = wrapt_search::indexer_consumer(
        wrapt_search::Providers::new(vec![w.provider.clone()]).unwrap(),
    );
    assert_eq!(spec.name, "search.indexer");
    assert_eq!(
        spec.filter,
        EventFilter::Types(vec![
            "graph.entity.acl_changed",
            WIDGET_CREATED,
            WIDGET_DELETED,
            WIDGET_UPDATED,
        ])
    );
    w.env.test.close().await.unwrap();
}

#[tokio::test]
async fn a_created_entity_is_indexed() {
    let w = widgets_env().await;
    let (id, reference) = w.create("Northwind pilot", Acl::org()).await;
    assert_eq!(
        w.env.doc_count().await,
        0,
        "nothing is indexed before the consumer runs"
    );
    let report = drain(&w.events, w.db()).await.unwrap();
    assert_eq!(report.handled[INDEXER], 1);
    assert!(report.parked[INDEXER] == 0);
    let docs = w.env.docs_of(id).await;
    assert_eq!(docs.len(), 1);
    assert_eq!(docs[0].2, "Northwind pilot");
    assert_eq!(
        w.env.state_of(id).await,
        Some((reference.to_string(), "widget".into(), 1))
    );
    w.env.test.close().await.unwrap();
}

#[tokio::test]
async fn an_update_reindexes_the_entity() {
    let w = widgets_env().await;
    let (id, reference) = w.create("Northwind pilot", Acl::org()).await;
    drain(&w.events, w.db()).await.unwrap();
    let before = w.env.doc_ids(id).await;

    w.rename(id, &reference, 2, "Northwind rollout", &Acl::org())
        .await;
    let report = drain(&w.events, w.db()).await.unwrap();
    assert_eq!(report.handled[INDEXER], 1);
    let docs = w.env.docs_of(id).await;
    assert_eq!(docs.len(), 1);
    assert_eq!(docs[0].2, "Northwind rollout");
    assert!(!before.contains(&docs[0].0));
    assert_eq!(w.env.state_of(id).await.unwrap().2, 2);
    w.env.test.close().await.unwrap();
}

#[tokio::test]
async fn an_acl_change_reindexes_with_the_new_acl() {
    let w = widgets_env().await;
    let (id, reference) = w.create("Private plans", Acl::org()).await;
    drain(&w.events, w.db()).await.unwrap();
    let visibility = |w: &support::widgets::WidgetsEnv| {
        let pool = w.env.pool().clone();
        async move {
            query_as::<_, (String, Vec<Uuid>)>(
                "SELECT visibility, acl_principals FROM search.document WHERE entity_id = $1",
            )
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    assert_eq!(visibility(&w).await, ("org".into(), vec![]));

    let restricted = Acl {
        visibility: Visibility::Restricted,
        principals: vec![alice().as_uuid()],
        data_class: None,
    };
    w.set_acl(id, &reference, 2, "Private plans", restricted)
        .await;
    let report = drain(&w.events, w.db()).await.unwrap();
    assert_eq!(
        report.handled[INDEXER], 1,
        "only graph.entity.acl_changed triggered it"
    );
    assert_eq!(
        visibility(&w).await,
        ("restricted".into(), vec![alice().as_uuid()])
    );
    w.env.test.close().await.unwrap();
}

#[tokio::test]
async fn a_delete_event_removes_the_documents_and_keeps_the_tombstone() {
    let w = widgets_env().await;
    let (id, reference) = w.create("Doomed", Acl::org()).await;
    drain(&w.events, w.db()).await.unwrap();
    assert_eq!(w.env.doc_count().await, 1);

    w.delete(id, &reference, 2).await;
    drain(&w.events, w.db()).await.unwrap();
    assert_eq!(w.env.doc_count().await, 0);
    assert!(w.env.state_of(id).await.is_some());
    w.env.test.close().await.unwrap();
}

#[tokio::test]
async fn an_event_also_reindexes_the_entities_the_provider_names() {
    let w = widgets_env().await;
    let (id, reference) = w.create("Parent", Acl::org()).await;
    let (other, other_reference) = w.create("Below", Acl::org()).await;
    drain(&w.events, w.db()).await.unwrap();
    // The other entity changed without an event of its own: one event stands for both.
    w.provider.put(
        other,
        support::widgets::fixture(&other_reference, 2, "Below, renamed", &Acl::org()),
    );
    w.provider.set_also_affected(vec![other]);
    w.rename(id, &reference, 2, "Parent, renamed", &Acl::org())
        .await;
    drain(&w.events, w.db()).await.unwrap();
    assert_eq!(w.env.docs_of(id).await[0].2, "Parent, renamed");
    assert_eq!(w.env.docs_of(other).await[0].2, "Below, renamed");
    w.env.test.close().await.unwrap();
}

#[tokio::test]
async fn a_large_also_affected_set_is_indexed_in_bounded_chunks() {
    let w = widgets_env().await;
    let (id, reference) = w.create("Parent", Acl::org()).await;
    drain(&w.events, w.db()).await.unwrap();
    let others: Vec<Uuid> = (1..=60u128).map(|i| Uuid::from_u128(0x7000 + i)).collect();
    for (n, other) in others.iter().enumerate() {
        w.provider.put(
            *other,
            support::widgets::fixture(&reference, 1, &format!("Below {n}"), &Acl::org()),
        );
    }
    w.provider.set_also_affected(others.clone());
    w.rename(id, &reference, 2, "Parent, renamed", &Acl::org())
        .await;
    let capture = wrapt_testkit::statements::capture();
    let report = drain(&w.events, w.db()).await.unwrap();
    let statements = capture.finish();
    assert_eq!(report.handled[INDEXER], 1);
    assert_eq!(report.parked[INDEXER], 0);
    // One placeholder insert per indexing transaction (the event machinery commits too, so
    // the COMMITs of the whole drain are not a measure).
    let transactions = statements
        .iter()
        .filter(|s| {
            s.trim_start()
                .starts_with("INSERT INTO search.entity_state")
        })
        .count();
    assert!(
        transactions >= 3,
        "61 entities took {transactions} indexing transactions: {statements:#?}"
    );
    assert_eq!(w.env.docs_of(id).await[0].2, "Parent, renamed");
    for other in others {
        assert_eq!(w.env.docs_of(other).await.len(), 1, "{other}");
    }
    w.env.test.close().await.unwrap();
}

#[tokio::test]
async fn an_event_of_an_unindexed_prefix_is_ignored() {
    let w = widgets_env().await;
    w.emit_foreign().await;
    let report = drain(&w.events, w.db()).await.unwrap();
    assert_eq!(report.handled[INDEXER], 1);
    assert_eq!(report.parked[INDEXER], 0);
    assert_eq!(w.env.doc_count().await, 0);
    let states: i64 = sqlx::query_scalar("SELECT count(*) FROM search.entity_state")
        .fetch_one(w.env.pool())
        .await
        .unwrap();
    assert_eq!(states, 0);
    w.env.test.close().await.unwrap();
}

#[tokio::test]
async fn a_replay_changes_nothing() {
    let w = widgets_env().await;
    let (id, reference) = w.create("Replayed", Acl::org()).await;
    w.rename(id, &reference, 2, "Replayed twice", &Acl::org())
        .await;
    drain(&w.events, w.db()).await.unwrap();
    let ids = w.env.doc_ids(id).await;
    let state = w.env.state_of(id).await;
    assert_eq!(ids.len(), 1);

    let report = replay(&w.events, w.db(), INDEXER).await.unwrap();
    assert_eq!(report.handled[INDEXER], 2, "both events are handled again");
    assert_eq!(w.env.doc_ids(id).await, ids, "the same doc_ids");
    assert_eq!(w.env.state_of(id).await, state);
    w.env.test.close().await.unwrap();
}

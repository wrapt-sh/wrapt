//! Who sees what (plan T4.2 "visibility"): the pre-filter predicate, the graph post-filter, the
//! scope gate and the content statement. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use support::corpus::{
    Added, World, agent, alice_p, bob, bob_id, group, guest, pat, refs, request, restricted_to,
    with_classes, world,
};
use wrapt_core::principal::DataClass;
use wrapt_graph::Acl;
use wrapt_search_api::{Group, SearchDoc, SearchError, SearchRequest};

fn kinds(q: &str) -> SearchRequest {
    SearchRequest {
        group: Group::Kind,
        limit: Some(20),
        ..request(q)
    }
}

async fn add_doc(w: &World, title: &str, acl: Acl) -> Added {
    w.add_as(title, "note", acl, |doc| vec![SearchDoc::main(title, doc)])
        .await
}

#[tokio::test]
async fn a_restricted_entity_is_invisible_to_others_in_items_and_totals() {
    let w = world().await;
    let secret = add_doc(
        &w,
        "Pelican acquisition plan",
        restricted_to(&[support::widgets::alice()]),
    )
    .await;
    let open = add_doc(&w, "Pelican picnic", Acl::org()).await;

    let for_bob = w.query(&bob(), kinds("pelican")).await;
    assert_eq!(refs(&for_bob), [open.reference.to_string()]);
    assert_eq!(group(&for_bob, "note").total_estimate, 1);
    assert!(!format!("{for_bob:?}").contains("acquisition"));

    let for_alice = w.query(&alice_p(), kinds("pelican")).await;
    assert_eq!(group(&for_alice, "note").total_estimate, 2);
    assert!(refs(&for_alice).contains(&secret.reference.to_string()));

    // by reference, too: Bob gets nothing for the secret's key
    let by_key = w
        .query(&bob(), request(&secret.reference.to_string()))
        .await;
    assert!(
        !refs(&by_key).contains(&secret.reference.to_string()),
        "{by_key:?}"
    );
    assert!(!format!("{by_key:?}").contains("acquisition"));
}

#[tokio::test]
async fn a_data_class_is_needed_even_for_an_acl_member() {
    let w = world().await;
    let acl = Acl {
        data_class: Some(DataClass::CrmPii),
        ..restricted_to(&[bob_id()])
    };
    add_doc(&w, "Pelican customer contact", acl).await;
    let without = w.query(&bob(), kinds("pelican")).await;
    assert!(without.groups.is_empty(), "{without:?}");
    let with = w
        .query(&with_classes(bob(), &[DataClass::CrmPii]), kinds("pelican"))
        .await;
    assert_eq!(group(&with, "note").total_estimate, 1);
    // another class does not help
    let other = w
        .query(
            &with_classes(bob(), &[DataClass::Revenue]),
            kinds("pelican"),
        )
        .await;
    assert!(other.groups.is_empty());
}

#[tokio::test]
async fn a_document_with_several_data_classes_needs_all_of_them() {
    let w = world().await;
    let acl = Acl::org();
    w.add_as("Pelican mixed", "note", acl, |doc| {
        vec![SearchDoc::main(
            "Pelican mixed",
            doc.with_data_class(DataClass::CrmPii)
                .with_data_class(DataClass::Revenue),
        )]
    })
    .await;
    let one = with_classes(bob(), &[DataClass::CrmPii]);
    assert!(w.query(&one, kinds("pelican")).await.groups.is_empty());
    let both = with_classes(bob(), &[DataClass::CrmPii, DataClass::Revenue]);
    // the graph entity itself has no class; the document's classes gate the content
    assert_eq!(w.query(&both, kinds("pelican")).await.groups.len(), 1);
}

#[tokio::test]
async fn a_guest_sees_no_org_row_but_sees_rows_that_name_it() {
    let w = world().await;
    add_doc(&w, "Pelican org page", Acl::org()).await;
    let named = add_doc(&w, "Pelican shared page", restricted_to(&[bob_id()])).await;
    let seen = w.query(&guest(), kinds("pelican")).await;
    assert_eq!(refs(&seen), [named.reference.to_string()]);
    assert_eq!(group(&seen, "note").total_estimate, 1);
}

#[tokio::test]
async fn a_pat_sees_only_the_modules_it_may_read_and_needs_search_read() {
    let w = world().await;
    add_doc(&w, "Pelican tasks page", Acl::org()).await;
    // module `tasks` readable: found
    let ok = pat(&["search:read", "tasks:read"]);
    assert_eq!(w.query(&ok, kinds("pelican")).await.groups.len(), 1);
    // search:read without tasks:read: nothing of `tasks`
    let no_module = pat(&["search:read", "notes:read"]);
    assert!(
        w.query(&no_module, kinds("pelican"))
            .await
            .groups
            .is_empty()
    );
    // no search:read: forbidden, whatever else it holds
    let no_search = pat(&["tasks:read"]);
    let err = w.try_query(&no_search, kinds("pelican")).await.unwrap_err();
    assert!(
        matches!(err, SearchError::Forbidden(ref m) if m.contains("search:read")),
        "{err:?}"
    );
    // a scope on another module does not help
    let other = pat(&["inbox:read"]);
    assert!(w.try_query(&other, kinds("pelican")).await.is_err());
}

#[tokio::test]
async fn an_agent_with_a_resource_limit_sees_only_its_entities() {
    let w = world().await;
    let mine = add_doc(&w, "Pelican mine", Acl::org()).await;
    add_doc(&w, "Pelican theirs", Acl::org()).await;
    let limited = agent(&[&mine]);
    let r = w.query(&limited, kinds("pelican")).await;
    assert_eq!(refs(&r), [mine.reference.to_string()]);
    assert_eq!(group(&r, "note").total_estimate, 1);
}

#[tokio::test]
async fn index_lag_an_org_document_of_a_restricted_entity_is_dropped_and_not_counted() {
    let w = world().await;
    let lagging = add_doc(&w, "Pelican lagging", Acl::org()).await;
    add_doc(&w, "Pelican fine", Acl::org()).await;
    // the graph says restricted to Alice; the index still says org (no re-index yet)
    w.graph_acl(&lagging, restricted_to(&[support::widgets::alice()]))
        .await;
    let r = w.query(&bob(), kinds("pelican")).await;
    assert_eq!(group(&r, "note").total_estimate, 1, "{r:?}");
    assert!(!refs(&r).contains(&lagging.reference.to_string()));
    // Alice still sees both
    assert_eq!(
        group(&w.query(&alice_p(), kinds("pelican")).await, "note").total_estimate,
        2
    );
}

#[tokio::test]
async fn a_deleted_entity_whose_documents_are_still_indexed_is_dropped() {
    let w = world().await;
    let gone = add_doc(&w, "Pelican gone", Acl::org()).await;
    add_doc(&w, "Pelican here", Acl::org()).await;
    w.graph_delete(&gone).await;
    let r = w.query(&alice_p(), kinds("pelican")).await;
    assert_eq!(group(&r, "note").total_estimate, 1);
    assert!(!refs(&r).contains(&gone.reference.to_string()));
    // its key resolves to nothing live either
    let by_key = w
        .query(&alice_p(), request(&gone.reference.to_string()))
        .await;
    assert!(
        !refs(&by_key).contains(&gone.reference.to_string()),
        "{by_key:?}"
    );
}

#[tokio::test]
async fn snippets_come_only_from_visible_rows() {
    let w = world().await;
    let hidden_acl = restricted_to(&[support::widgets::alice()]);
    w.add_as("Pelican visible", "note", Acl::org(), |doc| {
        vec![SearchDoc::main("Pelican visible", doc).with_body("pelican sightings are public")]
    })
    .await;
    w.add_as("Pelican hidden", "note", hidden_acl, |doc| {
        vec![SearchDoc::main("Pelican hidden", doc).with_body("pelican SECRETPHRASE launch codes")]
    })
    .await;
    let r = w.query(&bob(), kinds("pelican")).await;
    let text = serde_json::to_string(&r).unwrap();
    assert!(
        !text.contains("SECRETPHRASE") && !text.contains("hidden"),
        "{text}"
    );
    assert!(text.contains("sightings"));
    let r = w.query(&alice_p(), kinds("pelican")).await;
    assert!(serde_json::to_string(&r).unwrap().contains("SECRETPHRASE"));
}

//! Retrieval and ranking of `Search::query` against a real index and graph (plan T4.2).
//! Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

#[path = "../relevance/eval.rs"]
mod eval;

use serde_json::json;
use support::corpus::{World, alice_p, group, refs, request, titles, world};
use wrapt_graph::Acl;
use wrapt_search_api::{
    Anchor, DocAcl, FacetFilter, Group, Mode, Part, SearchDoc, SearchError, SearchRequest,
};

async fn finds(w: &World, q: &str) -> Vec<String> {
    titles(&w.query(&alice_p(), request(q)).await)
}

#[tokio::test]
async fn a_prefix_finds_the_title() {
    let w = world().await;
    w.add("Northwind pilot").await;
    w.add("Southwind review").await;
    assert_eq!(finds(&w, "nort").await, ["Northwind pilot"]);
    assert_eq!(finds(&w, "northwind pil").await, ["Northwind pilot"]);
}

#[tokio::test]
async fn a_typo_finds_the_title_by_trigram() {
    let w = world().await;
    w.add("Northwind pilot").await;
    w.add("Unrelated budget").await;
    assert_eq!(finds(&w, "nortwind").await, ["Northwind pilot"]);
}

#[tokio::test]
async fn accents_are_ignored_both_ways() {
    let w = world().await;
    w.add("Café menu").await;
    w.add("Cafe rules").await;
    w.add("München office").await;
    let mut both = finds(&w, "cafe").await;
    both.sort();
    assert_eq!(both, ["Cafe rules", "Café menu"]);
    let mut accented = finds(&w, "café").await;
    accented.sort();
    assert_eq!(accented, ["Cafe rules", "Café menu"]);
    assert_eq!(finds(&w, "munchen").await, ["München office"]);
}

#[tokio::test]
async fn a_typo_of_the_key_finds_the_entity() {
    let w = world().await;
    let mut twelfth = None;
    for n in 1..=12 {
        let a = w
            .add(&format!(
                "Filler number {}",
                ["a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l"][n - 1]
            ))
            .await;
        if n == 12 {
            twelfth = Some(a);
        }
    }
    let twelfth = twelfth.unwrap();
    assert_eq!(twelfth.reference.to_string(), "WG-12");
    for q in ["WG12", "wg12", "WG-12", "wg-12"] {
        assert!(
            w.search_refs(q).await.contains(&"WG-12".to_owned()),
            "{q} did not find WG-12"
        );
    }
}

#[tokio::test]
async fn an_alias_keyword_is_found_exactly_and_by_typo() {
    let w = world().await;
    let a = w
        .add_as("Retire the old gateway", "widget", Acl::org(), |acl| {
            vec![SearchDoc::main("Retire the old gateway", acl).with_keywords(["LEGACY-77"])]
        })
        .await;
    w.add("Something else entirely").await;
    let want = vec![a.reference.to_string()];
    for q in ["LEGACY-77", "legacy-77", "legacy77", "Legacy 77"] {
        assert_eq!(w.search_refs(q).await, want, "{q}");
    }
}

#[tokio::test]
async fn the_exact_reference_is_first_even_against_a_fresh_owned_entity_titled_like_it() {
    let w = world().await;
    for n in 1..=11 {
        w.add(&format!("Filler {n} of eleven")).await;
    }
    // WG-12: an old, suggested entity: weak on every boost
    let old = w
        .add_as("Quarterly roadmap", "widget", Acl::org(), |acl| {
            let mut doc =
                SearchDoc::main("Quarterly roadmap", acl).with_facet("status", "suggested");
            doc = doc.with_occurred_at("2019-01-01T00:00:00Z".parse().unwrap());
            vec![doc]
        })
        .await;
    assert_eq!(old.reference.to_string(), "WG-12");
    // WG-13: fresh, the viewer's own, titled "WG-12": matches full text and trigram strongly
    let alice = support::widgets::alice();
    w.add_as("WG-12", "widget", Acl::org(), |acl| {
        vec![SearchDoc::main("WG-12", acl).with_affinity(vec![alice.as_uuid()])]
    })
    .await;
    let results = w.query(&alice_p(), request("WG-12")).await;
    let items = &results.groups[0].items;
    assert_eq!(items[0].reference, "WG-12", "{items:#?}");
    assert_eq!(items[1].reference, "WG-13");
    assert!(
        items[1].score > items[0].score,
        "the pinned entity must win by tier, not by score: {items:#?}"
    );
}

#[tokio::test]
async fn a_merged_or_lower_case_reference_still_pins() {
    let w = world().await;
    let a = w.add("Quarterly roadmap").await;
    w.add("WG-1 mentioned in a title").await;
    let key = a.reference.to_string();
    let lower = key.to_lowercase();
    assert_eq!(w.search_refs(&lower).await[0], key);
}

#[tokio::test]
async fn kinds_and_facets_filter() {
    let w = world().await;
    for (title, kind, status) in [
        ("Roadmap alpha", "note", "open"),
        ("Roadmap beta", "note", "done"),
        ("Roadmap gamma", "meeting", "open"),
    ] {
        w.add_as(title, kind, Acl::org(), |acl| {
            vec![
                SearchDoc::main(title, acl)
                    .with_facet("status", status)
                    .with_facet("points", 3)
                    .with_facet("flag", true),
            ]
        })
        .await;
    }
    let ask = |kinds: Option<Vec<&str>>, facets: Option<serde_json::Value>| SearchRequest {
        kinds: kinds.map(|k| k.into_iter().map(str::to_owned).collect()),
        facets: facets.map(|f| serde_json::from_value::<FacetFilter>(f).unwrap()),
        ..request("roadmap")
    };
    let q = |r: SearchRequest| {
        let w = &w;
        async move {
            let mut t = titles(&w.query(&alice_p(), r).await);
            t.sort();
            t
        }
    };
    assert_eq!(q(ask(None, None)).await.len(), 3);
    assert_eq!(q(ask(Some(vec!["meeting"]), None)).await, ["Roadmap gamma"]);
    assert_eq!(
        q(ask(Some(vec!["nothing_serves_this"]), None)).await,
        Vec::<String>::new()
    );
    let eq = |field: &str, value: serde_json::Value| json!({"and": [{"field": field, "op": "eq", "value": value}]});
    assert_eq!(
        q(ask(None, Some(eq("status", json!("open"))))).await,
        ["Roadmap alpha", "Roadmap gamma"]
    );
    assert_eq!(
        q(ask(Some(vec!["note"]), Some(eq("status", json!("open"))))).await,
        ["Roadmap alpha"]
    );
    let any = json!({"and": [{"field": "status", "op": "in", "value": ["done", "blocked"]}]});
    assert_eq!(q(ask(None, Some(any))).await, ["Roadmap beta"]);
    // numbers and booleans are compared as JSON: "3" is not 3
    assert_eq!(q(ask(None, Some(eq("points", json!(3))))).await.len(), 3);
    assert!(
        q(ask(None, Some(eq("points", json!("3")))))
            .await
            .is_empty()
    );
    assert_eq!(q(ask(None, Some(eq("flag", json!(true))))).await.len(), 3);
    assert!(
        q(ask(None, Some(eq("flag", json!(false)))))
            .await
            .is_empty()
    );
    // a missing facet never matches
    assert!(
        q(ask(None, Some(eq("absent", json!("x")))))
            .await
            .is_empty()
    );
    // conditions are ANDed
    let both = json!({"and": [
        {"field": "status", "op": "eq", "value": "open"},
        {"field": "points", "op": "in", "value": [1, 2]}]});
    assert!(q(ask(None, Some(both))).await.is_empty());
}

#[tokio::test]
async fn groups_by_kind_carry_totals_and_cursors() {
    let w = world().await;
    for i in 0..4 {
        w.add_as(&format!("Roadmap note {i}"), "note", Acl::org(), |acl| {
            vec![SearchDoc::main(format!("Roadmap note {i}"), acl)]
        })
        .await;
    }
    w.add_as("Roadmap meeting", "meeting", Acl::org(), |acl| {
        vec![SearchDoc::main("Roadmap meeting", acl)]
    })
    .await;
    let req = SearchRequest {
        group: Group::Kind,
        limit: Some(2),
        ..request("roadmap")
    };
    let results = w.query(&alice_p(), req).await;
    assert_eq!(results.groups.len(), 2);
    assert!(results.next_cursor.is_none() && !results.truncated);
    let notes = group(&results, "note");
    assert_eq!((notes.items.len(), notes.total_estimate), (2, 4));
    assert!(notes.next_cursor.is_some());
    let meetings = group(&results, "meeting");
    assert_eq!((meetings.items.len(), meetings.total_estimate), (1, 1));
    assert!(meetings.next_cursor.is_none());
}

#[tokio::test]
async fn a_hit_has_snippet_highlights_anchor_and_more_anchors() {
    let w = world().await;
    let a = w
        .add_as("Northwind weekly", "meeting", Acl::org(), |acl: DocAcl| {
            let seg = |t: u64, body: &str| {
                SearchDoc::main("Northwind weekly", acl.clone())
                    .with_part(
                        Part::Segment,
                        Some(Anchor::Segment {
                            t_ms: t,
                            end_ms: t + 5000,
                            speaker: None,
                        }),
                    )
                    .with_body(body)
            };
            vec![
                SearchDoc::main("Northwind weekly", acl.clone()).with_subtitle("Oct 16 · Zoom"),
                seg(130_000, "the reviewers want the pelican list with links"),
                seg(195_000, "another pelican remark"),
                seg(260_000, "third pelican remark"),
                seg(300_000, "fourth pelican remark"),
            ]
        })
        .await;
    let results = w.query(&alice_p(), request("pelican")).await;
    let hit = &results.groups[0].items[0];
    assert_eq!(hit.reference, a.reference.to_string());
    assert_eq!(hit.kind, "meeting");
    assert_eq!(hit.title, "Northwind weekly");
    let snippet = hit.snippet.as_deref().unwrap();
    assert!(snippet.contains("pelican"), "{snippet}");
    let [start, end] = hit.highlights.snippet[0];
    let units: Vec<u16> = snippet.encode_utf16().collect();
    assert_eq!(
        String::from_utf16(&units[start as usize..end as usize]).unwrap(),
        "pelican"
    );
    assert!(hit.highlights.title.is_empty());
    assert!(
        hit.anchor
            .as_deref()
            .unwrap()
            .starts_with(&format!("{}@00:0", hit.reference))
    );
    assert_eq!(hit.more_anchors.len(), 2);
    assert!(hit.anchor_detail.as_ref().unwrap().get("t_ms").is_some());
    assert!(hit.anchor_detail.as_ref().unwrap().get("type").is_none());
    // a title match highlights the title
    let results = w.query(&alice_p(), request("northwind")).await;
    let hit = &results.groups[0].items[0];
    assert_eq!(hit.highlights.title, vec![[0, 9]]);
    // a main document with no body has no snippet
    assert!(hit.snippet.is_none() || !hit.snippet.as_deref().unwrap().is_empty());
}

#[tokio::test]
async fn a_hit_without_a_body_has_no_snippet_and_a_chip() {
    let w = world().await;
    w.add_as("Standalone", "note", Acl::org(), |acl| {
        vec![SearchDoc::main("Standalone", acl).with_facet("status", "open")]
    })
    .await;
    let hit = &w.query(&alice_p(), request("standalone")).await.groups[0].items[0];
    assert_eq!(hit.snippet, None);
    assert_eq!(hit.chip.status.as_deref(), Some("open"));
    assert_eq!(hit.subtitle, None);
}

#[tokio::test]
async fn a_query_with_no_word_still_finds_by_key() {
    let w = world().await;
    let a = w.add("Plain").await;
    let key = a.reference.to_string();
    assert_eq!(w.search_refs(&key).await, std::slice::from_ref(&key));
    assert!(w.search_refs("???").await.is_empty());
    assert!(w.search_refs("!!!").await.is_empty());
}

#[tokio::test]
async fn stop_words_and_operator_characters_do_not_break_the_query() {
    let w = world().await;
    w.add("The pilot").await;
    for q in [
        "the",
        "a & b | c",
        "x:*",
        "'; DROP TABLE search.document; --",
        "(((",
        "\\",
        "a!b",
    ] {
        w.try_query(&alice_p(), request(q))
            .await
            .unwrap_or_else(|e| panic!("{q}: {e}"));
    }
    assert_eq!(w.search_refs("the pilot").await.len(), 1);
}

#[tokio::test]
async fn hybrid_and_semantic_are_invalid_and_bounds_hold() {
    let w = world().await;
    for mode in [Mode::Hybrid, Mode::Semantic] {
        let err = w
            .try_query(
                &alice_p(),
                SearchRequest {
                    mode,
                    ..request("x")
                },
            )
            .await
            .unwrap_err();
        assert!(matches!(err, SearchError::InvalidQuery { ref pointer, .. } if pointer == "/mode"));
    }
    let err = w.try_query(&alice_p(), request("  ")).await.unwrap_err();
    assert!(matches!(err, SearchError::InvalidQuery { ref pointer, .. } if pointer == "/q"));
}

#[tokio::test]
async fn the_recency_of_a_newer_entity_ranks_it_first() {
    let w = world().await;
    w.add_as("Budget old", "note", Acl::org(), |acl| {
        vec![
            SearchDoc::main("Budget plan", acl)
                .with_occurred_at("2025-01-01T00:00:00Z".parse().unwrap()),
        ]
    })
    .await;
    let fresh = w
        .add_as("Budget new", "note", Acl::org(), |acl| {
            vec![
                SearchDoc::main("Budget plan", acl)
                    .with_occurred_at("2026-10-19T00:00:00Z".parse().unwrap()),
            ]
        })
        .await;
    let found = refs(&w.query(&alice_p(), request("budget plan")).await);
    assert_eq!(found[0], fresh.reference.to_string());
}

#[tokio::test]
async fn a_stem_that_differs_from_the_simple_form_still_matches() {
    let w = world().await;
    w.add("Planned launch").await;
    w.add("Unrelated budget").await;
    assert_eq!(finds(&w, "planning").await, ["Planned launch"]);
    assert_eq!(finds(&w, "planned").await, ["Planned launch"]);
}

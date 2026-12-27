//! The query compiler against Postgres (ADR-0004 D14, D18; plan T16): lifecycle, visibility, links,
//! refs, relative dates, text search, grouping, totals, the oracle and pagination properties.
//! Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::{Value, json};
use sqlx::Row;
use sqlx::postgres::PgRow;
use support::graph::{QueryDb, Seed, guest, member, now, user};
use uuid::Uuid;
use wrapt_core::ErrorCode;
use wrapt_core::id::UserId;
use wrapt_core::page::{Group, GroupedPage, Page};
use wrapt_core::principal::{DataClass, DataClassSet, Principal, Role};
use wrapt_core::query::QueryRequest;
use wrapt_core::time::Timestamp;
use wrapt_fixture_widgets::{get_by_number, http::fields};
use wrapt_http::ApiError;
use wrapt_http::query::{QueryResult, RunInputs, run};

#[path = "../oracle/mod.rs"]
mod oracle;

pub const SELECT: &str = "w.id, w.title, w.status";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub id: Uuid,
    pub title: String,
    pub status: String,
}

pub fn map_row(row: &PgRow) -> Result<Item, sqlx::Error> {
    Ok(Item {
        id: row.try_get("id")?,
        title: row.try_get("title")?,
        status: row.try_get("status")?,
    })
}

/// Runs a request body as `viewer`, with `me` and a clock at `at`.
pub async fn run_at(
    db: &QueryDb,
    viewer: &Principal,
    me: UserId,
    at: Timestamp,
    body: &Value,
) -> Result<QueryResult<Item>, ApiError> {
    let request: QueryRequest = serde_json::from_value(body.clone()).unwrap();
    let mut tx = db.widgets_tx(me).await;
    let result = run(
        &mut tx,
        &db.graph,
        fields(),
        &request,
        &RunInputs {
            principal: viewer,
            me,
            now: at,
        },
        SELECT,
        map_row,
    )
    .await;
    tx.rollback().await.unwrap();
    result
}

/// Runs as `viewer` (also `me`), at the test clock.
pub async fn query(db: &QueryDb, viewer: &Principal, body: &Value) -> QueryResult<Item> {
    run_at(db, viewer, user(1), now(), body).await.unwrap()
}

pub fn page(result: QueryResult<Item>) -> Page<Item> {
    match result {
        QueryResult::Page(p) => p,
        QueryResult::Grouped(_) => panic!("expected a flat page"),
    }
}

pub fn grouped(result: QueryResult<Item>) -> GroupedPage<Item> {
    match result {
        QueryResult::Grouped(g) => g,
        QueryResult::Page(_) => panic!("expected groups"),
    }
}

pub fn titles(p: &Page<Item>) -> Vec<&str> {
    p.items.iter().map(|i| i.title.as_str()).collect()
}

pub fn group_titles(g: &Group<Item>) -> Vec<&str> {
    g.items.iter().map(|i| i.title.as_str()).collect()
}

fn alice() -> Principal {
    member(user(1))
}

/// A list of titles for a filter, newest first (the default sort).
async fn titles_for(db: &QueryDb, viewer: &Principal, body: Value) -> Vec<String> {
    page(query(db, viewer, &body).await)
        .items
        .into_iter()
        .map(|i| i.title)
        .collect()
}

// --- lifecycle ------------------------------------------------------------------------

#[tokio::test]
async fn archived_rows_leave_lists_boards_counts_and_totals_but_stay_readable_by_key() {
    let db = QueryDb::new().await;
    db.widget(Seed::new("live todo").created("2026-10-05T00:00:00Z"))
        .await;
    let (archived, archived_key) = db
        .widget(
            Seed::new("archived todo")
                .created("2026-10-04T00:00:00Z")
                .archived("2026-10-10T00:00:00Z"),
        )
        .await;
    let (deleted, deleted_key) = db
        .widget(
            Seed::new("trashed todo")
                .created("2026-10-03T00:00:00Z")
                .deleted("2026-10-11T00:00:00Z"),
        )
        .await;
    db.widget(
        Seed::new("archived and trashed")
            .created("2026-10-02T00:00:00Z")
            .archived("2026-10-10T00:00:00Z")
            .deleted("2026-10-11T00:00:00Z"),
    )
    .await;
    db.widget(
        Seed::new("live doing")
            .status("doing")
            .created("2026-10-01T00:00:00Z"),
    )
    .await;

    // the default list: live rows only, total included
    let p = page(query(&db, &alice(), &json!({"include_total": true})).await);
    assert_eq!(titles(&p), ["live todo", "live doing"]);
    assert_eq!(p.total, Some(2));

    // the board and its counts
    let g = grouped(
        query(
            &db,
            &alice(),
            &json!({"group_by": {"field": "status", "per_group_limit": 10}}),
        )
        .await,
    );
    let summary: Vec<_> = g
        .groups
        .iter()
        .map(|g| (g.key.clone(), g.count, group_titles(g)))
        .collect();
    assert_eq!(
        summary,
        [
            (json!("todo"), 1, vec!["live todo"]),
            (json!("doing"), 1, vec!["live doing"]),
        ]
    );

    // a filter on `archived_at` brings archived rows back; deleted rows never come
    let body =
        json!({"filter": {"field": "archived_at", "op": "gt", "value": "2026-01-01T00:00:00Z"}});
    assert_eq!(titles_for(&db, &alice(), body).await, ["archived todo"]);
    let both = json!({"filter": {"or": [
        {"field": "archived_at", "op": "is_null"},
        {"field": "archived_at", "op": "gt", "value": "2026-01-01T00:00:00Z"}
    ]}, "include_total": true});
    let p = page(query(&db, &alice(), &both).await);
    assert_eq!(titles(&p), ["live todo", "archived todo", "live doing"]);
    assert_eq!(p.total, Some(3));

    // single reads by key still resolve archived and trashed rows (they are the module's)
    let mut tx = db.widgets_tx(user(1)).await;
    let row = get_by_number(&mut tx, i64::try_from(archived_key.number()).unwrap())
        .await
        .unwrap();
    assert_eq!(row.id.as_uuid(), archived);
    assert!(row.archived_at.is_some());
    let row = get_by_number(&mut tx, i64::try_from(deleted_key.number()).unwrap())
        .await
        .unwrap();
    assert_eq!(row.id.as_uuid(), deleted);
    tx.rollback().await.unwrap();
}

// --- visibility ------------------------------------------------------------------------------------

#[tokio::test]
async fn visibility_applies_to_lists_totals_and_group_counts() {
    let db = QueryDb::new().await;
    let (bob, carol, group) = (user(2), user(3), Uuid::from_u128(0x0067_726f_7570));
    db.widget(Seed::new("open").created("2026-10-05T00:00:00Z"))
        .await;
    db.widget(
        Seed::new("for bob")
            .created("2026-10-04T00:00:00Z")
            .restricted_to(&[bob.as_uuid()]),
    )
    .await;
    db.widget(
        Seed::new("for the group")
            .created("2026-10-03T00:00:00Z")
            .restricted_to(&[group]),
    )
    .await;
    db.widget(
        Seed::new("pii")
            .created("2026-10-02T00:00:00Z")
            .data_class(DataClass::CrmPii),
    )
    .await;
    db.widget(
        Seed::new("for the guest")
            .created("2026-10-01T00:00:00Z")
            .restricted_to(&[carol.as_uuid()]),
    )
    .await;

    let all = json!({"include_total": true});
    let seen = |viewer: Principal| {
        let db = &db;
        let all = &all;
        async move {
            let p = page(query(db, &viewer, all).await);
            (
                p.items.iter().map(|i| i.title.clone()).collect::<Vec<_>>(),
                p.total,
            )
        }
    };
    // a plain member: org rows without a data class
    assert_eq!(seen(alice()).await, (vec!["open".to_owned()], Some(1)));
    // a restricted row only for the members of its ACL
    let (titles_bob, total_bob) = seen(member(bob)).await;
    assert_eq!(titles_bob, ["open", "for bob"]);
    assert_eq!(total_bob, Some(2));
    // a group principal counts
    let in_group = alice().with_groups([group]);
    assert_eq!(seen(in_group).await.0, ["open", "for the group"]);
    // a data class needs the grant
    let holder = alice().with_data_classes(DataClassSet::from_iter([DataClass::CrmPii]));
    assert_eq!(seen(holder).await.0, ["open", "pii"]);
    // a guest sees only rows that name them
    assert_eq!(seen(guest(carol)).await.0, ["for the guest"]);
    // an admin sees what members see (data classes still need grants)
    let mut admin = alice();
    admin.role = Role::Admin;
    assert_eq!(seen(admin).await.0, ["open"]);

    // group counts apply the predicate too
    let board = json!({"group_by": {"field": "status", "per_group_limit": 10}});
    let g = grouped(query(&db, &alice(), &board).await);
    assert_eq!(g.groups.len(), 1);
    assert_eq!(g.groups[0].count, 1);
    let g = grouped(query(&db, &member(bob), &board).await);
    assert_eq!(g.groups[0].count, 2);
}

#[tokio::test]
async fn a_pat_scoped_to_another_module_sees_no_widgets_while_the_session_does() {
    use wrapt_core::principal::PrincipalKind;
    let db = QueryDb::new().await;
    db.widget(Seed::new("open").created("2026-10-05T00:00:00Z"))
        .await;
    let session = alice();
    let pat = Principal::new(user(1), Role::Member, PrincipalKind::Pat)
        .with_scopes(["tasks:read".parse().unwrap()].into_iter().collect());
    let all = json!({"include_total": true});
    let p = page(query(&db, &session, &all).await);
    assert_eq!((titles(&p), p.total), (vec!["open"], Some(1)));
    let p = page(query(&db, &pat, &all).await);
    assert_eq!((titles(&p), p.total), (Vec::<&str>::new(), Some(0)));
    let board = json!({"group_by": {"field": "status", "per_group_limit": 10}});
    assert!(grouped(query(&db, &pat, &board).await).groups.is_empty());
}

/// A registry over the widgets table under a real module name, so scoped principals reach it.
fn tasks_fields() -> wrapt_http::query::FieldRegistry {
    use wrapt_http::query::{Field, FieldRegistry, FieldType};
    FieldRegistry::builder("tasks", "fx_widgets.widget", "w")
        .id_column("w.id")
        .field(Field::new("title", FieldType::Text, "w.title"))
        .build()
        .unwrap()
}

async fn run_tasks(db: &QueryDb, viewer: &Principal, body: &Value) -> Page<Item> {
    let registry = tasks_fields();
    let request: QueryRequest = serde_json::from_value(body.clone()).unwrap();
    let mut tx = db.widgets_tx(user(1)).await;
    let result = run(
        &mut tx,
        &db.graph,
        &registry,
        &request,
        &RunInputs {
            principal: viewer,
            me: user(1),
            now: now(),
        },
        SELECT,
        map_row,
    )
    .await
    .unwrap();
    tx.rollback().await.unwrap();
    page(result)
}

#[tokio::test]
async fn an_agent_limited_to_two_entities_lists_exactly_those_and_the_total_agrees() {
    use wrapt_core::agent::{LimitedEntity, ResourceLimit};
    use wrapt_core::id::GrantId;
    use wrapt_core::principal::{AgentScope, PrincipalKind};
    let db = QueryDb::new().await;
    let mut ids = Vec::new();
    for (n, title) in ["alpha", "beta", "gamma", "delta"].into_iter().enumerate() {
        let (id, _) = db
            .widget(Seed::new(title).created(&format!("2026-10-0{}T00:00:00Z", n + 1)))
            .await;
        ids.push((id, title));
    }
    let agent = |limit: Option<ResourceLimit>| {
        let mut scope = AgentScope::new(
            GrantId::new(),
            "TH-1".parse().unwrap(),
            "2026-10-24T10:00:00Z".parse().unwrap(),
        );
        scope.resource_limit = limit;
        Principal::new(user(1), Role::Member, PrincipalKind::Agent)
            .with_scopes(["tasks:read".parse().unwrap()].into_iter().collect())
            .with_agent(scope)
    };
    let listed = |picks: &[usize]| {
        ResourceLimit::new(picks.iter().map(|i| LimitedEntity {
            module: "tasks".to_owned(),
            id: ids[*i].0,
            reference: format!("WG-{}", i + 1).parse().unwrap(),
        }))
    };
    let all = json!({"include_total": true});

    // Without a limit the agent lists every readable row.
    let p = run_tasks(&db, &agent(None), &all).await;
    assert_eq!((p.items.len(), p.total), (4, Some(4)));

    // With a limit of two it lists exactly those two, and the total agrees.
    let p = run_tasks(&db, &agent(Some(listed(&[1, 3]))), &all).await;
    let mut got = titles(&p);
    got.sort_unstable();
    assert_eq!((got, p.total), (vec!["beta", "delta"], Some(2)));

    // A limit on another module leaves the rows of this one alone.
    let other = ResourceLimit::new([LimitedEntity {
        module: "notes".to_owned(),
        id: ids[0].0,
        reference: "N-1".parse().unwrap(),
    }]);
    let p = run_tasks(&db, &agent(Some(other)), &all).await;
    assert_eq!((p.items.len(), p.total), (4, Some(4)));
}

// --- links --------------------------------------------------------------------------------------------

#[tokio::test]
async fn linked_has_matches_both_directions_of_symmetric_and_directed_kinds() {
    let db = QueryDb::new().await;
    let (w1, _) = db
        .widget(Seed::new("w1").created("2026-10-04T00:00:00Z"))
        .await;
    let (w2, k2) = db
        .widget(Seed::new("w2").created("2026-10-03T00:00:00Z"))
        .await;
    let (w3, k3) = db
        .widget(Seed::new("w3").created("2026-10-02T00:00:00Z"))
        .await;
    let (_w4, _) = db
        .widget(Seed::new("w4").created("2026-10-01T00:00:00Z"))
        .await;
    let (g1, gk1) = db.gadget("g1").await;
    db.link(w1, w2, "relates_to").await; // symmetric, stored from w1
    db.link(w3, w2, "fx_blocks").await; // directed: w3 blocks w2
    db.link(w1, g1, "fx_blocks").await;

    let has = |kind: &str, target: &str| json!({"filter": {"field": "linked", "op": "has", "value": {"kind": kind, "ref": target}}});
    let t = |body: Value| {
        let db = &db;
        async move { titles_for(db, &alice(), body).await }
    };
    // symmetric: either end finds the other
    assert_eq!(t(has("relates_to", &k2.to_string())).await, ["w1"]);
    assert_eq!(t(has("relates_to", "WG-1")).await, ["w2"]);
    // directed: the source finds the target and the target finds the source (Both)
    assert_eq!(t(has("fx_blocks", &k2.to_string())).await, ["w3"]);
    assert_eq!(t(has("fx_blocks", &k3.to_string())).await, ["w2"]);
    // a link to a gadget
    assert_eq!(t(has("fx_blocks", &gk1.to_string())).await, ["w1"]);
    // another kind does not match
    assert_eq!(t(has("about", &k2.to_string())).await, Vec::<String>::new());
    // and composes with other conditions
    let both = json!({"filter": {"and": [
        {"field": "linked", "op": "has", "value": {"kind": "fx_blocks", "ref": k2.to_string()}},
        {"field": "title", "op": "eq", "value": "w9"}
    ]}});
    assert!(t(both).await.is_empty());
    // an unknown kind is invalid_query
    let err = run_at(
        &db,
        &alice(),
        user(1),
        now(),
        &has("no_such_kind", &k2.to_string()),
    )
    .await
    .unwrap_err();
    assert_eq!(err.problem().code, ErrorCode::InvalidQuery);
}

#[tokio::test]
async fn an_unreadable_ref_matches_exactly_like_an_unknown_one() {
    let db = QueryDb::new().await;
    let bob = user(2);
    let (hidden, hidden_key) = db
        .gadget_with(
            "hidden",
            wrapt_graph::Acl {
                visibility: wrapt_graph::Visibility::Restricted,
                principals: vec![bob.as_uuid()],
                data_class: None,
            },
        )
        .await;
    let (gated, gated_key) = db
        .gadget_with(
            "gated",
            wrapt_graph::Acl {
                visibility: wrapt_graph::Visibility::Org,
                principals: vec![],
                data_class: Some(DataClass::CrmPii),
            },
        )
        .await;
    let (gone, gone_key) = db.gadget("deleted soon").await;
    let (w1, _) = db
        .widget(
            Seed::new("w1")
                .gadget(hidden)
                .created("2026-10-04T00:00:00Z"),
        )
        .await;
    let (w2, _) = db
        .widget(
            Seed::new("w2")
                .gadget(gated)
                .created("2026-10-03T00:00:00Z"),
        )
        .await;
    let (w3, _) = db
        .widget(Seed::new("w3").gadget(gone).created("2026-10-02T00:00:00Z"))
        .await;
    db.widget(Seed::new("w4").created("2026-10-01T00:00:00Z"))
        .await;
    for w in [w1, w2, w3] {
        for g in [hidden, gated, gone] {
            db.link(w, g, "fx_blocks").await;
        }
    }
    let mut gadgets = wrapt_db::Tx::begin(
        db.test.db(),
        support::graph::GADGETS,
        &support::graph::ctx(user(1)),
    )
    .await
    .unwrap();
    db.graph.delete(&mut gadgets, gone).await.unwrap();
    gadgets.commit().await.unwrap();

    let unknown = "GD-999";
    // eq / in on the ref field, and linked has: nothing, the same as for the unknown ref
    for target in [
        hidden_key.to_string(),
        gated_key.to_string(),
        gone_key.to_string(),
    ] {
        for (real, fake) in [
            (
                json!({"filter": {"field": "gadget", "op": "eq", "value": target}}),
                json!({"filter": {"field": "gadget", "op": "eq", "value": unknown}}),
            ),
            (
                json!({"filter": {"field": "gadget", "op": "in", "value": [target]}}),
                json!({"filter": {"field": "gadget", "op": "in", "value": [unknown]}}),
            ),
            (
                json!({"filter": {"field": "linked", "op": "has", "value": {"kind": "fx_blocks", "ref": target}}}),
                json!({"filter": {"field": "linked", "op": "has", "value": {"kind": "fx_blocks", "ref": unknown}}}),
            ),
        ] {
            let a = page(query(&db, &alice(), &real).await);
            let b = page(query(&db, &alice(), &fake).await);
            assert!(a.items.is_empty(), "{target}: {real}");
            assert_eq!(a, b, "{target}: {real}");
        }
        // negations exclude nothing: the same as for the unknown ref (everything)
        for (real, fake) in [
            (
                json!({"filter": {"field": "gadget", "op": "neq", "value": target}}),
                json!({"filter": {"field": "gadget", "op": "neq", "value": unknown}}),
            ),
            (
                json!({"filter": {"field": "gadget", "op": "not_in", "value": [target]}}),
                json!({"filter": {"field": "gadget", "op": "not_in", "value": [unknown]}}),
            ),
        ] {
            let a = page(query(&db, &alice(), &real).await);
            let b = page(query(&db, &alice(), &fake).await);
            assert_eq!(a.items.len(), 4, "{target}: {real}");
            assert_eq!(a, b, "{target}: {real}");
        }
    }
    // the one who may read the restricted gadget sees what it links to
    let bobs = member(bob);
    let by_bob =
        json!({"filter": {"field": "gadget", "op": "eq", "value": hidden_key.to_string()}});
    let r = page(query(&db, &bobs, &by_bob).await);
    assert_eq!(titles(&r), ["w1"]);
    let linked = json!({"filter": {"field": "linked", "op": "has", "value": {"kind": "fx_blocks", "ref": hidden_key.to_string()}}});
    assert_eq!(
        titles(&page(query(&db, &bobs, &linked).await)),
        ["w1", "w2", "w3"]
    );
}

#[tokio::test]
async fn a_ref_field_filters_by_the_gadget_key_and_follows_archive_state() {
    let db = QueryDb::new().await;
    let (g1, k1) = db.gadget("g1").await;
    let (g2, k2) = db.gadget("g2").await;
    db.widget(
        Seed::new("on g1 a")
            .gadget(g1)
            .created("2026-10-05T00:00:00Z"),
    )
    .await;
    db.widget(
        Seed::new("on g1 b")
            .gadget(g1)
            .created("2026-10-04T00:00:00Z"),
    )
    .await;
    db.widget(
        Seed::new("on g2")
            .gadget(g2)
            .created("2026-10-03T00:00:00Z"),
    )
    .await;
    db.widget(Seed::new("loose").created("2026-10-02T00:00:00Z"))
        .await;
    let t = |body: Value| {
        let db = &db;
        async move { titles_for(db, &alice(), body).await }
    };
    let cond =
        |op: &str, value: Value| json!({"filter": {"field": "gadget", "op": op, "value": value}});
    assert_eq!(
        t(cond("eq", json!(k1.to_string()))).await,
        ["on g1 a", "on g1 b"]
    );
    assert_eq!(
        t(cond("in", json!([k1.to_string(), k2.to_string()])))
            .await
            .len(),
        3
    );
    // negation includes the rows without a gadget
    assert_eq!(
        t(cond("neq", json!(k1.to_string()))).await,
        ["on g2", "loose"]
    );
    assert_eq!(
        t(cond("not_in", json!([k1.to_string(), k2.to_string()]))).await,
        ["loose"]
    );
    assert_eq!(
        t(json!({"filter": {"field": "gadget", "op": "is_null"}})).await,
        ["loose"]
    );
    // an archived gadget still counts as a readable target
    let mut gadgets = wrapt_db::Tx::begin(
        db.test.db(),
        support::graph::GADGETS,
        &support::graph::ctx(user(1)),
    )
    .await
    .unwrap();
    db.graph.archive(&mut gadgets, g1).await.unwrap();
    gadgets.commit().await.unwrap();
    assert_eq!(
        t(cond("eq", json!(k1.to_string()))).await,
        ["on g1 a", "on g1 b"]
    );
    // a ref with the wrong prefix is a validation error, not an empty result
    let err = run_at(&db, &alice(), user(1), now(), &cond("eq", json!("WG-1")))
        .await
        .unwrap_err();
    assert_eq!(err.problem().code, ErrorCode::InvalidQuery);
}

// --- users, dates and text -------------------------------------------------------------------------------

#[tokio::test]
async fn at_me_is_the_calling_user() {
    let db = QueryDb::new().await;
    let (me, other) = (user(1), user(2));
    db.widget(
        Seed::new("mine")
            .assignee(me)
            .created("2026-10-05T00:00:00Z"),
    )
    .await;
    db.widget(
        Seed::new("theirs")
            .assignee(other)
            .created("2026-10-04T00:00:00Z"),
    )
    .await;
    db.widget(Seed::new("nobody").created("2026-10-03T00:00:00Z"))
        .await;
    let cond =
        |op: &str, value: Value| json!({"filter": {"field": "assignee", "op": op, "value": value}});
    let as_user = |who: UserId, body: Value| {
        let db = &db;
        async move {
            page(run_at(db, &member(who), who, now(), &body).await.unwrap())
                .items
                .into_iter()
                .map(|i| i.title)
                .collect::<Vec<_>>()
        }
    };
    assert_eq!(as_user(me, cond("eq", json!("@me"))).await, ["mine"]);
    assert_eq!(as_user(other, cond("eq", json!("@me"))).await, ["theirs"]);
    assert_eq!(
        as_user(me, cond("neq", json!("@me"))).await,
        ["theirs", "nobody"]
    );
    assert_eq!(
        as_user(
            me,
            json!({"filter": {"or": [
                {"field": "assignee", "op": "eq", "value": "@me"},
                {"field": "assignee", "op": "is_null"}
            ]}})
        )
        .await,
        ["mine", "nobody"]
    );
    assert_eq!(
        as_user(me, cond("in", json!([other.as_uuid().to_string()]))).await,
        ["theirs"]
    );
    // a handle is not supported yet
    let err = run_at(&db, &alice(), me, now(), &cond("eq", json!("@maya")))
        .await
        .unwrap_err();
    assert_eq!(err.problem().code, ErrorCode::InvalidQuery);
}

#[tokio::test]
async fn relative_dates_follow_the_manual_clock() {
    let db = QueryDb::new().await;
    // 2026-10-22 is a Thursday: the ISO week starts on Monday the 19th
    for (title, due) in [
        ("sun", "2026-10-18"),
        ("mon", "2026-10-19"),
        ("yesterday", "2026-10-21"),
        ("today", "2026-10-22"),
        ("tomorrow", "2026-10-23"),
        ("plus seven", "2026-10-29"),
        ("plus eight", "2026-10-30"),
    ] {
        db.widget(Seed::new(title).due(due).created("2026-10-01T00:00:00Z"))
            .await;
    }
    db.widget(Seed::new("no date").created("2026-10-01T00:00:00Z"))
        .await;
    let due = |op: &str, relative: &str| json!({"filter": {"field": "due_on", "op": op, "value": {"relative": relative}}, "sort": [{"field": "due_on"}]});
    let t = |at: &str, body: Value| {
        let db = &db;
        let at: Timestamp = at.parse().unwrap();
        async move {
            page(run_at(db, &alice(), user(1), at, &body).await.unwrap())
                .items
                .into_iter()
                .map(|i| i.title)
                .collect::<Vec<_>>()
        }
    };
    let noon = "2026-10-22T12:00:00Z";
    assert_eq!(t(noon, due("eq", "today")).await, ["today"]);
    assert_eq!(t(noon, due("eq", "yesterday")).await, ["yesterday"]);
    assert_eq!(
        t(noon, due("lt", "today")).await,
        ["sun", "mon", "yesterday"]
    );
    assert_eq!(t(noon, due("lte", "+7d")).await.len(), 6);
    assert_eq!(t(noon, due("lt", "+7d")).await.len(), 5);
    assert_eq!(t(noon, due("gte", "start_of_week")).await.len(), 6);
    assert_eq!(t(noon, due("lt", "start_of_week")).await, ["sun"]);
    assert_eq!(t(noon, due("gte", "start_of_month")).await.len(), 7);
    assert_eq!(t(noon, due("gt", "-3d")).await.len(), 5);
    // the same request a week later means other dates
    assert_eq!(
        t("2026-10-29T08:00:00Z", due("eq", "today")).await,
        ["plus seven"]
    );
    assert_eq!(
        t("2026-10-29T08:00:00Z", due("lt", "start_of_week"))
            .await
            .len(),
        5
    );
    // instants: `today` is the start of the UTC day
    for (title, at) in [
        ("early", "2026-10-22T00:00:00Z"),
        ("late", "2026-10-21T23:59:59Z"),
    ] {
        db.widget(Seed::new(title).created(at)).await;
    }
    let created =
        json!({"filter": {"field": "created_at", "op": "gte", "value": {"relative": "today"}}});
    assert_eq!(t(noon, created).await, ["early"]);
}

#[tokio::test]
async fn text_search_matches_title_or_note_case_insensitively_with_literal_wildcards() {
    let db = QueryDb::new().await;
    for (title, note, at) in [
        ("Pricing page", None, "2026-10-05T00:00:00Z"),
        (
            "Roadmap",
            Some("about PRICING tiers"),
            "2026-10-04T00:00:00Z",
        ),
        ("Unrelated", Some("nothing"), "2026-10-03T00:00:00Z"),
        ("Discount 50% off", None, "2026-10-02T00:00:00Z"),
        ("Discount 500 off", None, "2026-10-01T00:00:00Z"),
        ("snake_case", None, "2026-09-30T00:00:00Z"),
        ("snakeXcase", None, "2026-09-29T00:00:00Z"),
        ("back\\slash", None, "2026-09-28T00:00:00Z"),
    ] {
        let mut s = Seed::new(title).created(at);
        if let Some(n) = note {
            s = s.note(n);
        }
        db.widget(s).await;
    }
    let text = |t: &str| json!({"text": t});
    assert_eq!(
        titles_for(&db, &alice(), text("pricing")).await,
        ["Pricing page", "Roadmap"]
    );
    assert_eq!(titles_for(&db, &alice(), text("  PRICING ")).await.len(), 2);
    assert_eq!(
        titles_for(&db, &alice(), text("50%")).await,
        ["Discount 50% off"]
    );
    assert_eq!(titles_for(&db, &alice(), text("e_c")).await, ["snake_case"]);
    assert_eq!(
        titles_for(&db, &alice(), text("k\\s")).await,
        ["back\\slash"]
    );
    assert_eq!(titles_for(&db, &alice(), text("zzz")).await.len(), 0);
    // contains / starts_with escape the wildcards as well
    let contains = |op: &str, v: &str| json!({"filter": {"field": "title", "op": op, "value": v}});
    assert_eq!(
        titles_for(&db, &alice(), contains("contains", "e_c")).await,
        ["snake_case"]
    );
    assert_eq!(
        titles_for(&db, &alice(), contains("starts_with", "discount 5"))
            .await
            .len(),
        2
    );
    assert_eq!(
        titles_for(&db, &alice(), contains("starts_with", "%"))
            .await
            .len(),
        0
    );
    assert_eq!(
        titles_for(&db, &alice(), contains("eq", "roadmap"))
            .await
            .len(),
        0
    );
    assert_eq!(
        titles_for(&db, &alice(), contains("eq", "Roadmap")).await,
        ["Roadmap"]
    );
    // text combines with filters
    let both = json!({"text": "pricing", "filter": {"field": "note", "op": "is_null"}});
    assert_eq!(titles_for(&db, &alice(), both).await, ["Pricing page"]);
}

// --- grouping ----------------------------------------------------------------------------------------------------

fn seeds_by_status() -> Vec<Seed> {
    let mut seeds = Vec::new();
    for (i, status) in [
        "todo", "todo", "todo", "todo", "todo", "doing", "doing", "doing", "done",
    ]
    .into_iter()
    .enumerate()
    {
        seeds.push(
            Seed::new(&format!("{status} {i}"))
                .status(status)
                .created(&format!("2026-10-{:02}T00:00:00Z", 20 - i)),
        );
    }
    seeds
}

#[tokio::test]
async fn grouping_by_status_gives_declaration_order_counts_limits_and_cursors() {
    let db = QueryDb::new().await;
    db.bulk_widgets(&seeds_by_status()).await;
    let board = json!({"group_by": {"field": "status", "per_group_limit": 2}});
    let g = grouped(query(&db, &alice(), &board).await);
    let keys: Vec<_> = g.groups.iter().map(|g| g.key.clone()).collect();
    // declaration order, not alphabetical (doing < done < todo)
    assert_eq!(keys, [json!("todo"), json!("doing"), json!("done")]);
    let counts: Vec<_> = g.groups.iter().map(|g| g.count).collect();
    assert_eq!(counts, [5, 3, 1]);
    assert_eq!(group_titles(&g.groups[0]), ["todo 0", "todo 1"]);
    assert_eq!(group_titles(&g.groups[1]), ["doing 5", "doing 6"]);
    assert_eq!(group_titles(&g.groups[2]), ["done 8"]);
    assert!(g.groups[0].next_cursor.is_some());
    assert!(g.groups[1].next_cursor.is_some());
    assert!(g.groups[2].next_cursor.is_none());

    // a limit that fits the whole group leaves no cursor
    let wide = json!({"group_by": {"field": "status", "per_group_limit": 5}});
    let g = grouped(query(&db, &alice(), &wide).await);
    assert_eq!(g.groups[0].items.len(), 5);
    assert!(g.groups[0].next_cursor.is_none());
    assert!(g.groups[1].next_cursor.is_none());

    // load more: one group, the count stays the whole group's, the cursor continues exactly
    let mut all = vec![];
    let mut cursor = None;
    loop {
        let mut body =
            json!({"group_by": {"field": "status", "per_group_limit": 2, "group_key": "todo"}});
        if let Some(c) = &cursor {
            body["cursor"] = json!(c);
        }
        let g = grouped(query(&db, &alice(), &body).await);
        assert_eq!(g.groups.len(), 1);
        assert_eq!(g.groups[0].key, json!("todo"));
        assert_eq!(g.groups[0].count, 5, "the count is the whole group's");
        all.extend(g.groups[0].items.iter().map(|i| i.title.clone()));
        match &g.groups[0].next_cursor {
            Some(c) => cursor = Some(c.as_str().to_owned()),
            None => break,
        }
    }
    assert_eq!(all, ["todo 0", "todo 1", "todo 2", "todo 3", "todo 4"]);

    // the first board's cursor for `doing` works with `doing`'s group key only
    let doing_cursor = {
        let g = grouped(query(&db, &alice(), &board).await);
        g.groups[1].next_cursor.clone().unwrap()
    };
    let more = json!({"group_by": {"field": "status", "per_group_limit": 2, "group_key": "doing"},
                      "cursor": doing_cursor.as_str()});
    let g = grouped(query(&db, &alice(), &more).await);
    assert_eq!(group_titles(&g.groups[0]), ["doing 7"]);
    assert!(g.groups[0].next_cursor.is_none());
    let wrong = json!({"group_by": {"field": "status", "per_group_limit": 2, "group_key": "todo"},
                       "cursor": doing_cursor.as_str()});
    let err = run_at(&db, &alice(), user(1), now(), &wrong)
        .await
        .unwrap_err();
    assert_eq!(err.problem().code, ErrorCode::CursorMismatch);
    // a cursor without a group key is invalid
    let bare = json!({"group_by": {"field": "status", "per_group_limit": 2},
                      "cursor": doing_cursor.as_str()});
    let err = run_at(&db, &alice(), user(1), now(), &bare)
        .await
        .unwrap_err();
    assert_eq!(err.problem().code, ErrorCode::InvalidQuery);
    // a group with no rows is a group with no entry
    let none = json!({"group_by": {"field": "status", "per_group_limit": 2, "group_key": "done"},
                      "filter": {"field": "title", "op": "eq", "value": "nothing"}});
    assert!(grouped(query(&db, &alice(), &none).await).groups.is_empty());
}

#[tokio::test]
async fn the_null_group_of_a_nullable_groupable_field_orders_last_and_loads_more() {
    let db = QueryDb::new().await;
    let mut seeds = Vec::new();
    for (i, priority) in [Some(2), None, Some(1), None, None, Some(1), None]
        .into_iter()
        .enumerate()
    {
        let mut s =
            Seed::new(&format!("p{i}")).created(&format!("2026-10-{:02}T00:00:00Z", 20 - i));
        s.priority = priority;
        seeds.push(s);
    }
    db.bulk_widgets(&seeds).await;
    let board = json!({"group_by": {"field": "priority", "per_group_limit": 2}});
    let g = grouped(query(&db, &alice(), &board).await);
    let keys: Vec<_> = g.groups.iter().map(|g| g.key.clone()).collect();
    assert_eq!(
        keys,
        [json!(1), json!(2), Value::Null],
        "by value, nulls last"
    );
    let counts: Vec<_> = g.groups.iter().map(|g| g.count).collect();
    assert_eq!(counts, [2, 1, 4]);
    let null_group = &g.groups[2];
    assert_eq!(group_titles(null_group), ["p1", "p3"]);
    let cursor = null_group
        .next_cursor
        .clone()
        .expect("the null group has more");

    // load more in the null group: `group_key: null` plus that group's cursor
    let more = json!({"group_by": {"field": "priority", "per_group_limit": 2, "group_key": null},
                      "cursor": cursor.as_str()});
    let g = grouped(query(&db, &alice(), &more).await);
    assert_eq!(g.groups.len(), 1);
    assert_eq!(g.groups[0].key, Value::Null);
    assert_eq!(g.groups[0].count, 4);
    assert_eq!(group_titles(&g.groups[0]), ["p4", "p6"]);
    assert!(g.groups[0].next_cursor.is_none());

    // the null group's first page, selected without a cursor
    let first = json!({"group_by": {"field": "priority", "per_group_limit": 3, "group_key": null}});
    let g = grouped(query(&db, &alice(), &first).await);
    assert_eq!(group_titles(&g.groups[0]), ["p1", "p3", "p4"]);
    assert!(g.groups[0].next_cursor.is_some());

    // the null group's cursor is not a cursor of the group `1`
    let wrong = json!({"group_by": {"field": "priority", "per_group_limit": 2, "group_key": 1},
                       "cursor": cursor.as_str()});
    let err = run_at(&db, &alice(), user(1), now(), &wrong)
        .await
        .unwrap_err();
    assert_eq!(err.problem().code, ErrorCode::CursorMismatch);
    // a null group key on a field that is never null is a validation error
    let never = json!({"group_by": {"field": "status", "per_group_limit": 2, "group_key": null}});
    let err = run_at(&db, &alice(), user(1), now(), &never)
        .await
        .unwrap_err();
    assert_eq!(err.problem().code, ErrorCode::InvalidQuery);
}

// --- totals ----------------------------------------------------------------------------------------------------------------

async fn insert_numbered(db: &QueryDb, n: i64) {
    sqlx::query(
        "INSERT INTO fx_widgets.widget (id, title, priority, created_at, updated_at)
         SELECT gen_random_uuid(), 'w' || g, g, now(), now() FROM generate_series(1, $1::int8) g",
    )
    .bind(n)
    .execute(db.test.admin())
    .await
    .unwrap();
}

#[tokio::test]
async fn the_total_is_capped_at_ten_thousand() {
    let db = QueryDb::new().await;
    insert_numbered(&db, 10_001).await;
    let at = |op: &str, n: i64| {
        json!({"include_total": true, "limit": 1,
               "filter": {"field": "priority", "op": op, "value": n}})
    };
    let p = page(query(&db, &alice(), &json!({"include_total": true, "limit": 1})).await);
    assert_eq!(p.items.len(), 1);
    assert_eq!(p.total, Some(10_000));
    assert!(p.total_capped);
    assert!(p.next_cursor.is_some());
    // exactly the cap is not "capped"
    let p = page(query(&db, &alice(), &at("lte", 10_000)).await);
    assert_eq!(p.total, Some(10_000));
    assert!(!p.total_capped);
    let p = page(query(&db, &alice(), &at("lte", 9_999)).await);
    assert_eq!(p.total, Some(9_999));
    assert!(!p.total_capped);
    let p = page(query(&db, &alice(), &at("lte", 0)).await);
    assert_eq!(p.total, Some(0));
    assert!(p.items.is_empty());
    // the total does not depend on the cursor: page 2 reports the same total
    let first = page(query(&db, &alice(), &at("lte", 50)).await);
    let mut second = at("lte", 50);
    second["cursor"] = json!(first.next_cursor.unwrap().as_str());
    let second = page(query(&db, &alice(), &second).await);
    assert_eq!(second.total, Some(50));
    // without the flag there is no total
    let p = page(query(&db, &alice(), &json!({"limit": 1})).await);
    assert_eq!(p.total, None);
    assert!(!p.total_capped);
}

#[tokio::test]
async fn contains_none_excludes_any_overlap_and_includes_empty_and_null_arrays() {
    use wrapt_http::query::{Field, FieldRegistry, FieldType};
    let db = QueryDb::new().await;
    db.widget(Seed::new("bug").labels(&["bug", "feature"]))
        .await;
    db.widget(Seed::new("chore").labels(&["chore"])).await;
    db.widget(Seed::new("feature").labels(&["feature"])).await;
    db.widget(Seed::new("empty")).await;
    for nullable in [false, true] {
        let registry = FieldRegistry::builder("widgets", "fx_widgets.widget", "w")
            .id_column("w.id")
            .field(Field::new(
                "labels",
                FieldType::TextArray,
                if nullable {
                    "NULLIF(w.labels, '{}'::text[])"
                } else {
                    "w.labels"
                },
            ))
            .field(Field::new("title", FieldType::Text, "w.title").sortable())
            .default_sort("title", wrapt_core::query::SortDir::Asc)
            .build()
            .unwrap();
        let request: QueryRequest = serde_json::from_value(
            json!({"filter": {"field":"labels", "op":"contains_none", "value":["bug", "chore"]}}),
        )
        .unwrap();
        let mut tx = db.widgets_tx(user(1)).await;
        let result = run(
            &mut tx,
            &db.graph,
            &registry,
            &request,
            &RunInputs {
                principal: &alice(),
                me: user(1),
                now: now(),
            },
            SELECT,
            map_row,
        )
        .await
        .unwrap();
        assert_eq!(titles(&page(result)), ["empty", "feature"]);
    }
}

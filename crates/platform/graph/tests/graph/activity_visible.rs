//! `sql::push_activity_visible`: the one read rule of `events.activity` (ADR-0006 "Activity",
//! ADR-0009): the stored snapshot's principal and class terms, and every entity the entry names
//! readable now. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::collections::BTreeSet;

use sqlx::{Postgres, QueryBuilder, query};
use support::{GraphDb, outbox_db, principal};
use uuid::Uuid;
use wrapt_core::id::{GrantId, UserId};
use wrapt_core::principal::{
    AgentScope, DataClass, DataClassSet, LimitedEntity, Principal, PrincipalKind, ResourceLimit,
    Role, Scope, ScopeSet,
};
use wrapt_core::refs::Ref;
use wrapt_graph::sql;

const ME: Uuid = Uuid::from_u128(1);
const OTHER: Uuid = Uuid::from_u128(2);

fn names(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| (*s).to_owned()).collect()
}

fn holding(classes: &[DataClass]) -> Principal {
    principal(Role::Member, &[ME], classes)
}

fn both() -> Principal {
    holding(&[DataClass::Revenue, DataClass::CrmPii])
}

fn token(scopes: &[&str]) -> Principal {
    Principal::new(UserId::from_uuid(ME), Role::Member, PrincipalKind::Pat)
        .with_data_classes(
            [DataClass::Revenue, DataClass::CrmPii]
                .into_iter()
                .collect::<DataClassSet>(),
        )
        .with_scopes(
            scopes
                .iter()
                .map(|s| s.parse::<Scope>().unwrap())
                .collect::<ScopeSet>(),
        )
}

struct Ent<'a> {
    module: &'a str,
    visibility: &'a str,
    principals: &'a [Uuid],
    data_class: Option<&'a str>,
    data_classes: &'a [&'a str],
    state: &'a str,
    merged_into: Option<Uuid>,
}

impl Default for Ent<'_> {
    fn default() -> Self {
        Self {
            module: "tasks",
            visibility: "org",
            principals: &[],
            data_class: None,
            data_classes: &[],
            state: "active",
            merged_into: None,
        }
    }
}

async fn entity(g: &GraphDb, e: Ent<'_>) -> Uuid {
    let id = Uuid::now_v7();
    query(
        "INSERT INTO graph.entity (id, external_key, module, entity_type, title, visibility, \
         acl_principals, data_class, data_classes, state, merged_into) \
         VALUES ($1, $2, $3, 'thing', 'Row', $4, $5, $6, $7, $8, $9)",
    )
    .bind(id)
    .bind(format!("gx:{id}"))
    .bind(e.module)
    .bind(e.visibility)
    .bind(e.principals)
    .bind(e.data_class)
    .bind(names(e.data_classes))
    .bind(e.state)
    .bind(e.merged_into)
    .execute(g.test.admin())
    .await
    .unwrap();
    id
}

/// An `events.activity` row about `subject` that also names `related`, with a stored snapshot.
async fn entry(
    g: &GraphDb,
    subject: Uuid,
    related: &[Uuid],
    snapshot: (&str, &[Uuid], Option<&str>, &[&str]),
) -> Uuid {
    let id = Uuid::now_v7();
    let (visibility, principals, data_class, data_classes) = snapshot;
    query(
        "INSERT INTO events.activity (id, event_id, occurred_at, subject_id, subject_ref, \
         related_ids, actor, actor_user_id, kind, data, summary, visibility, acl_principals, \
         data_class, data_classes) \
         VALUES ($1, $2, now(), $3, 'T-1', $4, '{\"type\":\"system\"}', $5, 'updated', '{}', \
         'Updated', $6, $7, $8, $9)",
    )
    .bind(id)
    .bind(Uuid::now_v7())
    .bind(subject)
    .bind(related)
    .bind(ME)
    .bind(visibility)
    .bind(principals)
    .bind(data_class)
    .bind(names(data_classes))
    .execute(g.test.admin())
    .await
    .unwrap();
    id
}

const ORG: (&str, &[Uuid], Option<&str>, &[&str]) = ("org", &[], None, &[]);

async fn shown(g: &GraphDb, who: &Principal, ids: &[Uuid]) -> BTreeSet<Uuid> {
    let mut qb =
        QueryBuilder::<Postgres>::new("SELECT a.id FROM events.activity a WHERE a.id = ANY(");
    qb.push_bind(ids.to_vec());
    qb.push(") AND ");
    sql::push_activity_visible(&mut qb, who, "a").unwrap();
    let rows: Vec<(Uuid,)> = qb.build_query_as().fetch_all(g.test.admin()).await.unwrap();
    rows.into_iter().map(|(id,)| id).collect()
}

async fn is_shown(g: &GraphDb, who: &Principal, id: Uuid) -> bool {
    shown(g, who, &[id]).await.contains(&id)
}

#[tokio::test]
async fn a_bad_alias_is_rejected() {
    for bad in ["", "A", "a.b", "a; drop table x", "graph_activity_entity"] {
        let mut qb = QueryBuilder::<Postgres>::new("select ");
        assert!(
            sql::push_activity_visible(&mut qb, &Principal::system(), bad).is_err(),
            "{bad}"
        );
    }
}

#[tokio::test]
async fn rows_of_a_two_class_entity_need_both_classes() {
    let (g, _) = outbox_db().await;
    let e = entity(
        &g,
        Ent {
            data_class: Some("revenue"),
            data_classes: &["revenue", "crm.pii"],
            ..Ent::default()
        },
    )
    .await;
    let snap = ("org", &[][..], Some("revenue"), &["revenue", "crm.pii"][..]);
    let row = entry(&g, e, &[], snap).await;

    // a narrowed token and a person who lacks a class: hidden
    assert!(!is_shown(&g, &token(&["tasks:read", "dc:revenue"]), row).await);
    assert!(!is_shown(&g, &holding(&[DataClass::Revenue]), row).await);
    assert!(!is_shown(&g, &holding(&[DataClass::CrmPii]), row).await);
    assert!(!is_shown(&g, &holding(&[]), row).await);
    // holders and the system: shown
    assert!(is_shown(&g, &both(), row).await);
    assert!(is_shown(&g, &token(&["tasks:read", "dc:revenue", "dc:crm.pii"]), row).await);
    assert!(is_shown(&g, &Principal::system(), row).await);
}

#[tokio::test]
async fn a_row_whose_snapshot_is_wider_than_the_entity_is_still_checked_against_the_entity() {
    let (g, _) = outbox_db().await;
    // the entity later gained a second class; the old row stored only the first
    let e = entity(
        &g,
        Ent {
            data_class: Some("revenue"),
            data_classes: &["revenue", "crm.pii"],
            ..Ent::default()
        },
    )
    .await;
    let old = entry(&g, e, &[], ("org", &[], Some("revenue"), &[])).await;
    assert!(!is_shown(&g, &holding(&[DataClass::Revenue]), old).await);
    assert!(is_shown(&g, &both(), old).await);
}

#[tokio::test]
async fn a_member_removed_from_the_entitys_acl_loses_its_old_rows_though_the_row_lists_them() {
    let (g, _) = outbox_db().await;
    let e = entity(
        &g,
        Ent {
            visibility: "restricted",
            principals: &[ME, OTHER],
            ..Ent::default()
        },
    )
    .await;
    let row = entry(&g, e, &[], ("restricted", &[ME, OTHER], None, &[])).await;
    assert!(is_shown(&g, &holding(&[]), row).await);

    query("UPDATE graph.entity SET acl_principals = $2 WHERE id = $1")
        .bind(e)
        .bind(vec![OTHER])
        .execute(g.test.admin())
        .await
        .unwrap();
    assert!(!is_shown(&g, &holding(&[]), row).await, "removed member");
    // the system, and a principal that is still listed, are unaffected
    assert!(is_shown(&g, &Principal::system(), row).await);
    assert!(is_shown(&g, &principal(Role::Member, &[OTHER], &[]), row).await);
}

#[tokio::test]
async fn the_stored_snapshot_alone_can_hide_a_row_from_a_viewer_of_the_entity() {
    let (g, _) = outbox_db().await;
    let e = entity(&g, Ent::default()).await;
    // a conjunction snapshot that lists only OTHER
    let row = entry(&g, e, &[], ("restricted", &[OTHER], None, &[])).await;
    assert!(!is_shown(&g, &holding(&[]), row).await);
    assert!(is_shown(&g, &principal(Role::Member, &[OTHER], &[]), row).await);
}

#[tokio::test]
async fn a_link_entry_is_hidden_when_the_target_cannot_be_read() {
    let (g, _) = outbox_db().await;
    let from = entity(&g, Ent::default()).await;
    let to = entity(
        &g,
        Ent {
            module: "notes",
            ..Ent::default()
        },
    )
    .await;
    let row = entry(&g, from, &[to], ORG).await;
    assert!(is_shown(&g, &holding(&[]), row).await);
    assert!(is_shown(&g, &token(&["tasks:read", "notes:read"]), row).await);

    // the viewer lacks the target module's read scope
    assert!(!is_shown(&g, &token(&["tasks:read"]), row).await);

    // an agent whose resource limit lists another `notes` entity excludes the target
    let other_note = entity(
        &g,
        Ent {
            module: "notes",
            ..Ent::default()
        },
    )
    .await;
    let agent = |allowed: Uuid| {
        Principal::new(UserId::from_uuid(ME), Role::Member, PrincipalKind::Agent)
            .with_scopes(
                ["tasks:read", "notes:read"]
                    .iter()
                    .map(|s| s.parse::<Scope>().unwrap())
                    .collect::<ScopeSet>(),
            )
            .with_agent(
                AgentScope::new(
                    GrantId::new(),
                    "TH-1".parse::<Ref>().unwrap(),
                    "2026-10-24T10:00:00Z".parse().unwrap(),
                )
                .with_resource_limit(ResourceLimit::new([LimitedEntity {
                    module: "notes".into(),
                    id: allowed,
                    reference: "N-1".parse().unwrap(),
                }])),
            )
    };
    assert!(!is_shown(&g, &agent(other_note), row).await);
    assert!(is_shown(&g, &agent(to), row).await);

    // the target's ACL is narrowed after the entry was written
    query("UPDATE graph.entity SET visibility = 'restricted', acl_principals = $2 WHERE id = $1")
        .bind(to)
        .bind(vec![OTHER])
        .execute(g.test.admin())
        .await
        .unwrap();
    assert!(!is_shown(&g, &holding(&[]), row).await);
    // an unknown target hides the entry too, fail-closed
    let dangling = entry(&g, from, &[Uuid::now_v7()], ORG).await;
    assert!(!is_shown(&g, &holding(&[]), dangling).await);
    assert!(!is_shown(&g, &Principal::system(), dangling).await);
}

#[tokio::test]
async fn a_target_that_gained_a_class_hides_the_link_entry_from_a_reader_of_one() {
    let (g, _) = outbox_db().await;
    let from = entity(&g, Ent::default()).await;
    let to = entity(
        &g,
        Ent {
            data_class: Some("revenue"),
            data_classes: &["revenue", "crm.pii"],
            ..Ent::default()
        },
    )
    .await;
    let row = entry(&g, from, &[to], ORG).await;
    assert!(!is_shown(&g, &holding(&[DataClass::Revenue]), row).await);
    assert!(is_shown(&g, &both(), row).await);
}

#[tokio::test]
async fn a_merge_entry_shows_on_the_winners_timeline_to_a_reader_of_both() {
    let (g, _) = outbox_db().await;
    let winner = entity(&g, Ent::default()).await;
    let loser = entity(
        &g,
        Ent {
            state: "merged",
            merged_into: Some(winner),
            ..Ent::default()
        },
    )
    .await;
    let row = entry(&g, loser, &[winner], ORG).await;

    // the winner's timeline selects `related_ids @> array[winner]`
    let timeline = |who: Principal| {
        let g = &g;
        async move {
            let mut qb = QueryBuilder::<Postgres>::new(
                "SELECT a.id FROM events.activity a WHERE a.related_ids @> ARRAY[",
            );
            qb.push_bind(winner);
            qb.push("]::uuid[] AND ");
            sql::push_activity_visible(&mut qb, &who, "a").unwrap();
            let rows: Vec<(Uuid,)> = qb.build_query_as().fetch_all(g.test.admin()).await.unwrap();
            rows.into_iter().map(|(id,)| id).collect::<Vec<_>>()
        }
    };
    assert_eq!(timeline(holding(&[])).await, vec![row]);
    assert_eq!(timeline(Principal::system()).await, vec![row]);

    // access to the winner is lost
    query("UPDATE graph.entity SET visibility = 'restricted', acl_principals = $2 WHERE id = $1")
        .bind(winner)
        .bind(vec![OTHER])
        .execute(g.test.admin())
        .await
        .unwrap();
    assert!(timeline(holding(&[])).await.is_empty());
    assert_eq!(timeline(Principal::system()).await, vec![row], "system");
}

#[tokio::test]
async fn an_entry_naming_a_deleted_entity_is_hidden() {
    let (g, _) = outbox_db().await;
    for state in ["deleted", "purged", "erased"] {
        let gone = entity(
            &g,
            Ent {
                state,
                ..Ent::default()
            },
        )
        .await;
        let live = entity(&g, Ent::default()).await;
        let as_subject = entry(&g, gone, &[], ORG).await;
        let as_related = entry(&g, live, &[gone], ORG).await;
        for who in [holding(&[]), Principal::system()] {
            assert!(!is_shown(&g, &who, as_subject).await, "{state} subject");
            assert!(!is_shown(&g, &who, as_related).await, "{state} related");
        }
    }
    // archived entities keep their history
    let archived = entity(
        &g,
        Ent {
            state: "archived",
            ..Ent::default()
        },
    )
    .await;
    let row = entry(&g, archived, &[], ORG).await;
    assert!(is_shown(&g, &holding(&[]), row).await);
}

#[tokio::test]
async fn rows_batch_in_one_statement() {
    let (g, _) = outbox_db().await;
    let open = entity(&g, Ent::default()).await;
    let closed = entity(
        &g,
        Ent {
            visibility: "restricted",
            principals: &[OTHER],
            ..Ent::default()
        },
    )
    .await;
    let a = entry(&g, open, &[], ORG).await;
    let b = entry(&g, closed, &[], ORG).await;
    assert_eq!(shown(&g, &holding(&[]), &[a, b]).await, BTreeSet::from([a]));
    assert_eq!(
        shown(&g, &Principal::system(), &[a, b]).await,
        BTreeSet::from([a, b])
    );
}

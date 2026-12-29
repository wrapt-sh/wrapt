//! `Graph::entity_acl`, `Graph::entity_states` and `sql::push_readable` against real
//! `graph.entity` rows. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::collections::BTreeSet;

use sqlx::{PgPool, Postgres, QueryBuilder, query};
use support::{GraphDb, graph_db, widgets_tx};
use uuid::Uuid;
use wrapt_authz::{Action, Decision, Resource, Visibility, Visible, can_see, decide};
use wrapt_core::id::{GrantId, UserId};
use wrapt_core::principal::{
    AgentScope, DataClass, DataClassSet, LimitedEntity, Principal, PrincipalKind, ResourceLimit,
    Role, Scope, ScopeSet,
};
use wrapt_core::refs::Ref;
use wrapt_graph::{EntityAcl, EntityState, sql};

const USER: Uuid = Uuid::from_u128(0x0192_0000_0000_7000_8000_0000_0000_0b01);
const GROUP: Uuid = Uuid::from_u128(0x0192_0000_0000_7000_8000_0000_0000_0b02);
const OTHER: Uuid = Uuid::from_u128(0x0192_0000_0000_7000_8000_0000_0000_0b03);

fn scopes(list: &[&str]) -> ScopeSet {
    list.iter().map(|s| s.parse::<Scope>().unwrap()).collect()
}

fn member() -> Principal {
    Principal::new(
        UserId::from_uuid(USER),
        Role::Member,
        PrincipalKind::Session,
    )
}

#[allow(clippy::too_many_arguments)]
async fn insert(
    admin: &PgPool,
    key: &str,
    module: &str,
    visibility: &str,
    acl: &[Uuid],
    data_class: Option<DataClass>,
    state: &str,
) -> Uuid {
    let id = Uuid::now_v7();
    query(
        "INSERT INTO graph.entity (id, external_key, module, entity_type, title, visibility, \
         acl_principals, data_class, state) VALUES ($1, $2, $3, 'thing', 'Row', $4, $5, $6, $7)",
    )
    .bind(id)
    .bind(format!("gx:{key}"))
    .bind(module)
    .bind(visibility)
    .bind(acl)
    .bind(data_class.map(DataClass::as_str))
    .bind(state)
    .execute(admin)
    .await
    .unwrap();
    id
}

async fn entity_acl(g: &GraphDb, viewer: &Principal, ids: &[Uuid]) -> BTreeSet<Uuid> {
    let mut tx = widgets_tx(g, "alice").await;
    let out = g.graph.entity_acl(&mut tx, viewer, ids).await.unwrap();
    tx.rollback().await.unwrap();
    for (id, e) in &out {
        assert_eq!(*id, e.id);
    }
    out.into_keys().collect()
}

#[tokio::test]
async fn entity_acl_returns_module_acl_and_state_of_readable_entities() {
    let g = graph_db().await;
    let admin = g.test.admin();
    let open = insert(admin, "open", "tasks", "org", &[], None, "active").await;
    let archived = insert(admin, "arch", "notes", "org", &[], None, "archived").await;
    let mine = insert(
        admin,
        "mine",
        "tasks",
        "restricted",
        &[USER],
        Some(DataClass::Revenue),
        "active",
    )
    .await;
    let viewer = member().with_data_classes([DataClass::Revenue].into_iter().collect());

    let mut tx = widgets_tx(&g, "alice").await;
    let out = g
        .graph
        .entity_acl(&mut tx, &viewer, &[open, archived, mine, Uuid::now_v7()])
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    assert_eq!(out.len(), 3);
    assert_eq!(
        out[&open],
        EntityAcl {
            project_id: None,
            shared_project_ids: Vec::new(),
            openers: None,
            id: open,
            module: "tasks".into(),
            acl: wrapt_graph::Acl::org(),
            classes: DataClassSet::empty(),
            state: EntityState::Active,
        }
    );
    assert_eq!(out[&archived].module, "notes");
    assert_eq!(out[&archived].state, EntityState::Archived);
    assert_eq!(out[&mine].acl.visibility, Visibility::Restricted);
    assert_eq!(out[&mine].acl.principals, vec![USER]);
    assert_eq!(out[&mine].acl.data_class, Some(DataClass::Revenue));
}

#[tokio::test]
async fn entity_acl_omits_what_the_viewer_cannot_read() {
    let g = graph_db().await;
    let admin = g.test.admin();
    let org = insert(admin, "org", "tasks", "org", &[], None, "active").await;
    let unmatched = insert(
        admin,
        "unm",
        "tasks",
        "restricted",
        &[OTHER],
        None,
        "active",
    )
    .await;
    let classed = insert(
        admin,
        "cls",
        "tasks",
        "org",
        &[],
        Some(DataClass::Secrets),
        "active",
    )
    .await;
    let notes = insert(admin, "notes", "notes", "org", &[], None, "active").await;
    let deleted = insert(admin, "del", "tasks", "org", &[], None, "deleted").await;
    let purged = insert(admin, "pur", "tasks", "org", &[], None, "purged").await;
    let erased = insert(admin, "ers", "tasks", "org", &[], None, "erased").await;
    let notes_unlisted = insert(admin, "notes2", "notes", "org", &[], None, "active").await;
    let unknown = Uuid::now_v7();
    let all = [
        org,
        unmatched,
        classed,
        notes,
        notes_unlisted,
        deleted,
        purged,
        erased,
        unknown,
    ];

    // a plain member: org-visible live rows without a class they lack
    assert_eq!(
        entity_acl(&g, &member(), &all).await,
        BTreeSet::from([org, notes, notes_unlisted])
    );
    // a token scoped to tasks only
    let scoped = Principal::new(UserId::from_uuid(USER), Role::Member, PrincipalKind::Pat)
        .with_scopes(scopes(&["tasks:read"]));
    assert_eq!(entity_acl(&g, &scoped, &all).await, BTreeSet::from([org]));
    // a guest sees no org entity
    let guest = Principal::new(UserId::from_uuid(USER), Role::Guest, PrincipalKind::Session);
    assert!(entity_acl(&g, &guest, &all).await.is_empty());
    // an agent whose resource limit lists one `notes` entity: in `notes` it sees only that one
    // (modules the limit does not name are unaffected)
    let limited = Principal::new(UserId::from_uuid(USER), Role::Member, PrincipalKind::Agent)
        .with_scopes(scopes(&["tasks:read", "notes:read"]))
        .with_agent(
            AgentScope::new(
                GrantId::new(),
                "TH-1".parse::<Ref>().unwrap(),
                "2026-10-24T10:00:00Z".parse().unwrap(),
            )
            .with_resource_limit(ResourceLimit::new([LimitedEntity {
                module: "notes".into(),
                id: notes,
                reference: "N-1".parse().unwrap(),
            }])),
        );
    assert_eq!(
        entity_acl(&g, &limited, &all).await,
        BTreeSet::from([org, notes])
    );
    // an empty slice is no statement at all
    assert!(entity_acl(&g, &member(), &[]).await.is_empty());
}

#[tokio::test]
async fn entity_acl_and_entity_states_are_one_statement_each() {
    let g = graph_db().await;
    let admin = g.test.admin();
    let a = insert(admin, "s1", "tasks", "org", &[], None, "active").await;
    let b = insert(admin, "s2", "notes", "org", &[], None, "active").await;
    let mut tx = widgets_tx(&g, "alice").await;
    let capture = wrapt_testkit::statements::capture();
    g.graph
        .entity_acl(&mut tx, &member(), &[a, b])
        .await
        .unwrap();
    let acl = capture.finish();
    assert_eq!(acl.len(), 1, "{acl:?}");
    let capture = wrapt_testkit::statements::capture();
    g.graph.entity_states(&mut tx, &[a, b]).await.unwrap();
    let states = capture.finish();
    assert_eq!(states.len(), 1, "{states:?}");
    tx.rollback().await.unwrap();
}

#[tokio::test]
async fn entity_acl_any_returns_every_lifecycle_acl_in_one_statement() {
    let g = graph_db().await;
    let admin = g.test.admin();
    let mut expected = Vec::new();
    for state in ["active", "archived", "deleted", "purged", "erased"] {
        let id = insert(
            admin,
            state,
            "crm",
            "restricted",
            &[OTHER],
            Some(DataClass::CrmPii),
            state,
        )
        .await;
        expected.push((id, EntityState::parse(state).unwrap()));
    }
    let merged = insert(
        admin,
        "merged",
        "crm",
        "restricted",
        &[OTHER],
        Some(DataClass::CrmPii),
        "active",
    )
    .await;
    query("UPDATE graph.entity SET state = 'merged', merged_into = $2 WHERE id = $1")
        .bind(merged)
        .bind(expected[0].0)
        .execute(admin)
        .await
        .unwrap();
    expected.push((merged, EntityState::Merged));
    let unknown = Uuid::now_v7();
    let mut ids: Vec<_> = expected.iter().map(|(id, _)| *id).collect();
    ids.extend([unknown, merged]);
    let mut tx = widgets_tx(&g, "alice").await;
    let capture = wrapt_testkit::statements::capture();
    let out = g.graph.entity_acl_any(&mut tx, &ids).await.unwrap();
    assert_eq!(capture.finish().len(), 1);
    assert_eq!(out.len(), expected.len());
    assert!(!out.contains_key(&unknown));
    for (id, state) in expected {
        assert_eq!(
            out[&id],
            EntityAcl {
                project_id: None,
                shared_project_ids: Vec::new(),
                openers: None,
                id,
                module: "crm".into(),
                state,
                acl: wrapt_graph::Acl {
                    visibility: Visibility::Restricted,
                    principals: vec![OTHER],
                    data_class: Some(DataClass::CrmPii)
                },
                classes: [DataClass::CrmPii].into_iter().collect(),
            }
        );
    }
    let capture = wrapt_testkit::statements::capture();
    assert!(
        g.graph
            .entity_acl_any(&mut tx, &[])
            .await
            .unwrap()
            .is_empty()
    );
    assert!(capture.finish().is_empty());
    tx.rollback().await.unwrap();
}

#[tokio::test]
async fn entity_states_reports_every_state_without_a_visibility_filter() {
    let g = graph_db().await;
    let admin = g.test.admin();
    let mut expected = Vec::new();
    for state in ["active", "archived", "deleted", "erased", "purged"] {
        let id = insert(admin, state, "tasks", "restricted", &[OTHER], None, state).await;
        expected.push((id, EntityState::parse(state).unwrap()));
    }
    let winner = expected[0].0;
    let merged = insert(admin, "merged", "tasks", "org", &[], None, "active").await;
    query("UPDATE graph.entity SET state = 'merged', merged_into = $2 WHERE id = $1")
        .bind(merged)
        .bind(winner)
        .execute(admin)
        .await
        .unwrap();
    expected.push((merged, EntityState::Merged));

    let mut ids: Vec<Uuid> = expected.iter().map(|(id, _)| *id).collect();
    ids.push(Uuid::now_v7());
    let mut tx = widgets_tx(&g, "alice").await;
    let out = g.graph.entity_states(&mut tx, &ids).await.unwrap();
    assert!(
        g.graph
            .entity_states(&mut tx, &[])
            .await
            .unwrap()
            .is_empty()
    );
    tx.rollback().await.unwrap();
    assert_eq!(out.len(), expected.len());
    for (id, state) in expected {
        assert_eq!(out[&id], state);
    }
}

/// One principal per shape that matters, and a table of rows; the SQL fragment, `entity_acl` and
/// `can_see` / `decide` must agree.
#[tokio::test]
async fn push_readable_and_entity_acl_agree_with_can_see() {
    let g = graph_db().await;
    let admin = g.test.admin();
    struct R {
        id: Uuid,
        module: &'static str,
        visibility: Visibility,
        acl: Vec<Uuid>,
        class: Option<DataClass>,
        live: bool,
    }
    let mut rows = Vec::new();
    for module in ["tasks", "notes"] {
        for visibility in [Visibility::Org, Visibility::Restricted] {
            for acl in [vec![], vec![USER], vec![GROUP], vec![OTHER]] {
                for class in [None, Some(DataClass::Revenue), Some(DataClass::Secrets)] {
                    for state in ["active", "archived", "deleted", "purged"] {
                        let id = insert(
                            admin,
                            &format!("m{}", rows.len()),
                            module,
                            visibility.as_str(),
                            &acl,
                            class,
                            state,
                        )
                        .await;
                        rows.push(R {
                            id,
                            module,
                            visibility,
                            acl: acl.clone(),
                            class,
                            live: matches!(state, "active" | "archived"),
                        });
                    }
                }
            }
        }
    }
    let agent = |limit: Option<ResourceLimit>| {
        let mut a = AgentScope::new(
            GrantId::new(),
            "TH-1".parse::<Ref>().unwrap(),
            "2026-10-24T10:00:00Z".parse().unwrap(),
        );
        if let Some(l) = limit {
            a = a.with_resource_limit(l);
        }
        a
    };
    let some_tasks: Vec<LimitedEntity> = rows
        .iter()
        .filter(|r| r.module == "tasks")
        .step_by(7)
        .map(|r| LimitedEntity {
            module: "tasks".into(),
            id: r.id,
            reference: "T-1".parse().unwrap(),
        })
        .collect();
    let mut principals: Vec<(String, Principal)> = Vec::new();
    for role in [Role::Admin, Role::Member, Role::Guest] {
        for groups in [false, true] {
            for classes in [DataClassSet::new(), DataClassSet::ALL] {
                for (name, kind, scope) in [
                    ("session", PrincipalKind::Session, None),
                    (
                        "pat tasks",
                        PrincipalKind::Pat,
                        Some(scopes(&["tasks:read"])),
                    ),
                    (
                        "pat both",
                        PrincipalKind::Pat,
                        Some(scopes(&["tasks:read", "notes:read", "dc:revenue"])),
                    ),
                    ("pat none", PrincipalKind::Pat, Some(scopes(&[]))),
                ] {
                    let mut p = Principal::new(UserId::from_uuid(USER), role, kind)
                        .with_data_classes(classes);
                    if groups {
                        p = p.with_groups([GROUP]);
                    }
                    if let Some(s) = scope {
                        p = p.with_scopes(s);
                    }
                    principals.push((format!("{role:?} {name} groups={groups}"), p));
                }
                let limited = Principal::new(UserId::from_uuid(USER), role, PrincipalKind::Agent)
                    .with_data_classes(classes)
                    .with_scopes(scopes(&["tasks:read", "notes:read"]))
                    .with_agent(agent(Some(ResourceLimit::new(some_tasks.clone()))));
                principals.push((format!("{role:?} limited agent"), limited));
            }
        }
    }
    principals.push(("system".into(), Principal::system()));

    let ids: Vec<Uuid> = rows.iter().map(|r| r.id).collect();
    let (mut hits, mut checks) = (0_usize, 0_usize);
    for (name, p) in &principals {
        let expected: BTreeSet<Uuid> = rows
            .iter()
            .filter(|r| {
                let res = Resource {
                    id: r.id,
                    module: r.module,
                    visibility: r.visibility,
                    acl_principals: &r.acl,
                    data_class: r.class,
                };
                r.live
                    && decide(p, Action::Read, &res) == Decision::Allow
                    && can_see(p, &res, Visible::Content)
            })
            .map(|r| r.id)
            .collect();
        let mut qb = QueryBuilder::<Postgres>::new("SELECT x.id FROM graph.entity x WHERE ");
        sql::push_readable(&mut qb, p, "x.id").unwrap();
        let by_sql: BTreeSet<Uuid> = qb
            .build_query_scalar::<Uuid>()
            .fetch_all(admin)
            .await
            .unwrap()
            .into_iter()
            .collect();
        let ours: BTreeSet<Uuid> = ids
            .iter()
            .copied()
            .filter(|id| by_sql.contains(id))
            .collect();
        assert_eq!(ours, expected, "push_readable: {name}");
        assert_eq!(
            entity_acl(&g, p, &ids).await,
            expected,
            "entity_acl: {name}"
        );
        hits += expected.len();
        checks += 1;
    }
    assert!(hits > 0 && hits < checks * rows.len());
}

#[test]
fn push_readable_refuses_a_malformed_column() {
    for bad in ["", "id; drop table x", "T.id", "a.b.c", "x id"] {
        let mut qb = QueryBuilder::<Postgres>::new("select ");
        assert!(
            sql::push_readable(&mut qb, &member(), bad).is_err(),
            "{bad}"
        );
    }
}

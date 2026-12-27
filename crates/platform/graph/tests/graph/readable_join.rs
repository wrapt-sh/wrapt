//! `sql::push_readable_join` + `sql::push_readable_on` select exactly what `sql::push_readable`
//! selects (PF-01). Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::collections::BTreeSet;

use sqlx::{PgPool, Postgres, QueryBuilder, query};
use support::graph_db;
use uuid::Uuid;
use wrapt_core::id::{GrantId, UserId};
use wrapt_core::principal::{
    AgentScope, DataClassSet, Principal, PrincipalKind, Role, Scope, ScopeSet,
};
use wrapt_core::refs::Ref;
use wrapt_graph::sql;

const USER: Uuid = Uuid::from_u128(0x0192_0000_0000_7000_8000_0000_0000_0c01);
const GROUP: Uuid = Uuid::from_u128(0x0192_0000_0000_7000_8000_0000_0000_0c02);
const OTHER: Uuid = Uuid::from_u128(0x0192_0000_0000_7000_8000_0000_0000_0c03);

fn scopes(list: &[&str]) -> ScopeSet {
    list.iter().map(|s| s.parse::<Scope>().unwrap()).collect()
}

async fn seed(admin: &PgPool) -> Vec<Uuid> {
    let mut ids = Vec::new();
    for module in ["tasks", "notes"] {
        for visibility in ["org", "restricted"] {
            for acl in [vec![], vec![USER], vec![GROUP], vec![OTHER]] {
                for class in [None, Some("revenue"), Some("secrets")] {
                    for state in ["active", "archived", "deleted", "purged"] {
                        let id = Uuid::now_v7();
                        query(
                            "INSERT INTO graph.entity (id, external_key, module, entity_type, \
                             title, visibility, acl_principals, data_class, state) \
                             VALUES ($1, $2, $3, 'thing', 'Row', $4, $5, $6, $7)",
                        )
                        .bind(id)
                        .bind(format!("gx:j{}", ids.len()))
                        .bind(module)
                        .bind(visibility)
                        .bind(acl.clone())
                        .bind(class)
                        .bind(state)
                        .execute(admin)
                        .await
                        .unwrap();
                        ids.push(id);
                    }
                }
            }
        }
    }
    ids
}

#[tokio::test]
async fn the_join_form_returns_the_same_visible_set_as_push_readable() {
    let g = graph_db().await;
    let admin = g.test.admin();
    let ids = seed(admin).await;
    // a probe table of subjects: every entity, one unknown id and a NULL
    let mut subjects: Vec<Option<Uuid>> = ids.iter().copied().map(Some).collect();
    subjects.push(Some(Uuid::now_v7()));
    subjects.push(None);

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
            }
        }
    }
    principals.push((
        "agent".into(),
        Principal::new(UserId::from_uuid(USER), Role::Member, PrincipalKind::Agent)
            .with_data_classes(DataClassSet::ALL)
            .with_scopes(scopes(&["tasks:read"]))
            .with_agent(AgentScope::new(
                GrantId::new(),
                "TH-1".parse::<Ref>().unwrap(),
                "2026-10-24T10:00:00Z".parse().unwrap(),
            )),
    ));
    principals.push(("system".into(), Principal::system()));

    let (mut hits, mut checks) = (0_usize, 0_usize);
    for (name, p) in &principals {
        let mut old = QueryBuilder::<Postgres>::new("SELECT s.n FROM unnest(");
        old.push_bind(subjects.clone());
        old.push("::uuid[]) WITH ORDINALITY AS s(sid, n) WHERE ");
        sql::push_readable(&mut old, p, "s.sid").unwrap();
        let by_exists: BTreeSet<i64> = old
            .build_query_scalar::<i64>()
            .fetch_all(admin)
            .await
            .unwrap()
            .into_iter()
            .collect();

        let mut new = QueryBuilder::<Postgres>::new("SELECT s.n FROM unnest(");
        new.push_bind(subjects.clone());
        new.push("::uuid[]) WITH ORDINALITY AS s(sid, n)");
        sql::push_readable_join(&mut new, "s.sid", "e").unwrap();
        new.push(" WHERE ");
        sql::push_readable_on(&mut new, p, "e").unwrap();
        let by_join: BTreeSet<i64> = new
            .build_query_scalar::<i64>()
            .fetch_all(admin)
            .await
            .unwrap()
            .into_iter()
            .collect();

        assert_eq!(by_join, by_exists, "{name}");
        hits += by_join.len();
        checks += 1;
    }
    // not vacuous: it both selects and rejects
    assert!(hits > 0 && hits < checks * subjects.len());
}

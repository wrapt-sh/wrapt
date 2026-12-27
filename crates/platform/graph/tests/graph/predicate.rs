//! The SQL visibility predicate of `wrapt-authz` against real `graph.entity` rows: for every
//! shape of principal, the rows it selects are exactly the rows `decide` and `can_see` allow
//! (ADR-0009, plan D14). Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::collections::BTreeSet;

use sqlx::{PgPool, Postgres, QueryBuilder, query};
use support::graph_db;
use uuid::Uuid;
use wrapt_authz::{
    Action, Decision, ModuleTerm, Resource, Visibility, Visible, can_see, decide,
    visibility_predicate,
};
use wrapt_core::id::{GrantId, UserId};
use wrapt_core::principal::{
    AgentScope, DataClass, DataClassSet, LimitedEntity, Principal, PrincipalKind, ResourceLimit,
    Role, SYSTEM_USER_ID, Scope, ScopeSet,
};
use wrapt_core::refs::Ref;
use wrapt_db::fragment;
use wrapt_graph::ResolveState;

const USER: Uuid = Uuid::from_u128(0x0192_0000_0000_7000_8000_0000_0000_0a01);
const GROUP: Uuid = Uuid::from_u128(0x0192_0000_0000_7000_8000_0000_0000_0a02);
const OTHER: Uuid = Uuid::from_u128(0x0192_0000_0000_7000_8000_0000_0000_0a03);

#[derive(Debug, Clone, Copy)]
enum Acl {
    None,
    User,
    Group,
    Other,
}

impl Acl {
    const ALL: [Self; 4] = [Self::None, Self::User, Self::Group, Self::Other];

    fn principals(self) -> Vec<Uuid> {
        match self {
            Self::None => vec![],
            Self::User => vec![USER],
            Self::Group => vec![GROUP],
            Self::Other => vec![OTHER],
        }
    }
}

struct Row {
    id: Uuid,
    module: &'static str,
    visibility: Visibility,
    acl: Acl,
    data_class: Option<DataClass>,
}

impl Row {
    fn acl_principals(&self) -> Vec<Uuid> {
        self.acl.principals()
    }
}

/// Every module x visibility x ACL x data class (none and the five classes), inserted straight
/// into `graph.entity`: the fixture modules are not real module names, so only the graph rows
/// matter here.
async fn insert_rows(admin: &PgPool) -> Vec<Row> {
    let classes: Vec<Option<DataClass>> = std::iter::once(None)
        .chain(DataClass::ALL.iter().copied().map(Some))
        .collect();
    let mut rows = Vec::new();
    for module in ["tasks", "notes"] {
        for visibility in [Visibility::Org, Visibility::Restricted] {
            for acl in Acl::ALL {
                for data_class in &classes {
                    let row = Row {
                        id: Uuid::now_v7(),
                        module,
                        visibility,
                        acl,
                        data_class: *data_class,
                    };
                    query(
                        "INSERT INTO graph.entity (id, external_key, module, entity_type, title, \
                         visibility, acl_principals, data_class) \
                         VALUES ($1, $2, $3, 'thing', 'Row', $4, $5, $6)",
                    )
                    .bind(row.id)
                    .bind(format!("gx:p{}", rows.len()))
                    .bind(module)
                    .bind(visibility.as_str())
                    .bind(row.acl_principals())
                    .bind(data_class.map(DataClass::as_str))
                    .execute(admin)
                    .await
                    .unwrap();
                    rows.push(row);
                }
            }
        }
    }
    rows
}

fn scopes(list: &[&str]) -> ScopeSet {
    list.iter().map(|s| s.parse::<Scope>().unwrap()).collect()
}

/// Every shape of principal the plan names, plus the system principal.
fn principals(rows: &[Row]) -> Vec<(String, Principal)> {
    let class_sets: [(&str, DataClassSet); 3] = [
        ("no classes", DataClassSet::new()),
        ("one class", [DataClass::Revenue].into_iter().collect()),
        ("all classes", DataClassSet::ALL),
    ];
    let scope_sets: [(&str, Option<ScopeSet>); 6] = [
        ("no scopes", None),
        ("empty scopes", Some(scopes(&[]))),
        ("tasks:read", Some(scopes(&["tasks:read"]))),
        ("notes:read", Some(scopes(&["notes:read"]))),
        (
            "tasks+notes+dc:revenue",
            Some(scopes(&["tasks:read", "notes:read", "dc:revenue"])),
        ),
        ("dc:crm.pii only", Some(scopes(&["dc:crm.pii"]))),
    ];
    let mut out = Vec::new();
    for role in [Role::Admin, Role::Member, Role::Guest] {
        for with_group in [false, true] {
            for (class_name, classes) in &class_sets {
                for kind in [
                    PrincipalKind::Session,
                    PrincipalKind::Pat,
                    PrincipalKind::Agent,
                ] {
                    for (scope_name, scope_set) in &scope_sets {
                        // a browser session has no scopes
                        if kind == PrincipalKind::Session && scope_set.is_some() {
                            continue;
                        }
                        let mut p = Principal::new(UserId::from_uuid(USER), role, kind)
                            .with_data_classes(*classes);
                        if with_group {
                            p = p.with_groups([GROUP]);
                        }
                        if let Some(s) = scope_set {
                            p = p.with_scopes(s.clone());
                        }
                        out.push((
                            format!(
                                "{role:?} {kind:?} group={with_group} {class_name} {scope_name}"
                            ),
                            p,
                        ));
                    }
                }
            }
        }
    }
    // an agent identified by its agent details rather than its kind, holding `secrets`
    let agent = Principal::new(
        UserId::from_uuid(USER),
        Role::Member,
        PrincipalKind::Session,
    )
    .with_groups([GROUP])
    .with_data_classes(DataClassSet::ALL)
    .with_agent(AgentScope::new(
        GrantId::new(),
        "TH-1".parse::<Ref>().unwrap(),
        "2026-10-24T10:00:00Z".parse().unwrap(),
    ));
    out.push(("Member agent details, all classes".to_owned(), agent));
    out.extend(limited_agents(rows));
    out.push(("system".to_owned(), Principal::system()));
    out
}

/// Agents with a `resource_limit` over real rows: tasks only, tasks and notes, and a limit that
/// lists no real row. Their scopes are wide, so that only the limit narrows what they see.
fn limited_agents(rows: &[Row]) -> Vec<(String, Principal)> {
    let listed = |module: &str, every: usize| -> Vec<LimitedEntity> {
        rows.iter()
            .filter(|r| r.module == module)
            .enumerate()
            .filter(|(i, _)| i % every == 0)
            .map(|(i, r)| LimitedEntity {
                module: module.to_owned(),
                id: r.id,
                reference: format!("T-{}", i + 1).parse().unwrap(),
            })
            .collect()
    };
    let limits: Vec<(&str, ResourceLimit)> = vec![
        ("tasks/5", ResourceLimit::new(listed("tasks", 5))),
        (
            "tasks/7+notes/3",
            ResourceLimit::new(listed("tasks", 7).into_iter().chain(listed("notes", 3))),
        ),
        (
            "nothing real",
            ResourceLimit::new([LimitedEntity {
                module: "notes".to_owned(),
                id: Uuid::from_u128(0xdead),
                reference: "N-1".parse().unwrap(),
            }]),
        ),
    ];
    let mut out = Vec::new();
    for role in [Role::Admin, Role::Member, Role::Guest] {
        for (scope_name, scope_list) in [
            (
                "tasks+notes+dc",
                &["tasks:read", "notes:read", "dc:revenue"][..],
            ),
            ("tasks only", &["tasks:read"][..]),
        ] {
            for (limit_name, limit) in &limits {
                let p = Principal::new(UserId::from_uuid(USER), role, PrincipalKind::Agent)
                    .with_groups([GROUP])
                    .with_data_classes(DataClassSet::ALL)
                    .with_scopes(scopes(scope_list))
                    .with_agent(
                        AgentScope::new(
                            GrantId::new(),
                            "TH-1".parse::<Ref>().unwrap(),
                            "2026-10-24T10:00:00Z".parse().unwrap(),
                        )
                        .with_resource_limit(limit.clone()),
                    );
                out.push((
                    format!("{role:?} limited agent {limit_name} {scope_name}"),
                    p,
                ));
            }
        }
    }
    out
}

async fn selected(admin: &PgPool, p: &Principal, level: Visible) -> BTreeSet<Uuid> {
    let predicate = visibility_predicate(p, "e", level, ModuleTerm::Column("module")).unwrap();
    let mut qb = QueryBuilder::<Postgres>::new("SELECT e.id FROM graph.entity e WHERE ");
    fragment::push(&mut qb, &predicate);
    qb.build_query_scalar::<Uuid>()
        .fetch_all(admin)
        .await
        .unwrap()
        .into_iter()
        .collect()
}

#[tokio::test]
async fn the_sql_predicate_selects_exactly_what_decide_and_can_see_allow() {
    let g = graph_db().await;
    let admin = g.test.admin();
    let rows = insert_rows(admin).await;
    assert_eq!(rows.len(), 2 * 2 * 4 * 6);

    let (mut content_hits, mut existence_hits, mut checks) = (0_usize, 0_usize, 0_usize);
    let all = principals(&rows);
    assert!(all.len() > 200, "{}", all.len());
    for (name, p) in &all {
        let mut expected_content = BTreeSet::new();
        let mut expected_existence = BTreeSet::new();
        for r in &rows {
            let acl = r.acl_principals();
            let res = Resource {
                id: r.id,
                module: r.module,
                visibility: r.visibility,
                acl_principals: &acl,
                data_class: r.data_class,
            };
            if decide(p, Action::Read, &res) == Decision::Allow {
                expected_content.insert(r.id);
            }
            if can_see(p, &res, Visible::Existence) {
                expected_existence.insert(r.id);
            }
        }
        assert_eq!(
            selected(admin, p, Visible::Content).await,
            expected_content,
            "content: {name}"
        );
        assert_eq!(
            selected(admin, p, Visible::Existence).await,
            expected_existence,
            "existence: {name}"
        );
        content_hits += expected_content.len();
        existence_hits += expected_existence.len();
        checks += 1;
        // content is never wider than existence
        assert!(expected_content.is_subset(&expected_existence), "{name}");
    }
    // the matrix is not vacuous: the predicate both selects and rejects
    assert!(content_hits > 0 && content_hits < checks * rows.len());
    assert!(existence_hits > content_hits && existence_hits < checks * rows.len());
    assert!(all.iter().any(|(_, p)| p.user_id == SYSTEM_USER_ID));
}

#[tokio::test]
async fn resolve_hides_a_module_the_token_has_no_scope_for() {
    let g = graph_db().await;
    let admin = g.test.admin();
    for (key, module) in [("gx:scoped_notes", "notes"), ("gx:scoped_tasks", "tasks")] {
        query(
            "INSERT INTO graph.entity (id, external_key, module, entity_type, title, visibility) \
             VALUES ($1, $2, $3, 'thing', 'Row', 'org')",
        )
        .bind(Uuid::now_v7())
        .bind(key)
        .bind(module)
        .execute(admin)
        .await
        .unwrap();
    }
    let pat = |list: &[&str]| {
        Principal::new(UserId::from_uuid(USER), Role::Member, PrincipalKind::Pat)
            .with_scopes(scopes(list))
    };
    let state = |p: Principal, key: &'static str| {
        let g = &g;
        async move {
            let mut tx = support::widgets_tx(g, "alice").await;
            let out = g
                .graph
                .resolve(&mut tx, &p, &[key.parse::<Ref>().unwrap()])
                .await
                .unwrap();
            tx.rollback().await.unwrap();
            out[0].state
        }
    };
    // the row exists and is org-visible, but the token reaches only `tasks`
    assert_eq!(
        state(pat(&["tasks:read"]), "gx:scoped_notes").await,
        ResolveState::Unavailable
    );
    assert_eq!(
        state(pat(&["tasks:read"]), "gx:scoped_tasks").await,
        ResolveState::Active
    );
    assert_eq!(
        state(pat(&["notes:read"]), "gx:scoped_notes").await,
        ResolveState::Active
    );
    // a session (no scopes) reads both
    let session = Principal::new(
        UserId::from_uuid(USER),
        Role::Member,
        PrincipalKind::Session,
    );
    assert_eq!(
        state(session, "gx:scoped_notes").await,
        ResolveState::Active
    );
}

#[tokio::test]
async fn include_inactive_needs_what_require_admin_accepts() {
    use wrapt_graph::{GraphError, LinkDirection, LinksQuery};
    let g = graph_db().await;
    let target = Uuid::now_v7();
    query(
        "INSERT INTO graph.entity (id, external_key, module, entity_type, title, visibility) \
         VALUES ($1, 'gx:inactive_target', 'tasks', 'thing', 'Row', 'org')",
    )
    .bind(target)
    .execute(g.test.admin())
    .await
    .unwrap();
    let admin_session =
        Principal::new(UserId::from_uuid(USER), Role::Admin, PrincipalKind::Session);
    let cases = [
        ("admin session", admin_session.clone(), true),
        ("system", Principal::system(), true),
        (
            "admin PAT with harness:admin",
            admin_session
                .clone()
                .with_scopes(scopes(&["harness:admin", "tasks:read"])),
            true,
        ),
        (
            "admin PAT without harness:admin",
            admin_session.clone().with_scopes(scopes(&["tasks:read"])),
            false,
        ),
        (
            "admin agent",
            Principal::new(UserId::from_uuid(USER), Role::Admin, PrincipalKind::Agent),
            false,
        ),
        (
            "member session",
            Principal::new(
                UserId::from_uuid(USER),
                Role::Member,
                PrincipalKind::Session,
            ),
            false,
        ),
    ];
    for (name, p, allowed) in cases {
        let q = LinksQuery {
            direction: LinkDirection::Both,
            include_inactive: true,
            ..LinksQuery::default()
        };
        let mut tx = support::widgets_tx(&g, "alice").await;
        let out = g.graph.links(&mut tx, &p, target, &q).await;
        tx.rollback().await.unwrap();
        match (&out, allowed) {
            (Err(GraphError::Forbidden), false) | (Ok(_), true) => {}
            other => panic!("{name}: {other:?}"),
        }
    }
}

#[tokio::test]
async fn an_unknown_stored_data_class_is_an_internal_error() {
    use wrapt_core::{ErrorCode, HasErrorCode};
    let g = graph_db().await;
    let (id, _) = support::write::widget(&g, "Doc").await;
    query("UPDATE graph.entity SET data_class = 'pii' WHERE id = $1")
        .bind(id)
        .execute(g.test.admin())
        .await
        .unwrap();
    let mut tx = support::widgets_tx(&g, "alice").await;
    let err = g
        .graph
        .update_entity(&mut tx, id, wrapt_graph::EntityMetaPatch::default())
        .await
        .unwrap_err();
    assert!(matches!(err, wrapt_graph::GraphError::Registry(_)), "{err}");
    assert_eq!(err.error_code(), ErrorCode::Internal);
}

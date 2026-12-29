//! The visibility predicate pushed by `fragment::push` selects exactly the rows `decide` and
//! `can_see` allow. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use sqlx::{Postgres, QueryBuilder, query};
use uuid::Uuid;
use wrapt_authz::{
    Action, AgentScope, DataClass, DataClassSet, Decision, LimitedEntity, ModuleTerm, Principal,
    PrincipalKind, Resource, ResourceLimit, Role, ScopeSet, Visibility, Visible, can_see, decide,
    holds_classes, snapshot_predicate, visibility_predicate, visibility_predicate_classes,
    visibility_predicate_multi,
};
use wrapt_core::id::{GrantId, UserId};
use wrapt_db::fragment;
use wrapt_testkit::TestDb;

const MODULES: [&str; 3] = ["tasks", "notes", "widgets"];

struct Row {
    idx: i32,
    id: Uuid,
    module: &'static str,
    visibility: Visibility,
    acl: Vec<Uuid>,
    class: Option<DataClass>,
}

impl Row {
    fn resource(&self) -> Resource<'_> {
        Resource {
            id: self.id,
            module: self.module,
            visibility: self.visibility,
            acl_principals: &self.acl,
            data_class: self.class,
        }
    }
}

fn scope_set(list: &[&str]) -> ScopeSet {
    list.iter().map(|s| s.parse().unwrap()).collect()
}

async fn select(db: &TestDb, p: &Principal, level: Visible, module: ModuleTerm<'_>) -> Vec<i32> {
    let f = visibility_predicate(p, "e", level, module).unwrap();
    let mut qb: QueryBuilder<Postgres> = QueryBuilder::new("select e.idx from fx_rows e where ");
    if let ModuleTerm::Fixed(m) = module {
        qb.push("e.module = ");
        qb.push_bind(m.to_owned());
        qb.push(" and ");
    }
    fragment::push(&mut qb, &f);
    qb.push(" order by e.idx");
    qb.build_query_scalar::<i32>()
        .fetch_all(db.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn the_pushed_predicate_equals_decide_for_every_row_and_principal() {
    let db = TestDb::empty().await.unwrap();
    query("create table fx_rows (idx int primary key, id uuid not null, module text not null, visibility text not null, acl_principals uuid[] not null, data_class text)")
        .execute(db.admin())
        .await
        .unwrap();

    let user = UserId::new();
    let group = Uuid::from_u128(0x77);
    let other = Uuid::from_u128(0x99);
    let mut rows = Vec::new();
    let classes: Vec<Option<DataClass>> = std::iter::once(None)
        .chain(DataClass::ALL.iter().copied().map(Some))
        .collect();
    for module in MODULES {
        for visibility in [Visibility::Org, Visibility::Restricted] {
            for acl in [vec![other, user.as_uuid()], vec![group], vec![other]] {
                for class in &classes {
                    rows.push(Row {
                        idx: i32::try_from(rows.len()).unwrap(),
                        id: Uuid::from_u128(0x1000 + rows.len() as u128),
                        module,
                        visibility,
                        acl: acl.clone(),
                        class: *class,
                    });
                }
            }
        }
    }
    assert_eq!(rows.len(), 108);
    for r in &rows {
        query("insert into fx_rows values ($1, $2, $3, $4, $5, $6)")
            .bind(r.idx)
            .bind(r.id)
            .bind(r.module)
            .bind(r.visibility.as_str())
            .bind(&r.acl)
            .bind(r.class.map(|c| c.as_str().to_owned()))
            .execute(db.admin())
            .await
            .unwrap();
    }

    let held_sets: Vec<DataClassSet> = vec![
        DataClassSet::new(),
        [DataClass::Revenue].into_iter().collect(),
        [DataClass::Secrets].into_iter().collect(),
        [DataClass::CrmPii, DataClass::Revenue]
            .into_iter()
            .collect(),
        DataClassSet::ALL,
    ];
    let scopes: Vec<Option<ScopeSet>> = vec![
        None,
        Some(scope_set(&["tasks:read"])),
        Some(scope_set(&["tasks:write", "dc:revenue"])),
        Some(scope_set(&["notes:read"])),
        Some(scope_set(&[
            "notes:read",
            "tasks:admin",
            "dc:revenue",
            "dc:secrets",
        ])),
    ];
    // Resource limits of agents: one module, two modules, and one that lists nothing real.
    let listed = |module: &str, every: u32| -> Vec<LimitedEntity> {
        rows.iter()
            .filter(|r| r.module == module && r.idx.unsigned_abs().is_multiple_of(every))
            .map(|r| LimitedEntity {
                module: module.to_owned(),
                id: r.id,
                reference: format!("T-{}", r.idx + 1).parse().unwrap(),
            })
            .collect()
    };
    let limits: Vec<ResourceLimit> = vec![
        ResourceLimit::new(listed("tasks", 5)),
        ResourceLimit::new(listed("tasks", 7).into_iter().chain(listed("widgets", 3))),
        ResourceLimit::new([LimitedEntity {
            module: "notes".to_owned(),
            id: Uuid::from_u128(0xdead),
            reference: "N-1".parse().unwrap(),
        }]),
    ];
    let mut principals = vec![Principal::system()];
    for role in [Role::Admin, Role::Member, Role::Guest] {
        for (kind, agent) in [
            (PrincipalKind::Session, false),
            (PrincipalKind::Pat, false),
            (PrincipalKind::Agent, false),
            (PrincipalKind::Pat, true),
        ] {
            for groups in [false, true] {
                for held in &held_sets {
                    for sc in &scopes {
                        let mut p = Principal::new(user, role, kind).with_data_classes(*held);
                        if groups {
                            p = p.with_groups([group]);
                        }
                        if let Some(sc) = sc {
                            p = p.with_scopes(sc.clone());
                        }
                        if agent {
                            let scope = AgentScope::new(
                                GrantId::new(),
                                "TH-1".parse().unwrap(),
                                "2026-10-24T10:00:00Z".parse().unwrap(),
                            );
                            for limit in &limits {
                                principals.push(
                                    p.clone().with_agent(
                                        scope.clone().with_resource_limit(limit.clone()),
                                    ),
                                );
                            }
                            p = p.with_agent(scope);
                        }
                        principals.push(p);
                    }
                }
            }
        }
    }
    // A System-kind principal of another user is a plain principal.
    principals.push(
        Principal::new(user, Role::Admin, PrincipalKind::System)
            .with_data_classes(DataClassSet::ALL),
    );

    let mut checks = 0;
    for p in &principals {
        for level in [Visible::Existence, Visible::Content] {
            let want = |r: &Row| match level {
                Visible::Existence => can_see(p, &r.resource(), Visible::Existence),
                Visible::Content => decide(p, Action::Read, &r.resource()) == Decision::Allow,
            };
            let all: Vec<i32> = rows.iter().filter(|r| want(r)).map(|r| r.idx).collect();
            let got = select(&db, p, level, ModuleTerm::Column("module")).await;
            assert_eq!(got, all, "column term, {level:?}, {p:?}");
            for m in MODULES {
                let want_m: Vec<i32> = rows
                    .iter()
                    .filter(|r| r.module == m && want(r))
                    .map(|r| r.idx)
                    .collect();
                let got = select(&db, p, level, ModuleTerm::Fixed(m)).await;
                assert_eq!(got, want_m, "fixed {m}, {level:?}, {p:?}");
                checks += 1;
            }
            checks += 1;
        }
    }
    assert!(checks > 4_000, "{checks}");
    db.close().await.unwrap();
}

/// A row of the search-document shape: the entity it stands for and its set of data classes.
struct Doc {
    idx: i32,
    entity_id: Uuid,
    module: &'static str,
    visibility: Visibility,
    acl: Vec<Uuid>,
    classes: Vec<DataClass>,
}

async fn select_docs(db: &TestDb, p: &Principal, module: ModuleTerm<'_>) -> Vec<i32> {
    let f = visibility_predicate_multi(p, "d", "entity_id", module).unwrap();
    let mut qb: QueryBuilder<Postgres> = QueryBuilder::new("select d.idx from fx_docs d where ");
    if let ModuleTerm::Fixed(m) = module {
        qb.push("d.module = ");
        qb.push_bind(m.to_owned());
        qb.push(" and ");
    }
    fragment::push(&mut qb, &f);
    qb.push(" order by d.idx");
    qb.build_query_scalar::<i32>()
        .fetch_all(db.admin())
        .await
        .unwrap()
}

/// ADR-0011 D4: for a document with at most one class the multi predicate selects the rows
/// `visibility_predicate` (Content) selects on `data_class`; for several classes it selects the
/// rows whose every class the principal holds.
#[tokio::test]
async fn the_multi_predicate_equals_the_single_class_predicate_and_the_class_subset_rule() {
    let db = TestDb::empty().await.unwrap();
    query("create table fx_docs (idx int primary key, id uuid not null, entity_id uuid not null, module text not null, visibility text not null, acl_principals uuid[] not null, data_classes text[] not null, data_class text)")
        .execute(db.admin())
        .await
        .unwrap();

    let user = UserId::new();
    let group = Uuid::from_u128(0x77);
    let other = Uuid::from_u128(0x99);
    // Class sets: none, each single class, and pairs including two that mix a held and a
    // never-held class.
    let mut class_sets: Vec<Vec<DataClass>> = vec![Vec::new()];
    class_sets.extend(DataClass::ALL.iter().map(|c| vec![*c]));
    class_sets.push(vec![DataClass::CrmPii, DataClass::Revenue]);
    class_sets.push(vec![DataClass::Revenue, DataClass::Secrets]);
    let mut docs = Vec::new();
    for module in MODULES {
        for visibility in [Visibility::Org, Visibility::Restricted] {
            for acl in [vec![other, user.as_uuid()], vec![group], vec![other]] {
                for classes in &class_sets {
                    docs.push(Doc {
                        idx: i32::try_from(docs.len()).unwrap(),
                        entity_id: Uuid::from_u128(0x2000 + docs.len() as u128),
                        module,
                        visibility,
                        acl: acl.clone(),
                        classes: classes.clone(),
                    });
                }
            }
        }
    }
    for d in &docs {
        let names: Vec<String> = d.classes.iter().map(|c| c.as_str().to_owned()).collect();
        query("insert into fx_docs values ($1, $2, $2, $3, $4, $5, $6, $7)")
            .bind(d.idx)
            .bind(d.entity_id)
            .bind(d.module)
            .bind(d.visibility.as_str())
            .bind(&d.acl)
            .bind(&names)
            .bind(names.first().cloned())
            .execute(db.admin())
            .await
            .unwrap();
    }

    let held_sets: Vec<DataClassSet> = vec![
        DataClassSet::new(),
        [DataClass::CrmPii].into_iter().collect(),
        DataClassSet::ALL,
    ];
    let scopes: Vec<Option<ScopeSet>> = vec![
        None,
        Some(scope_set(&["tasks:read"])),
        Some(scope_set(&["notes:read", "dc:revenue", "dc:crm.pii"])),
        Some(scope_set(&["crm:write", "dc:revenue"])),
    ];
    let listed = |module: &str, every: u32| -> Vec<LimitedEntity> {
        docs.iter()
            .filter(|d| d.module == module && d.idx.unsigned_abs().is_multiple_of(every))
            .map(|d| LimitedEntity {
                module: module.to_owned(),
                id: d.entity_id,
                reference: format!("T-{}", d.idx + 1).parse().unwrap(),
            })
            .collect()
    };
    let limits: Vec<ResourceLimit> = vec![ResourceLimit::new(
        listed("tasks", 5).into_iter().chain(listed("notes", 3)),
    )];
    let mut principals = vec![Principal::system()];
    for role in [Role::Admin, Role::Member, Role::Guest] {
        for (kind, agent) in [
            (PrincipalKind::Session, false),
            (PrincipalKind::Pat, false),
            (PrincipalKind::Agent, false),
            (PrincipalKind::Pat, true),
        ] {
            for groups in [true] {
                for held in &held_sets {
                    for sc in &scopes {
                        let mut p = Principal::new(user, role, kind).with_data_classes(*held);
                        if groups {
                            p = p.with_groups([group]);
                        }
                        if let Some(sc) = sc {
                            p = p.with_scopes(sc.clone());
                        }
                        if agent {
                            let scope = AgentScope::new(
                                GrantId::new(),
                                "TH-1".parse().unwrap(),
                                "2026-10-24T10:00:00Z".parse().unwrap(),
                            );
                            for limit in &limits {
                                principals.push(
                                    p.clone().with_agent(
                                        scope.clone().with_resource_limit(limit.clone()),
                                    ),
                                );
                            }
                            p = p.with_agent(scope);
                        }
                        principals.push(p);
                    }
                }
            }
        }
    }

    let mut single_checks = 0;
    for p in &principals {
        let held = wrapt_authz::effective_classes(p);
        for term in [ModuleTerm::Column("module")]
            .into_iter()
            .chain([ModuleTerm::Fixed("tasks"), ModuleTerm::Fixed("notes")])
        {
            let multi = select_docs(&db, p, term).await;

            // Documents with at most one class: the same rows as `visibility_predicate`.
            let f = visibility_predicate(p, "d", Visible::Content, term).unwrap();
            let mut qb: QueryBuilder<Postgres> = QueryBuilder::new(
                "select d.idx from fx_docs d where cardinality(d.data_classes) <= 1 and ",
            );
            if let ModuleTerm::Fixed(m) = term {
                qb.push("d.module = ");
                qb.push_bind(m.to_owned());
                qb.push(" and ");
            }
            fragment::push(&mut qb, &f);
            qb.push(" order by d.idx");
            let single: Vec<i32> = qb
                .build_query_scalar::<i32>()
                .fetch_all(db.admin())
                .await
                .unwrap();
            let multi_small: Vec<i32> = multi
                .iter()
                .copied()
                .filter(|i| docs[usize::try_from(*i).unwrap()].classes.len() <= 1)
                .collect();
            assert_eq!(multi_small, single, "{term:?} {p:?}");
            single_checks += 1;

            // Every document: the rows the single-class rule allows for each of its classes at
            // once (and the other rules once), that is `Resource`s checked by `decide`.
            let want: Vec<i32> = docs
                .iter()
                .filter(|d| match term {
                    ModuleTerm::Fixed(m) => d.module == m,
                    ModuleTerm::Column(_) => true,
                    // Not in the term list above (the term of contacts is tested in `wrapt-graph`).
                    ModuleTerm::Sourced { .. } => unreachable!("not in the term list"),
                })
                .filter(|d| {
                    let r = |class| Resource {
                        id: d.entity_id,
                        module: d.module,
                        visibility: d.visibility,
                        acl_principals: &d.acl,
                        data_class: class,
                    };
                    let classes_held = d.classes.iter().all(|c| held.contains(*c));
                    // The non-class rules, taken from the unclassified resource.
                    decide(p, Action::Read, &r(None)) == Decision::Allow && classes_held
                })
                .map(|d| d.idx)
                .collect();
            assert_eq!(multi, want, "subset rule, {term:?} {p:?}");
        }
    }
    assert!(single_checks > 500, "{single_checks}");
    db.close().await.unwrap();
}

/// Multi-class entities: over rows that carry both `data_class` and `data_classes`
/// (`graph.entity`, `events.activity`), `visibility_predicate_classes` at Content equals
/// `can_see(Content)` on the primary class and `holds_classes` on the union, at Existence it equals
/// `can_see(Existence)`, and `snapshot_predicate` equals the principal and class terms alone.
#[tokio::test]
async fn the_classes_predicates_equal_can_see_and_holds_classes_over_the_union() {
    #[allow(non_upper_case_globals)]
    const AnalyticsPii: DataClass = DataClass::AnalyticsPii;
    #[allow(non_upper_case_globals)]
    const CrmPii: DataClass = DataClass::CrmPii;
    #[allow(non_upper_case_globals)]
    const Revenue: DataClass = DataClass::Revenue;
    let db = TestDb::empty().await.unwrap();
    query("create table fx_ent (idx int primary key, id uuid not null, module text not null, visibility text not null, acl_principals uuid[] not null, data_class text, data_classes text[] not null)")
        .execute(db.admin())
        .await
        .unwrap();

    let user = UserId::new();
    let group = Uuid::from_u128(0x77);
    let other = Uuid::from_u128(0x99);
    // (data_class, data_classes): none, one, two, two without the first, and an N-1-shaped row
    // (a primary class with an empty set).
    let shapes: Vec<(Option<DataClass>, Vec<DataClass>)> = vec![
        (None, vec![]),
        (Some(Revenue), vec![Revenue]),
        (Some(Revenue), vec![Revenue, CrmPii]),
        (Some(CrmPii), vec![CrmPii, AnalyticsPii]),
        (Some(Revenue), vec![]),
    ];
    fn resource(e: &Ent) -> Resource<'_> {
        Resource {
            id: e.id,
            module: e.module,
            visibility: e.visibility,
            acl_principals: &e.acl,
            data_class: e.primary,
        }
    }
    struct Ent {
        idx: i32,
        id: Uuid,
        module: &'static str,
        visibility: Visibility,
        acl: Vec<Uuid>,
        primary: Option<DataClass>,
        set: Vec<DataClass>,
    }
    let mut ents: Vec<Ent> = Vec::new();
    for module in MODULES {
        for visibility in [Visibility::Org, Visibility::Restricted] {
            for acl in [vec![other, user.as_uuid()], vec![group], vec![other]] {
                for (primary, set) in &shapes {
                    ents.push(Ent {
                        idx: i32::try_from(ents.len()).unwrap(),
                        id: Uuid::from_u128(0x3000 + ents.len() as u128),
                        module,
                        visibility,
                        acl: acl.clone(),
                        primary: *primary,
                        set: set.clone(),
                    });
                }
            }
        }
    }
    for e in &ents {
        let names: Vec<String> = e.set.iter().map(|c| c.as_str().to_owned()).collect();
        query("insert into fx_ent values ($1, $2, $3, $4, $5, $6, $7)")
            .bind(e.idx)
            .bind(e.id)
            .bind(e.module)
            .bind(e.visibility.as_str())
            .bind(&e.acl)
            .bind(e.primary.map(|c| c.as_str().to_owned()))
            .bind(&names)
            .execute(db.admin())
            .await
            .unwrap();
    }
    let union = |e: &Ent| -> DataClassSet { e.set.iter().copied().chain(e.primary).collect() };

    let held_sets: Vec<DataClassSet> = vec![
        DataClassSet::new(),
        [Revenue].into_iter().collect(),
        [CrmPii].into_iter().collect(),
        [Revenue, CrmPii].into_iter().collect(),
        DataClassSet::ALL,
    ];
    let scopes: Vec<Option<ScopeSet>> = vec![
        None,
        Some(scope_set(&["tasks:read"])),
        Some(scope_set(&["notes:read", "dc:revenue", "dc:crm.pii"])),
        Some(scope_set(&["tasks:write", "notes:read", "dc:revenue"])),
    ];
    let limit = ResourceLimit::new(
        ents.iter()
            .filter(|e| e.idx % 4 == 0)
            .map(|e| LimitedEntity {
                module: e.module.to_owned(),
                id: e.id,
                reference: format!("T-{}", e.idx + 1).parse().unwrap(),
            }),
    );
    let mut principals = vec![Principal::system()];
    for role in [Role::Admin, Role::Member, Role::Guest] {
        for kind in [
            PrincipalKind::Session,
            PrincipalKind::Pat,
            PrincipalKind::Agent,
        ] {
            for held in &held_sets {
                for sc in &scopes {
                    let mut p = Principal::new(user, role, kind)
                        .with_data_classes(*held)
                        .with_groups([group]);
                    if let Some(sc) = sc {
                        p = p.with_scopes(sc.clone());
                    }
                    if kind == PrincipalKind::Agent {
                        let scope = AgentScope::new(
                            GrantId::new(),
                            "TH-1".parse().unwrap(),
                            "2026-10-24T10:00:00Z".parse().unwrap(),
                        );
                        principals.push(
                            p.clone()
                                .with_agent(scope.clone().with_resource_limit(limit.clone())),
                        );
                        p = p.with_agent(scope);
                    }
                    principals.push(p);
                }
            }
        }
    }

    let run = |f: wrapt_authz::SqlFragment| {
        let db = &db;
        async move {
            let mut qb: QueryBuilder<Postgres> =
                QueryBuilder::new("select e.idx from fx_ent e where ");
            fragment::push(&mut qb, &f);
            qb.push(" order by e.idx");
            qb.build_query_scalar::<i32>()
                .fetch_all(db.admin())
                .await
                .unwrap()
        }
    };

    let mut checks = 0;
    for p in &principals {
        for level in [Visible::Existence, Visible::Content] {
            let want: Vec<i32> = ents
                .iter()
                .filter(|e| {
                    can_see(p, &resource(e), level)
                        && (level == Visible::Existence || holds_classes(p, union(e)))
                })
                .map(|e| e.idx)
                .collect();
            let got =
                run(
                    visibility_predicate_classes(p, "e", level, ModuleTerm::Column("module"))
                        .unwrap(),
                )
                .await;
            assert_eq!(got, want, "{level:?} {p:?}");
            checks += 1;
        }
        // The snapshot predicate: the principal and class terms alone (no module, no limit).
        let held = wrapt_authz::effective_classes(p);
        let want: Vec<i32> = ents
            .iter()
            .filter(|e| {
                wrapt_authz::is_system(p)
                    || (((e.visibility == Visibility::Org && p.role != Role::Guest)
                        || e.acl.iter().any(|a| p.principal_ids.contains(a)))
                        && e.primary.is_none_or(|c| held.contains(c))
                        && holds_classes(p, union(e)))
            })
            .map(|e| e.idx)
            .collect();
        let got = run(snapshot_predicate(p, "e").unwrap()).await;
        assert_eq!(got, want, "snapshot {p:?}");
        checks += 1;
    }
    assert!(checks > 600, "{checks}");
    db.close().await.unwrap();
}

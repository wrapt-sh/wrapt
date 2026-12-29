//! The crm/directory group of DR5a (ADR-0126 section 9) against a real database: for every
//! shape of scoped, limited and project-narrowed principal, the rows the SQL predicate selects
//! are exactly the rows the Rust decision allows, for graph rows of module `crm` and
//! `directory` (the shape of a database before and after the move of `P` and `C`), whatever
//! the openers of the contact say and whichever plugins are off. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::collections::BTreeSet;

use sqlx::{PgPool, Postgres, QueryBuilder, query};
use support::graph_db;
use uuid::Uuid;
use wrapt_authz::{
    Action, ModuleTerm, ProjectDecision, ProjectFacts, ProjectScope, ProjectTerm, Resource,
    Visibility, Visible, can_see, contact_visible, decide_in_project, project_visible,
    visibility_predicate_in_project,
};
use wrapt_core::id::{GrantId, UserId};
use wrapt_core::principal::{
    AgentScope, DataClass, DataClassSet, LimitedEntity, ModuleOff, Opener, Principal,
    PrincipalKind, ProjectSet, ResourceLimit, Role, Scope, ScopeSet,
};
use wrapt_core::refs::Ref;
use wrapt_db::fragment;

const A: Uuid = Uuid::from_u128(0x0192_0000_0000_7000_8000_0000_0000_0a01);
const B: Uuid = Uuid::from_u128(0x0192_0000_0000_7000_8000_0000_0000_0b01);

struct Row {
    id: Uuid,
    module: &'static str,
    project: Uuid,
    openers: Option<Vec<&'static str>>,
}

impl Row {
    fn openers(&self) -> Option<Vec<Opener>> {
        self.openers
            .as_ref()
            .map(|list| list.iter().map(|o| Opener::from(*o)).collect())
    }
}

/// The contacts of the access table: known to the CRM, to Web, to both (Web with a class of its
/// own, and without one), to nobody any more, to Analytics as one plugin, and not told yet.
fn contacts() -> Vec<Option<Vec<&'static str>>> {
    vec![
        Some(vec!["crm/crm/"]),
        Some(vec!["web-analytics/web/analytics.pii"]),
        Some(vec!["crm/crm/", "web-analytics/web/analytics.pii"]),
        Some(vec!["crm/crm/crm.pii", "web-analytics/web/crm.pii"]),
        Some(vec!["//crm.pii"]),
        Some(vec![
            "analytics/product/analytics.pii",
            "analytics/web/analytics.pii",
        ]),
        Some(vec![]),
        None,
    ]
}

fn scopes(list: &[&str]) -> ScopeSet {
    list.iter().map(|s| s.parse::<Scope>().unwrap()).collect()
}

fn limit_of(module: &str, row: &Row) -> ResourceLimit {
    ResourceLimit::new([LimitedEntity {
        module: module.to_owned(),
        id: row.id,
        reference: "P-1".parse().unwrap(),
    }])
}

/// Every scope set x project set x modules-off x limit the rule distinguishes.
fn principals(rows: &[Row]) -> Vec<(String, Principal)> {
    let scope_sets: [(&str, Option<ScopeSet>); 8] = [
        ("unscoped", None),
        ("crm:read", Some(scopes(&["crm:read"]))),
        ("crm:write", Some(scopes(&["crm:write"]))),
        ("directory:read", Some(scopes(&["directory:read"]))),
        ("directory:write", Some(scopes(&["directory:write"]))),
        ("web:read", Some(scopes(&["web:read"]))),
        ("tasks:read", Some(scopes(&["tasks:read"]))),
        (
            "crm+directory+web",
            Some(scopes(&["crm:read", "directory:read", "web:read"])),
        ),
    ];
    let project_sets = [
        ("isolation off", ProjectSet::Unscoped),
        ("in A", ProjectSet::list([A])),
        ("in A and B", ProjectSet::list([A, B])),
        ("all", ProjectSet::All),
    ];
    let offs: [(&str, &[&str]); 5] = [
        ("none off", &[]),
        ("crm off in A", &["crm"]),
        ("directory off in A", &["directory"]),
        ("tasks off in A", &["tasks"]),
        ("both off in A", &["crm", "directory"]),
    ];
    let crm_row = rows.iter().find(|r| r.module == "crm").unwrap();
    let dir_row = rows.iter().find(|r| r.module == "directory").unwrap();
    let limits: Vec<(&str, Option<ResourceLimit>)> = vec![
        ("no limit", None),
        ("limit crm entry", Some(limit_of("crm", crm_row))),
        (
            "limit directory entry",
            Some(limit_of("directory", dir_row)),
        ),
    ];
    let mut out = Vec::new();
    for (sn, scope_set) in &scope_sets {
        for (pn, projects) in &project_sets {
            for (on, off) in &offs {
                for (ln, limit) in &limits {
                    if matches!(projects, ProjectSet::Unscoped) && *on != "none off" {
                        continue;
                    }
                    let kind = if limit.is_some() {
                        PrincipalKind::Agent
                    } else if scope_set.is_some() {
                        PrincipalKind::Pat
                    } else {
                        PrincipalKind::Session
                    };
                    let mut p = Principal::new(UserId::new(), Role::Member, kind)
                        .with_projects(projects.clone())
                        .with_modules_off(off.iter().map(|m| ModuleOff {
                            module: (*m).to_owned(),
                            project: A,
                        }));
                    if let Some(s) = scope_set {
                        p = p.with_scopes(s.clone());
                    }
                    if let Some(l) = limit {
                        p = p.with_agent(
                            AgentScope::new(
                                GrantId::new(),
                                "TH-1".parse::<Ref>().unwrap(),
                                "2026-12-07T10:00:00Z".parse().unwrap(),
                            )
                            .with_resource_limit(l.clone()),
                        );
                    }
                    out.push((format!("{sn} / {pn} / {on} / {ln}"), p));
                }
            }
        }
    }
    out
}

async fn insert_rows(admin: &PgPool) -> Vec<Row> {
    for (id, slug) in [(A, "halcyon"), (B, "borealis")] {
        query("INSERT INTO projects.project (id, slug, name) VALUES ($1, $2, $2)")
            .bind(id)
            .bind(slug)
            .execute(admin)
            .await
            .unwrap();
    }
    query(
        "CREATE TABLE public.dg_probe (id uuid PRIMARY KEY, visibility text NOT NULL, \
         acl_principals uuid[] NOT NULL, data_class text, project_id uuid NOT NULL)",
    )
    .execute(admin)
    .await
    .unwrap();
    let mut rows = Vec::new();
    for module in ["crm", "directory", "tasks"] {
        for project in [A, B] {
            for openers in contacts() {
                if module != "directory" && openers.is_some() {
                    continue;
                }
                let row = Row {
                    id: Uuid::now_v7(),
                    module: match module {
                        "crm" => "crm",
                        "directory" => "directory",
                        _ => "tasks",
                    },
                    project,
                    openers,
                };
                query(
                    "INSERT INTO graph.entity (id, external_key, module, entity_type, title, \
                     visibility, acl_principals, project_id, openers) \
                     VALUES ($1, $2, $3, 'thing', 'Row', 'org', '{}', $4, $5)",
                )
                .bind(row.id)
                .bind(format!("gx:d{}", rows.len()))
                .bind(module)
                .bind(project)
                .bind(
                    row.openers
                        .as_ref()
                        .map(|v| v.iter().map(|o| (*o).to_owned()).collect::<Vec<_>>()),
                )
                .execute(admin)
                .await
                .unwrap();
                if module == "directory" {
                    query(
                        "INSERT INTO public.dg_probe (id, visibility, acl_principals, project_id) \
                         VALUES ($1, 'org', '{}', $2)",
                    )
                    .bind(row.id)
                    .bind(project)
                    .execute(admin)
                    .await
                    .unwrap();
                }
                rows.push(row);
            }
        }
    }
    rows
}

async fn selected(
    admin: &PgPool,
    p: &Principal,
    table: &str,
    level: Visible,
    module: ModuleTerm<'_>,
    project: ProjectTerm<'_>,
) -> BTreeSet<Uuid> {
    let f = visibility_predicate_in_project(p, "e", level, module, project).unwrap();
    let mut qb = QueryBuilder::<Postgres>::new(format!("SELECT e.id FROM {table} e WHERE "));
    fragment::push(&mut qb, &f);
    qb.build_query_scalar::<Uuid>()
        .fetch_all(admin)
        .await
        .unwrap()
        .into_iter()
        .collect()
}

#[tokio::test]
async fn the_sql_group_terms_select_exactly_what_the_rust_decisions_allow() {
    let g = graph_db().await;
    let admin = g.test.admin();
    let rows = insert_rows(admin).await;
    let all = principals(&rows);
    assert!(all.len() > 300, "{}", all.len());
    let (mut hits, mut checks) = (0_usize, 0_usize);
    for (name, p) in &all {
        // graph.entity: one table of several modules, project-narrowed
        let expected: BTreeSet<Uuid> = rows
            .iter()
            .filter(|r| {
                let res = Resource {
                    id: r.id,
                    module: r.module,
                    visibility: Visibility::Org,
                    acl_principals: &[],
                    data_class: None,
                };
                decide_in_project(p, Action::Read, &res, &ProjectFacts::in_project(r.project))
                    == ProjectDecision::Allow
            })
            .map(|r| r.id)
            .collect();
        let got = selected(
            admin,
            p,
            "graph.entity",
            Visible::Content,
            ModuleTerm::Column("module"),
            ProjectTerm::mixed("project_id", &[]),
        )
        .await;
        assert_eq!(got, expected, "graph.entity: {name}");
        hits += got.len();
        checks += 1;

        // the Directory's own table, selected by the module and by the sources
        let dir_rows: Vec<&Row> = rows.iter().filter(|r| r.module == "directory").collect();
        let expected_fixed: BTreeSet<Uuid> = dir_rows
            .iter()
            .filter(|r| {
                let res = Resource {
                    id: r.id,
                    module: "directory",
                    visibility: Visibility::Org,
                    acl_principals: &[],
                    data_class: None,
                };
                decide_in_project(p, Action::Read, &res, &ProjectFacts::in_project(r.project))
                    == ProjectDecision::Allow
            })
            .map(|r| r.id)
            .collect();
        let got_fixed = selected(
            admin,
            p,
            "public.dg_probe",
            Visible::Content,
            ModuleTerm::Fixed("directory"),
            ProjectTerm::own("project_id", ProjectScope::PerProject),
        )
        .await;
        assert_eq!(got_fixed, expected_fixed, "fixed directory: {name}");
    }
    assert!(hits > 0 && hits < checks * rows.len());
}

/// The states of the plugins a contact's openers name, the classes of the reader and the kind of
/// the principal, on top of [`principals`].
fn readers(rows: &[Row]) -> Vec<(String, Principal)> {
    let offs: [(&str, Option<&[&str]>); 6] = [
        ("not known", None),
        ("all enabled", Some(&[])),
        ("crm disabled", Some(&["crm"])),
        ("web disabled", Some(&["web-analytics"])),
        ("analytics disabled", Some(&["analytics"])),
        (
            "both disabled",
            Some(&["crm", "web-analytics", "analytics"]),
        ),
    ];
    let classes: [(&str, &[DataClass]); 3] = [
        ("no class", &[]),
        ("analytics.pii", &[DataClass::AnalyticsPii]),
        (
            "both classes",
            &[DataClass::AnalyticsPii, DataClass::CrmPii],
        ),
    ];
    let mut out = Vec::new();
    for (name, p) in principals(rows) {
        for (on, off) in &offs {
            for (cn, held) in &classes {
                let held: DataClassSet = held.iter().copied().collect();
                let mut p = p.clone().with_data_classes(held);
                if let Some(scopes) = &p.scopes {
                    let with_classes: ScopeSet = scopes
                        .iter()
                        .copied()
                        .chain(held.iter().map(Scope::DataClass))
                        .collect();
                    p.scopes = Some(with_classes);
                } else if p.kind == PrincipalKind::Session {
                    // the unscoped session is an administrator: the contact without a source
                    p.role = Role::Admin;
                }
                if let Some(off) = off {
                    p = p.with_sources_off(off.iter().map(|s| (*s).to_owned()));
                }
                // one module switch that only an opener understands
                if name.contains("tasks off") {
                    p = p.with_modules_off([ModuleOff {
                        module: "web".to_owned(),
                        project: A,
                    }]);
                }
                out.push((format!("{name} / {on} / {cn}"), p));
            }
        }
    }
    out
}

#[tokio::test]
async fn the_openers_select_exactly_what_the_rust_decisions_allow() {
    let g = graph_db().await;
    let admin = g.test.admin();
    let rows = insert_rows(admin).await;
    let all = readers(&rows);
    assert!(all.len() > 300, "{}", all.len());
    let sourced = ModuleTerm::Sourced {
        module: "module",
        openers: "openers",
    };
    let mut by_openers = 0_usize;
    for (name, p) in &all {
        for level in [Visible::Existence, Visible::Content] {
            let expected: BTreeSet<Uuid> = rows
                .iter()
                .filter(|r| {
                    let res = Resource {
                        id: r.id,
                        module: r.module,
                        visibility: Visibility::Org,
                        acl_principals: &[],
                        data_class: None,
                    };
                    let facts = ProjectFacts::in_project(r.project);
                    if r.module == "directory" {
                        contact_visible(p, &res, r.openers().as_deref(), &facts, level)
                    } else {
                        can_see(p, &res, level) && project_visible(p, r.module, &facts)
                    }
                })
                .map(|r| r.id)
                .collect();
            let project = ProjectTerm::mixed("project_id", &[]);
            let got = selected(admin, p, "graph.entity", level, sourced, project).await;
            assert_eq!(got, expected, "{name} {level:?}");
            by_openers += rows
                .iter()
                .filter(|r| r.openers.is_some() && got.contains(&r.id))
                .count();
            if p.sources_off.is_none() {
                // the openers of a contact do not count while they are not known
                let old = selected(
                    admin,
                    p,
                    "graph.entity",
                    level,
                    ModuleTerm::Column("module"),
                    project,
                )
                .await;
                assert_eq!(got, old, "{name} {level:?}");
            }
        }
    }
    assert!(by_openers > 1000, "{by_openers}");
}

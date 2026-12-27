//! The crm/directory group of DR5a (ADR-0126 section 9) against a real database: for every
//! shape of scoped, limited and project-narrowed principal, the rows the SQL predicate selects
//! are exactly the rows the Rust decision allows, for graph rows of module `crm` and
//! `directory` (the shape of a database before and after the move of `P` and `C`) and for a
//! table that carries `sources`. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::collections::BTreeSet;

use sqlx::{PgPool, Postgres, QueryBuilder, query};
use support::graph_db;
use uuid::Uuid;
use wrapt_authz::{
    Action, ModuleTerm, ProjectDecision, ProjectFacts, ProjectScope, ProjectTerm, Resource,
    Visibility, Visible, decide_in_project, project_visible, sources_readable,
    visibility_predicate_in_project,
};
use wrapt_core::id::{GrantId, UserId};
use wrapt_core::principal::{
    AgentScope, LimitedEntity, ModuleOff, Principal, PrincipalKind, ProjectSet, ResourceLimit,
    Role, Scope, ScopeSet,
};
use wrapt_core::refs::Ref;
use wrapt_db::fragment;

const A: Uuid = Uuid::from_u128(0x0192_0000_0000_7000_8000_0000_0000_0a01);
const B: Uuid = Uuid::from_u128(0x0192_0000_0000_7000_8000_0000_0000_0b01);

struct Row {
    id: Uuid,
    module: &'static str,
    project: Uuid,
    sources: Vec<&'static str>,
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
         acl_principals uuid[] NOT NULL, data_class text, project_id uuid NOT NULL, \
         sources text[] NOT NULL)",
    )
    .execute(admin)
    .await
    .unwrap();
    let mut rows = Vec::new();
    for module in ["crm", "directory", "tasks"] {
        for project in [A, B] {
            for sources in [vec!["crm"], vec!["web"], vec!["crm", "campaigns"]] {
                let row = Row {
                    id: Uuid::now_v7(),
                    module: match module {
                        "crm" => "crm",
                        "directory" => "directory",
                        _ => "tasks",
                    },
                    project,
                    sources,
                };
                query(
                    "INSERT INTO graph.entity (id, external_key, module, entity_type, title, \
                     visibility, acl_principals, project_id) \
                     VALUES ($1, $2, $3, 'thing', 'Row', 'org', '{}', $4)",
                )
                .bind(row.id)
                .bind(format!("gx:d{}", rows.len()))
                .bind(module)
                .bind(project)
                .execute(admin)
                .await
                .unwrap();
                if module == "directory" {
                    query(
                        "INSERT INTO public.dg_probe (id, visibility, acl_principals, \
                         project_id, sources) VALUES ($1, 'org', '{}', $2, $3)",
                    )
                    .bind(row.id)
                    .bind(project)
                    .bind(
                        row.sources
                            .iter()
                            .map(|s| (*s).to_owned())
                            .collect::<Vec<_>>(),
                    )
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
    module: ModuleTerm<'_>,
    project: ProjectTerm<'_>,
) -> BTreeSet<Uuid> {
    let f = visibility_predicate_in_project(p, "e", Visible::Content, module, project).unwrap();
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
            ModuleTerm::Fixed("directory"),
            ProjectTerm::own("project_id", ProjectScope::PerProject),
        )
        .await;
        assert_eq!(got_fixed, expected_fixed, "fixed directory: {name}");

        let expected_sources: BTreeSet<Uuid> = dir_rows
            .iter()
            .filter(|r| {
                let sources: Vec<String> = r.sources.iter().map(|s| (*s).to_owned()).collect();
                let limit_ok = p
                    .agent
                    .as_ref()
                    .and_then(|a| a.resource_limit.as_ref())
                    .is_none_or(|l| l.allows("directory", r.id));
                sources_readable(p, &sources)
                    && limit_ok
                    && project_visible(p, "directory", &ProjectFacts::in_project(r.project))
            })
            .map(|r| r.id)
            .collect();
        let got_sources = selected(
            admin,
            p,
            "public.dg_probe",
            ModuleTerm::Sources("sources"),
            ProjectTerm::own("project_id", ProjectScope::PerProject),
        )
        .await;
        assert_eq!(got_sources, expected_sources, "sources: {name}");
    }
    assert!(hits > 0 && hits < checks * rows.len());
}

//! Who sees a contact (a row of module `directory`): every cell of the access table, the rules
//! behind it, and what the SQL fragment looks like. A contact opens through one of its openers:
//! a plugin that knows it, that is enabled, that the reader may read and that is not off in the
//! contact's project; its content also needs the class of that opener. That the SQL selects
//! exactly these rows is proven against a database in `wrapt-graph`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use uuid::Uuid;
use wrapt_authz::{
    DataClass, ModuleOff, ModuleTerm, Principal, PrincipalKind, ProjectFacts, ProjectSet,
    ProjectTerm, Resource, ResourceLimit, Role, Visibility, Visible, can_see,
    contact_administrable, contact_visible, visibility_predicate, visibility_predicate_in_project,
    visibility_predicate_multi,
};
use wrapt_core::id::{GrantId, UserId};
use wrapt_core::principal::{AgentScope, LimitedEntity, Opener, opener_modules};

const PROJECT: Uuid = Uuid::from_u128(0xaa);

fn row(id: u128) -> Resource<'static> {
    Resource {
        id: Uuid::from_u128(id),
        module: "directory",
        visibility: Visibility::Org,
        acl_principals: &[],
        data_class: None,
    }
}

fn facts() -> ProjectFacts {
    ProjectFacts::in_project(PROJECT)
}

fn openers(list: &[&str]) -> Vec<Opener> {
    list.iter().map(|s| Opener::from(*s)).collect()
}

/// The five records of the table.
fn records() -> Vec<(&'static str, u128, Vec<Opener>)> {
    vec![
        ("A", 1, openers(&["crm/crm/"])),
        ("B", 2, openers(&["web-analytics/web/analytics.pii"])),
        (
            "AB",
            3,
            openers(&["crm/crm/", "web-analytics/web/analytics.pii"]),
        ),
        (
            "AB'",
            4,
            openers(&["crm/crm/", "web-analytics/web/crm.pii"]),
        ),
        ("Z", 5, openers(&["//crm.pii"])),
    ]
}

fn person(role: Role, classes: &[DataClass]) -> Principal {
    Principal::new(UserId::new(), role, PrincipalKind::Session)
        .with_data_classes(classes.iter().copied().collect())
        .with_projects(ProjectSet::List(vec![PROJECT]))
        .with_sources_off(Vec::<String>::new())
}

fn token(role: Role, scopes: &[&str]) -> Principal {
    let mut p = person(role, &DataClass::ALL.to_vec());
    p.kind = PrincipalKind::Pat;
    p.with_scopes(scopes.iter().map(|s| s.parse().unwrap()).collect())
}

fn service_plugin(scopes: &[&str]) -> Principal {
    let mut p = token(Role::Member, scopes);
    p.kind = PrincipalKind::ServiceAccount;
    p.with_plugin("acme-notes")
}

fn agent_limited_to(record: u128, scopes: &[&str]) -> Principal {
    let mut p = token(Role::Member, scopes);
    p.kind = PrincipalKind::Agent;
    p.with_agent(
        AgentScope::new(
            GrantId::new(),
            "TH-1".parse().unwrap(),
            "2026-12-07T10:00:00Z".parse().unwrap(),
        )
        .with_resource_limit(ResourceLimit::new([LimitedEntity {
            module: "crm".to_owned(),
            id: Uuid::from_u128(record),
            reference: "P-1".parse().unwrap(),
        }])),
    )
}

/// `p` while `plugins` are off: by the plugins' state, or by the project's switch.
fn with_off(p: &Principal, plugins: &[&str], by_project: bool) -> Principal {
    if by_project {
        p.clone().with_modules_off(plugins.iter().flat_map(|id| {
            opener_modules(id).into_iter().map(|m| ModuleOff {
                module: m.to_owned(),
                project: PROJECT,
            })
        }))
    } else {
        p.clone()
            .with_sources_off(plugins.iter().map(|s| (*s).to_owned()))
    }
}

/// `C` content, `R` "no access" (it exists), `-` it does not exist for the reader.
fn cell(p: &Principal, id: u128, openers: Option<&[Opener]>) -> char {
    let sees = |level| contact_visible(p, &row(id), openers, &facts(), level);
    match (sees(Visible::Existence), sees(Visible::Content)) {
        (true, true) => 'C',
        (true, false) => 'R',
        (false, false) => '-',
        (false, true) => panic!("content without existence"),
    }
}

#[test]
fn a_contact_opens_only_through_one_plugin_that_is_known_readable_and_on() {
    let both = [DataClass::CrmPii, DataClass::AnalyticsPii];
    // the cells of A, B, AB, AB' and Z for: everything on, CRM off, Web off, both off
    let table: Vec<(&str, Principal, [&str; 4])> = vec![
        (
            "administrator, both classes",
            person(Role::Admin, &both),
            ["CCCCC", "-CCCC", "C-CCC", "----C"],
        ),
        (
            "administrator without classes",
            person(Role::Admin, &[]),
            ["CRCCR", "-RRRR", "C-CCR", "----R"],
        ),
        (
            "member, both classes",
            person(Role::Member, &both),
            ["CCCC-", "-CCC-", "C-CC-", "-----"],
        ),
        (
            "member without classes",
            person(Role::Member, &[]),
            ["CRCC-", "-RRR-", "C-CC-", "-----"],
        ),
        (
            "token crm:read",
            token(Role::Admin, &["crm:read", "dc:crm.pii", "dc:analytics.pii"]),
            ["C-CC-", "-----", "C-CC-", "-----"],
        ),
        (
            "token web:read",
            token(Role::Admin, &["web:read"]),
            ["-RRR-", "-RRR-", "-----", "-----"],
        ),
        (
            "token web:read with analytics.pii",
            token(Role::Admin, &["web:read", "dc:analytics.pii"]),
            ["-CCR-", "-CCR-", "-----", "-----"],
        ),
        (
            "token web:read with crm.pii",
            token(Role::Admin, &["web:read", "dc:crm.pii"]),
            ["-RRC-", "-RRC-", "-----", "-----"],
        ),
        (
            "token of another plugin",
            token(Role::Admin, &["tasks:admin", "dc:crm.pii"]),
            ["-----", "-----", "-----", "-----"],
        ),
        (
            "service plugin directory:read",
            service_plugin(&["directory:read"]),
            ["CRCC-", "-RRR-", "C-CC-", "-----"],
        ),
        (
            "agent limited to A",
            agent_limited_to(1, &["crm:read", "dc:crm.pii"]),
            ["C----", "-----", "C----", "-----"],
        ),
        (
            "guest without a grant",
            person(Role::Guest, &both),
            ["-----", "-----", "-----", "-----"],
        ),
    ];
    let states: [&[&str]; 4] = [&[], &["crm"], &["web-analytics"], &["crm", "web-analytics"]];
    for (reader, p, expected) in &table {
        for (off, expected) in states.iter().zip(expected) {
            for by_project in [true, false] {
                let p = with_off(p, off, by_project);
                let got: String = records()
                    .iter()
                    .map(|(_, id, o)| cell(&p, *id, Some(o)))
                    .collect();
                assert_eq!(
                    &got, expected,
                    "{reader}; off: {off:?}, by project: {by_project}"
                );
            }
        }
    }
    // the platform itself is never limited
    let system = Principal::system().with_sources_off(["crm".to_owned()]);
    for (name, id, o) in records() {
        assert_eq!(cell(&system, id, Some(&o)), 'C', "{name}");
    }
}

#[test]
fn the_same_opener_must_satisfy_all_three() {
    // readable but off, and on but not readable: neither admits
    let p = token(Role::Admin, &["crm:read", "dc:crm.pii"]).with_sources_off(["crm".to_owned()]);
    assert_eq!(cell(&p, 4, Some(&records()[3].2)), '-');
    // a project switch counts for the module it names only
    let p = with_off(&person(Role::Member, &[DataClass::CrmPii]), &["crm"], true);
    assert_eq!(cell(&p, 4, Some(&records()[3].2)), 'C');
    // a row of another project does not open, and the switch of another project does not count
    let elsewhere = ProjectFacts::in_project(Uuid::from_u128(0xbb));
    let o = openers(&["crm/crm/"]);
    let p = person(Role::Member, &[]);
    assert!(!contact_visible(
        &p,
        &row(1),
        Some(&o),
        &elsewhere,
        Visible::Existence
    ));
    let both = p
        .with_projects(ProjectSet::All)
        .with_modules_off([ModuleOff {
            module: "crm".to_owned(),
            project: PROJECT,
        }]);
    assert!(contact_visible(
        &both,
        &row(1),
        Some(&o),
        &elsewhere,
        Visible::Content
    ));
    assert!(!contact_visible(
        &both,
        &row(1),
        Some(&o),
        &facts(),
        Visible::Existence
    ));
}

#[test]
fn the_class_belongs_to_the_opener() {
    // one reader may open the CRM without its class, and holds the class of a Web statement that
    // the same reader's token does not open: the class of one never helps the other
    let o = openers(&["crm/crm/crm.pii", "web-analytics/web/analytics.pii"]);
    let p = token(Role::Admin, &["crm:read", "dc:analytics.pii"]);
    assert_eq!(cell(&p, 1, Some(&o)), 'R');
    let p = token(Role::Admin, &["crm:read", "web:read", "dc:analytics.pii"]);
    assert_eq!(cell(&p, 1, Some(&o)), 'C');
    // a class this process does not know opens nothing, and the row's own class does not count
    let p = person(Role::Member, &DataClass::ALL.to_vec());
    assert_eq!(cell(&p, 1, Some(&openers(&["crm/crm/later:class"]))), 'R');
    let mut classed = row(1);
    classed.data_class = Some(DataClass::Revenue);
    assert!(contact_visible(
        &person(Role::Member, &[]),
        &classed,
        Some(&openers(&["crm/crm/"])),
        &facts(),
        Visible::Content
    ));
}

#[test]
fn two_modules_of_one_plugin_share_its_state() {
    assert_eq!(opener_modules("analytics"), ["web", "product"]);
    assert_eq!(opener_modules("web-analytics"), ["web"]);
    assert_eq!(opener_modules("product-analytics"), ["product"]);
    assert_eq!(opener_modules("crm"), ["crm"]);
    assert_eq!(opener_modules("acme-notes"), ["acme-notes"]);
    let of = |plugins: &[&str]| -> Vec<Opener> {
        plugins
            .iter()
            .flat_map(|p| Opener::of(p, Some("analytics.pii")))
            .collect()
    };
    let by_analytics = of(&["analytics"]);
    assert_eq!(
        by_analytics
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>(),
        [
            "analytics/web/analytics.pii",
            "analytics/product/analytics.pii"
        ]
    );
    let by_the_two = of(&["web-analytics", "product-analytics"]);
    let web = token(Role::Admin, &["web:read", "dc:analytics.pii"]);
    let product = token(Role::Admin, &["product:read", "dc:analytics.pii"]);
    for p in [&web, &product] {
        assert_eq!(cell(p, 1, Some(&by_analytics)), 'C');
        assert_eq!(cell(p, 1, Some(&by_the_two)), 'C');
        // the plugin is off while Web and Product stay on
        let off = p.clone().with_sources_off(["analytics".to_owned()]);
        assert_eq!(cell(&off, 1, Some(&by_analytics)), '-');
        assert_eq!(cell(&off, 1, Some(&by_the_two)), 'C');
    }
    // the switches of the project are per module
    let session = person(Role::Member, &[DataClass::AnalyticsPii]);
    let web_off = with_off(&session, &["web-analytics"], true);
    assert_eq!(cell(&web_off, 1, Some(&by_analytics)), 'C');
    let both_off = with_off(&session, &["analytics"], true);
    assert_eq!(cell(&both_off, 1, Some(&by_analytics)), '-');
    assert_eq!(cell(&both_off, 1, Some(&by_the_two)), '-');
}

#[test]
fn openers_that_are_not_known_follow_the_crm() {
    let readers = [
        person(Role::Admin, &[DataClass::CrmPii]),
        person(Role::Member, &[]),
        token(Role::Admin, &["crm:read", "dc:crm.pii"]),
        token(Role::Admin, &["web:read", "dc:crm.pii"]),
        service_plugin(&["directory:read"]),
        agent_limited_to(1, &["crm:read"]),
    ];
    for p in &readers {
        for off in [&[][..], &["crm"][..], &["web-analytics"][..]] {
            for (name, id, o) in records() {
                // the row was not told yet: the CRM's rule, and the CRM's state
                let by_project = with_off(p, off, true);
                let crm_rule = |p: &Principal| {
                    let ok = |l| {
                        can_see(p, &row(id), l)
                            && wrapt_authz::project_visible(p, "directory", &facts())
                    };
                    match (ok(Visible::Existence), ok(Visible::Content)) {
                        (true, true) => 'C',
                        (true, false) => 'R',
                        _ => '-',
                    }
                };
                assert_eq!(cell(&by_project, id, None), crm_rule(&by_project), "{name}");
                let by_state = with_off(p, off, false);
                let expected = if off.contains(&"crm") {
                    '-'
                } else {
                    crm_rule(p)
                };
                assert_eq!(cell(&by_state, id, None), expected, "{name} {off:?}");
                // this process has not compared the copies yet: every row, whatever it says
                let mut unknown = by_project.clone();
                unknown.sources_off = None;
                assert_eq!(cell(&unknown, id, Some(&o)), crm_rule(&unknown), "{name}");
            }
        }
    }
}

#[test]
fn without_a_source_only_an_administrator_opens_it() {
    let z = openers(&["//crm.pii"]);
    assert_eq!(Opener::without_source(None).to_string(), "//crm.pii");
    assert_eq!(
        Opener::without_source(Some("analytics.pii")).to_string(),
        "//analytics.pii"
    );
    let admin = person(Role::Admin, &[DataClass::CrmPii]);
    assert_eq!(cell(&admin, 5, Some(&z)), 'C');
    for p in [
        token(Role::Admin, &["crm:admin", "directory:admin", "dc:crm.pii"]),
        service_plugin(&["directory:read"]),
        agent_limited_to(5, &["crm:read", "dc:crm.pii"]),
        person(Role::Member, &[DataClass::CrmPii]),
    ] {
        assert_eq!(cell(&p, 5, Some(&z)), '-', "{:?}", p.kind);
    }
    // an agent of the administrator without any scope limit is not the administrator either
    let mut agent = agent_limited_to(5, &[]);
    agent.scopes = None;
    agent.role = Role::Admin;
    assert_eq!(cell(&agent, 5, Some(&z)), '-');
    // the project still counts
    let other = admin
        .clone()
        .with_projects(ProjectSet::List(vec![Uuid::from_u128(0xbb)]));
    assert_eq!(cell(&other, 5, Some(&z)), '-');
    // an empty list is not a list without a source: it opens for nobody
    assert_eq!(cell(&admin, 5, Some(&[])), '-');
}

#[test]
fn administering_needs_admin_through_one_opener() {
    let ab = openers(&["crm/crm/", "web-analytics/web/analytics.pii"]);
    let b = openers(&["web-analytics/web/analytics.pii"]);
    let z = openers(&["//crm.pii"]);
    let may = |p: &Principal, o: &[Opener]| contact_administrable(p, &row(1), Some(o), &facts());
    let admin = person(Role::Admin, &[DataClass::CrmPii, DataClass::AnalyticsPii]);
    assert!(may(&admin, &ab) && may(&admin, &b));
    assert!(
        !may(&admin, &z),
        "no plugin knows it, so none can be merged into"
    );
    assert!(!may(&person(Role::Admin, &[]), &b), "the class is missing");
    assert!(!may(&person(Role::Member, &[DataClass::AnalyticsPii]), &b));
    let crm_off = with_off(&admin, &["crm"], false);
    assert!(may(&crm_off, &ab) && may(&crm_off, &b));
    // tokens: the level counts for the module of the same opener
    for (scopes, on_ab, on_b) in [
        (&["crm:admin"][..], true, false),
        (&["crm:write"][..], false, false),
        (&["harness:admin", "crm:write"][..], false, false),
        (&["web:admin", "dc:analytics.pii"][..], true, true),
        (&["web:admin"][..], false, false),
        (
            &["harness:admin", "web:write", "dc:analytics.pii"][..],
            false,
            false,
        ),
        (&["directory:admin", "dc:analytics.pii"][..], false, false),
        (&["crm:write", "directory:admin"][..], false, false),
    ] {
        let p = token(Role::Admin, scopes);
        assert_eq!(may(&p, &ab), on_ab, "{scopes:?}");
        assert_eq!(may(&p, &b), on_b, "{scopes:?}");
    }
    // never an agent, never a plugin
    let mut agent = agent_limited_to(1, &["crm:admin"]);
    agent.role = Role::Admin;
    assert!(!may(&agent, &ab));
    let mut plugin = service_plugin(&["crm:admin", "directory:admin"]);
    plugin.role = Role::Admin;
    assert!(!may(&plugin, &ab));
    // not known yet: the CRM's administrators
    let mut p = token(Role::Admin, &["crm:admin"]);
    p.sources_off = None;
    assert!(may(&p, &b));
    p = token(Role::Admin, &["directory:admin"]);
    p.sources_off = None;
    assert!(!may(&p, &b));
    assert!(contact_administrable(&admin, &row(1), None, &facts()));
    assert!(!contact_administrable(&crm_off, &row(1), None, &facts()));
}

#[test]
fn the_fragment_is_the_old_one_until_the_copies_are_known() {
    let sourced = ModuleTerm::Sourced {
        module: "module",
        openers: "openers",
    };
    let project = ProjectTerm::mixed("project_id", &[]);
    for known in [false, true] {
        for p in [
            person(Role::Member, &[]),
            token(Role::Member, &["crm:read"]),
            agent_limited_to(1, &["crm:read"]),
        ] {
            let mut p = p;
            if !known {
                p.sources_off = None;
            }
            for level in [Visible::Existence, Visible::Content] {
                let text =
                    |term| visibility_predicate_in_project(&p, "e", level, term, project).unwrap();
                let (new, old) = (text(sourced), text(ModuleTerm::Column("module")));
                if known {
                    let sql = new.sql_with_placeholders();
                    assert!(
                        sql.starts_with(
                            "(case when e.module = 'directory' and e.openers is not null then "
                        ),
                        "{sql}"
                    );
                    assert!(sql.contains("unnest(e.openers)"), "{sql}");
                } else {
                    assert_eq!(new, old);
                }
            }
        }
    }
    // a search document has classes of its own next to its openers
    let multi =
        visibility_predicate_multi(&person(Role::Member, &[]), "d", "entity_id", sourced).unwrap();
    let sql = multi.sql_with_placeholders();
    let (contact, rest) = sql.split_once(" else ").unwrap();
    assert!(contact.contains("unnest(d.openers)"), "{sql}");
    assert!(contact.contains(") and d.data_classes <@ "), "{sql}");
    assert!(rest.contains("d.data_classes <@ "), "{sql}");
    // the system has no term, a bad column is refused
    let f = visibility_predicate(&Principal::system(), "e", Visible::Content, sourced).unwrap();
    assert_eq!(f.sql_with_placeholders(), "(true)");
    for (module, openers) in [("module", "o; drop"), ("m m", "openers")] {
        assert!(
            visibility_predicate(
                &person(Role::Member, &[]),
                "e",
                Visible::Content,
                ModuleTerm::Sourced { module, openers }
            )
            .is_err()
        );
    }
}

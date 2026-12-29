//! The first-party plugin manifests against the composed app (PL1a, ADR-0115 section 4): what the
//! registrations say is inside what each manifest declares, and the manifests' key prefixes and
//! toolsets match the code. No database: the app is composed from code alone.
//!
//! Run with `cargo nextest run -p wrapt-app --test plugins plugin_manifests::`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;
use std::path::PathBuf;

use wrapt_app::plugin_registrations::{AppRegistrations, static_registrations};
use wrapt_core::agent::TOOLSET_IDS;
use wrapt_plugin_sdk::check::{self, Registered, Violation, ViolationKind};
use wrapt_plugin_sdk::manifest::{self, Manifest, Options};

/// Platform and service namespaces: their tools, events, settings and jobs belong to no plugin.
const PLATFORM: &[&str] = &[
    "ai",
    "audit",
    "events",
    "files",
    "graph",
    "http",
    "identity",
    "integrations",
    "jobs",
    "mail",
    "plugins",
    "privacy",
    "projects",
    "relocation",
    "search",
    "settings",
    "api",
    "wrapt",
    "links",
    "internet",
    "console",
    "system",
];

/// Namespaces the shell plugin owns besides its own name.
const SHELL_ALSO: &[&str] = &["inbox", "comments", "review"];

fn manifests() -> Vec<Manifest> {
    // The scan roots of `plugin-check`: modules and (PL6-2) the integrations connectors.
    let mut out = Vec::new();
    for dir in ["../../modules", "../../services/integrations"] {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(dir);
        for entry in std::fs::read_dir(&root).unwrap() {
            let path = entry.unwrap().path().join(manifest::FILE_NAME);
            if path.is_file() {
                out.push(manifest::read_with(&path, &Options { first_party: true }).unwrap());
            }
        }
    }
    out.sort_by(|a, b| a.plugin.id.cmp(&b.plugin.id));
    assert!(out.len() >= 16, "found only {} manifests", out.len());
    assert!(out.iter().any(|m| m.plugin.id == "meta-ads-connector"));
    out
}

fn legacy(m: &Manifest) -> &str {
    m.native.as_ref().unwrap().legacy_module.as_deref().unwrap()
}

/// Whether `name` (`module.rest`) belongs to plugin `m`.
fn owns(m: &Manifest, name: &str) -> bool {
    let first = name.split('.').next().unwrap();
    first == legacy(m) || (m.plugin.id == "shell" && SHELL_ALSO.contains(&first))
}

/// Every name must be owned by exactly one plugin or be a platform name.
fn assert_owned(all: &[Manifest], what: &str, names: impl IntoIterator<Item = String>) {
    let mut failures = Vec::new();
    for name in names {
        let first = name.split('.').next().unwrap().to_owned();
        let owners = all.iter().filter(|m| owns(m, &name)).count();
        let platform = PLATFORM.contains(&first.as_str());
        if owners + usize::from(platform) != 1 {
            failures.push(format!(
                "{what} `{name}` has {owners} owning plugins (platform namespace: {platform})"
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// The union of what the tools owned by `m` require.
fn union_for_tools(m: &Manifest, per_tool: &[(String, Vec<String>)]) -> Vec<String> {
    per_tool
        .iter()
        .filter(|(n, _)| owns(m, n))
        .flat_map(|(_, v)| v.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

fn registered_by(m: &Manifest, r: &AppRegistrations) -> Registered {
    let tools: Vec<&(String, String)> = r.tools.iter().filter(|(n, _)| owns(m, n)).collect();
    Registered {
        tools: tools.iter().map(|(n, _)| n.clone()).collect(),
        toolsets: tools
            .iter()
            .map(|(_, ts)| ts.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect(),
        scopes: union_for_tools(m, &r.tool_scopes),
        data_classes: union_for_tools(m, &r.tool_data_classes),
        settings: r.settings.iter().filter(|n| owns(m, n)).cloned().collect(),
        events_published: r
            .events
            .iter()
            .filter(|(t, _)| owns(m, t))
            .map(|(t, _)| t.clone())
            .collect(),
        events_consumed: r
            .consumers
            .iter()
            .filter(|(name, _)| owns(m, name))
            .flat_map(|(_, types)| types.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect(),
        jobs: r.jobs.iter().filter(|n| owns(m, n)).cloned().collect(),
        search_providers: r
            .search_modules
            .iter()
            .filter(|n| owns(m, n))
            .cloned()
            .collect(),
        review_handlers: r
            .review_kinds
            .iter()
            .filter(|n| owns(m, n))
            .cloned()
            .collect(),
    }
}

#[tokio::test]
async fn every_registration_is_inside_its_plugins_manifest() {
    let all = manifests();
    let r = static_registrations().await.unwrap();
    assert!(!r.tools.is_empty(), "the app registered no tools");
    let mut failures = Vec::new();
    for m in &all {
        for v in check::registrations(m, &registered_by(m, &r)) {
            failures.push(format!("{}: {v}", m.plugin.id));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[tokio::test]
async fn every_registration_has_one_owner() {
    let all = manifests();
    let r = static_registrations().await.unwrap();
    assert_owned(&all, "tool", r.tools.iter().map(|(n, _)| n.clone()));
    assert_owned(&all, "event type", r.events.iter().map(|(n, _)| n.clone()));
    assert_owned(&all, "setting", r.settings.clone());
    assert_owned(&all, "job kind", r.jobs.clone());
    assert_owned(&all, "consumer", r.consumers.iter().map(|(n, _)| n.clone()));
    assert_owned(&all, "review handler", r.review_kinds.clone());
    assert_owned(&all, "search provider", r.search_modules.clone());
}

#[tokio::test]
async fn manifest_toolsets_exist_and_cover_the_registered_tools() {
    let all = manifests();
    let r = static_registrations().await.unwrap();
    for m in &all {
        for ts in &m.permissions.toolsets {
            assert!(
                TOOLSET_IDS.contains(&ts.as_str()),
                "{}: toolset `{ts}` is not in TOOLSET_IDS",
                m.plugin.id
            );
        }
        for (name, ts) in r.tools.iter().filter(|(n, _)| owns(m, n)) {
            assert!(
                m.permissions.toolsets.contains(ts),
                "{}: tool `{name}` is in toolset `{ts}`, which permissions.toolsets does not list",
                m.plugin.id
            );
        }
    }
}

#[tokio::test]
async fn manifest_key_prefixes_equal_the_registered_ones() {
    let all = manifests();
    let r = static_registrations().await.unwrap();
    for m in &all {
        let declared: BTreeSet<String> = m
            .native
            .as_ref()
            .unwrap()
            .key_prefixes
            .iter()
            .cloned()
            .collect();
        let registered: BTreeSet<String> = r
            .key_prefixes
            .iter()
            .filter(|(_, module)| owns(m, module))
            .map(|(p, _)| p.clone())
            .collect();
        assert_eq!(declared, registered, "{}: key_prefixes", m.plugin.id);
    }
    // Every prefix the app registers belongs to some plugin (the platform's own are none).
    for (prefix, module) in &r.key_prefixes {
        assert!(
            all.iter().any(|m| owns(m, module)),
            "prefix `{prefix}` is registered by `{module}`, which no manifest names"
        );
    }
}

#[tokio::test]
async fn an_extra_registration_is_a_violation() {
    let all = manifests();
    let tasks = all.iter().find(|m| m.plugin.id == "tasks").unwrap();
    let r = static_registrations().await.unwrap();
    let mut registered = registered_by(tasks, &r);
    assert!(check::registrations(tasks, &registered).is_empty());
    registered.tools.push("tasks.sneaky".to_owned());
    assert_eq!(
        check::registrations(tasks, &registered),
        vec![Violation {
            kind: ViolationKind::ToolNotDeclared,
            name: "tasks.sneaky".to_owned(),
        }]
    );
}

#[test]
fn manifest_data_classes_are_known_classes() {
    for m in &manifests() {
        for dc in &m.permissions.data_classes {
            assert!(
                dc.parse::<wrapt_core::principal::DataClass>().is_ok(),
                "{}: data class `{dc}` is not a built-in or registered class",
                m.plugin.id
            );
        }
    }
}

fn plugin<'a>(all: &'a [Manifest], id: &str) -> &'a Manifest {
    all.iter().find(|m| m.plugin.id == id).unwrap()
}

#[tokio::test]
async fn tool_scopes_and_data_classes_are_carried_into_the_comparison() {
    let all = manifests();
    let r = static_registrations().await.unwrap();
    let revenue = registered_by(plugin(&all, "revenue"), &r);
    assert!(
        revenue.scopes.iter().any(|s| s == "revenue:read"),
        "{:?}",
        revenue.scopes
    );
    assert!(
        revenue.data_classes.iter().any(|c| c == "revenue"),
        "{:?}",
        revenue.data_classes
    );
}

#[tokio::test]
async fn removing_declared_scopes_and_classes_is_a_violation() {
    let all = manifests();
    let r = static_registrations().await.unwrap();
    let mut revenue = plugin(&all, "revenue").clone();
    let registered = registered_by(&revenue, &r);
    assert!(check::registrations(&revenue, &registered).is_empty());
    revenue.permissions.scopes.clear();
    revenue.permissions.data_classes.clear();
    let kinds: BTreeSet<ViolationKind> = check::registrations(&revenue, &registered)
        .into_iter()
        .map(|v| v.kind)
        .collect();
    assert!(
        kinds.contains(&ViolationKind::ScopeNotDeclared),
        "{kinds:?}"
    );
    assert!(
        kinds.contains(&ViolationKind::DataClassNotDeclared),
        "{kinds:?}"
    );
}

#[tokio::test]
async fn an_undeclared_scope_or_class_is_a_violation() {
    let all = manifests();
    let r = static_registrations().await.unwrap();
    let tasks = plugin(&all, "tasks");
    let mut registered = registered_by(tasks, &r);
    registered.scopes.push("tasks:sneaky".to_owned());
    registered.data_classes.push("revenue".to_owned());
    let v = check::registrations(tasks, &registered);
    assert_eq!(
        v,
        vec![
            Violation {
                kind: ViolationKind::ScopeNotDeclared,
                name: "tasks:sneaky".to_owned()
            },
            Violation {
                kind: ViolationKind::DataClassNotDeclared,
                name: "revenue".to_owned()
            },
        ]
    );
}

#[tokio::test]
async fn an_all_events_consumer_is_kept_and_must_be_declared() {
    let all = manifests();
    let r = static_registrations().await.unwrap();
    let loops = plugin(&all, "loops");
    let registered = registered_by(loops, &r);
    assert!(
        registered.events_consumed.iter().any(|t| t == "*"),
        "{:?}",
        registered.events_consumed
    );
    assert!(check::registrations(loops, &registered).is_empty());

    let mut stripped = loops.clone();
    stripped.permissions.events_consume.retain(|e| e != "*");
    assert_eq!(
        check::registrations(&stripped, &registered),
        vec![Violation {
            kind: ViolationKind::EventConsumeNotDeclared,
            name: "*".to_owned(),
        }]
    );

    // An all-events consumer in a plugin that does not declare "*" is a violation.
    let tasks = plugin(&all, "tasks");
    let mut registered = registered_by(tasks, &r);
    registered.events_consumed.push("*".to_owned());
    assert_eq!(
        check::registrations(tasks, &registered),
        vec![Violation {
            kind: ViolationKind::EventConsumeNotDeclared,
            name: "*".to_owned(),
        }]
    );
}

/// The catalog the plugins service enforces (embedded manifests, PL1b) is the on-disk manifests:
/// same plugins as `plugins.lock`, same flags and requirements.
#[test]
fn the_embedded_catalog_equals_the_manifests_on_disk() {
    let catalog = wrapt_app::first_party_catalog();
    let all = manifests();
    let mut ids: Vec<String> = all.iter().map(|m| m.plugin.id.clone()).collect();
    ids.sort();
    assert_eq!(catalog.ids(), ids);
    for m in &all {
        let e = catalog.entry(&m.plugin.id);
        assert_eq!(e.core, m.plugin.core, "{}", e.id);
        assert_eq!(e.removable, m.plugin.removable, "{}", e.id);
        assert_eq!(
            e.requires.iter().cloned().collect::<Vec<_>>(),
            m.dependencies.requires.keys().cloned().collect::<Vec<_>>(),
            "{}",
            e.id
        );
    }
}

/// Tasks and CRM are optional neighbours of each other (PL7-0, ADR-0115): neither requires the
/// other, so either can be disabled alone.
#[test]
fn tasks_and_crm_do_not_require_each_other() {
    let all = manifests();
    for (id, other) in [("tasks", "crm"), ("crm", "tasks")] {
        let m = plugin(&all, id);
        assert!(
            !m.dependencies.requires.contains_key(other),
            "{id} must not require {other}"
        );
    }
}

/// PL7 Analytics (ADR-0115): Analytics is removable, so no plugin may require it. A/B Tests,
/// Product Analytics, Revenue and Web Analytics declare it optional and degrade with a typed
/// reason while it is not enabled; the `removable-required` rule of `plugin-check` forbids the
/// alternative.
#[test]
fn analytics_is_removable_and_its_dependents_declare_it_optional() {
    let all = manifests();
    let analytics = plugin(&all, "analytics");
    assert!(analytics.plugin.removable, "analytics must be removable");
    assert!(!analytics.plugin.core);
    for id in ["ab-tests", "product-analytics", "revenue", "web-analytics"] {
        let m = plugin(&all, id);
        assert!(
            !m.dependencies.requires.contains_key("analytics"),
            "{id} must not require analytics"
        );
        assert!(
            m.dependencies.optional.contains_key("analytics"),
            "{id} must declare analytics as optional"
        );
    }
    for m in &all {
        assert!(
            !m.dependencies.requires.contains_key("analytics"),
            "{} requires the removable analytics plugin",
            m.plugin.id
        );
    }
}

/// CRM is removable (PL7 CRM): the removable rule forbids a removable plugin in a `requires`, so
/// Mail and Campaigns hold it optionally; CRM declares every neighbour it reads as optional.
#[test]
fn crm_is_removable_nothing_requires_it_and_its_neighbours_are_optional() {
    let all = manifests();
    let crm = plugin(&all, "crm");
    assert!(crm.plugin.removable);
    for needed in [
        "web-analytics",
        "product-analytics",
        "revenue",
        "analytics",
        "tasks",
    ] {
        assert!(
            crm.dependencies.optional.contains_key(needed),
            "crm declares {needed} optional"
        );
    }
    for m in &all {
        assert!(
            !m.dependencies.requires.contains_key("crm"),
            "{} must not require the removable crm",
            m.plugin.id
        );
    }
    for id in ["mail", "campaigns"] {
        assert!(
            plugin(&all, id).dependencies.optional.contains_key("crm"),
            "{id} holds crm as optional"
        );
    }
}

/// Mail works without Meetings, and Revenue has nothing in the search index to recreate.
#[test]
fn mail_holds_meetings_as_optional_and_revenue_declares_no_search_provider() {
    let all = manifests();
    let mail = plugin(&all, "mail");
    assert!(mail.dependencies.optional.contains_key("meetings"));
    assert!(!mail.dependencies.requires.contains_key("meetings"));
    let revenue: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../modules/revenue/wrapt-plugin.json"
    ))
    .unwrap();
    let providers = revenue["registrations"]["search_providers"].as_array();
    assert_eq!(providers.map_or(0, Vec::len), 0);
}

/// A plugin that can state something about a contact opens it for the readers of its own module.
/// Analytics is the one that is read through two modules of other plugins.
#[test]
fn a_contact_opens_through_the_module_a_manifest_names() {
    use wrapt_core::principal::opener_modules;

    let all = manifests();
    let states = |m: &&Manifest| {
        let on = &m.dependencies;
        on.requires.contains_key("directory") || on.optional.contains_key("directory")
    };
    let mut seen = 0;
    for m in all.iter().filter(states) {
        let modules = opener_modules(&m.plugin.id);
        if m.plugin.id == "analytics" {
            let of = |id| legacy(plugin(&all, id));
            assert_eq!(modules, [of("web-analytics"), of("product-analytics")]);
        } else {
            assert_eq!(modules, [legacy(m)], "{}", m.plugin.id);
        }
        seen += 1;
    }
    assert!(seen >= 5, "only {seen} plugins may state something");
}

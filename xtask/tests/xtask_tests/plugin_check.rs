//! `xtask plugin-check` and `xtask plugin-lock` (ADR-0115, PL1a): each rule fails with its named
//! violation on a mutation of the clean fixture repository, the clean one passes, and the real
//! repository's manifests and lock satisfy the same checks.

#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::fs;
use std::path::{Path, PathBuf};

use clap::Parser;
use serde_json::Value;
use tempfile::TempDir;
use xtask::plugin_check::{self, Rule, Violation};
use xtask::{Cli, Command};

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/plugin-clean")
}

fn real_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repository root")
        .to_path_buf()
}

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("mkdir");
    for entry in fs::read_dir(from).expect("read_dir") {
        let entry = entry.expect("entry");
        let target = to.join(entry.file_name());
        if entry.file_type().expect("type").is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).expect("copy");
        }
    }
}

/// A scratch copy of the clean fixture repository.
struct Repo {
    dir: TempDir,
}

impl Repo {
    fn clean() -> Self {
        let dir = TempDir::new().expect("tempdir");
        copy_dir(&fixture(), dir.path());
        Self { dir }
    }

    fn root(&self) -> &Path {
        self.dir.path()
    }

    fn manifest_path(&self, module: &str) -> PathBuf {
        self.root()
            .join("crates/modules")
            .join(module)
            .join("wrapt-plugin.json")
    }

    /// Edits a manifest as JSON.
    fn edit(&self, module: &str, change: impl FnOnce(&mut Value)) {
        let path = self.manifest_path(module);
        let mut doc: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        change(&mut doc);
        fs::write(path, serde_json::to_string_pretty(&doc).unwrap() + "\n").unwrap();
    }

    fn relock(&self) {
        let violations = plugin_check::lock(self.root(), false).expect("lock");
        assert!(violations.is_empty(), "{violations:?}");
    }

    fn check(&self) -> Vec<Violation> {
        plugin_check::check(self.root()).expect("check")
    }

    fn rules(&self) -> Vec<Rule> {
        let mut rules: Vec<Rule> = self.check().iter().map(|v| v.rule).collect();
        rules.dedup();
        rules
    }

    fn lock_json(&self) -> Value {
        serde_json::from_str(&fs::read_to_string(self.root().join("plugins.lock")).unwrap())
            .unwrap()
    }
}

fn assert_fails_with(repo: &Repo, rule: Rule) {
    let violations = repo.check();
    assert!(
        violations.iter().any(|v| v.rule == rule),
        "expected {rule:?} in {violations:#?}"
    );
}

#[test]
fn the_clean_fixture_passes() {
    let repo = Repo::clean();
    assert_eq!(repo.check(), Vec::<Violation>::new());
    assert!(
        plugin_check::lock(repo.root(), true)
            .expect("lock --check")
            .is_empty()
    );
}

#[test]
fn the_lock_orders_by_requires_and_freezes_the_migration_order() {
    let repo = Repo::clean();
    let lock = repo.lock_json();
    assert_eq!(lock["version"], 1);
    // Threads requires Loops, so Loops comes first in `order` ...
    assert_eq!(
        lock["order"],
        serde_json::json!(["loops", "threads", "analytics", "web-analytics", "notes"])
    );
    // ... while the frozen migration order still lists Threads first, as migrators.toml does.
    assert_eq!(
        lock["migration_order"],
        serde_json::json!(["threads", "loops", "analytics", "web", "notes"])
    );
    let entries = lock["plugins"].as_array().unwrap();
    assert_eq!(entries.len(), 5);
    assert_eq!(entries[0]["id"], "loops");
    assert_eq!(entries[0]["version"], "0.1.0");
    assert_eq!(entries[0]["path"], "crates/modules/loops");
    assert_eq!(entries[0]["manifest_sha256"].as_str().unwrap().len(), 64);
}

#[test]
fn a_requires_cycle_is_named() {
    let repo = Repo::clean();
    repo.edit("analytics", |d| {
        d["dependencies"]["requires"] = serde_json::json!({"web-analytics": ">=0.1, <1"});
    });
    assert_fails_with(&repo, Rule::RequiresCycle);
    let detail = &repo
        .check()
        .into_iter()
        .find(|v| v.rule == Rule::RequiresCycle)
        .unwrap()
        .detail;
    assert!(detail.contains("analytics") && detail.contains("web-analytics"));
    // A cycle cannot be locked.
    assert!(!plugin_check::lock(repo.root(), false).unwrap().is_empty());
}

#[test]
fn an_optional_cycle_is_allowed() {
    let repo = Repo::clean();
    repo.edit("loops", |d| {
        d["dependencies"]["optional"] = serde_json::json!({"notes": ">=0.1, <1"});
    });
    // notes already lists loops as optional: the pair forms a cycle through `optional` only.
    repo.relock();
    assert_eq!(repo.check(), Vec::<Violation>::new());
}

#[test]
fn a_missing_requires_target_is_named() {
    let repo = Repo::clean();
    repo.edit("web", |d| {
        d["dependencies"]["requires"] = serde_json::json!({"ghost": ">=0.1, <1"});
    });
    assert_fails_with(&repo, Rule::RequiresMissing);
}

#[test]
fn a_requires_range_the_version_does_not_satisfy_is_named() {
    let repo = Repo::clean();
    repo.edit("web", |d| {
        d["dependencies"]["requires"] = serde_json::json!({"analytics": ">=2.0"});
    });
    assert_fails_with(&repo, Rule::CompatUnsatisfied);
}

#[test]
fn a_removable_plugin_that_another_plugin_requires_is_named() {
    // In the fixture `web` requires `analytics`.
    let repo = Repo::clean();
    repo.edit("analytics", |d| {
        d["plugin"]["removable"] = serde_json::json!(true);
    });
    assert_fails_with(&repo, Rule::RemovableRequired);
}

#[test]
fn a_removable_plugin_that_nobody_requires_passes() {
    let repo = Repo::clean();
    repo.edit("notes", |d| {
        d["plugin"]["removable"] = serde_json::json!(true);
    });
    repo.relock();
    assert_eq!(repo.check(), Vec::<Violation>::new());
}

#[test]
fn a_plugin_api_other_than_the_sdk_major_is_named() {
    let repo = Repo::clean();
    repo.edit("notes", |d| d["compat"]["plugin_api"] = "2".into());
    assert_fails_with(&repo, Rule::CompatUnsatisfied);
}

#[test]
fn a_duplicate_id_is_named() {
    let repo = Repo::clean();
    let copy = repo.root().join("crates/modules/notes-copy");
    fs::create_dir_all(&copy).unwrap();
    fs::copy(repo.manifest_path("notes"), copy.join("wrapt-plugin.json")).unwrap();
    assert_fails_with(&repo, Rule::DuplicateId);
}

#[test]
fn the_platform_id_is_refused() {
    let repo = Repo::clean();
    repo.edit("notes", |d| d["plugin"]["id"] = "wrapt".into());
    assert_fails_with(&repo, Rule::PlatformIdUsed);
}

#[test]
fn a_duplicate_key_prefix_is_named() {
    let repo = Repo::clean();
    repo.edit("notes", |d| {
        d["native"]["key_prefixes"] = serde_json::json!(["L"]);
    });
    assert_fails_with(&repo, Rule::DuplicateKeyPrefix);
}

#[test]
fn a_native_schema_missing_from_migrators_toml_is_named() {
    let repo = Repo::clean();
    repo.edit("notes", |d| d["native"]["schema"] = "notez".into());
    assert_fails_with(&repo, Rule::SchemaNotInMigrators);
}

#[test]
fn an_impl_crate_that_is_not_the_migrators_crate_is_named() {
    let repo = Repo::clean();
    repo.edit("notes", |d| {
        d["native"]["impl_crate"] = "crates/modules/elsewhere/impl".into();
    });
    assert_fails_with(&repo, Rule::MigratorPathMismatch);
}

#[test]
fn a_manifest_invalid_against_the_schema_is_named() {
    let repo = Repo::clean();
    repo.edit("notes", |d| {
        d["plugin"].as_object_mut().unwrap().remove("license");
    });
    assert_fails_with(&repo, Rule::SchemaInvalid);
    let repo = Repo::clean();
    repo.edit("notes", |d| d["surprise"] = true.into());
    assert_fails_with(&repo, Rule::SchemaInvalid);
}

#[test]
fn a_doubled_key_prefix_in_one_manifest_is_refused() {
    let repo = Repo::clean();
    // A key prefix listed twice: the schema (uniqueItems) or the SDK's own rule refuses it.
    repo.edit("notes", |d| {
        d["native"]["key_prefixes"] = serde_json::json!(["N", "N"]);
    });
    let rules = repo.rules();
    assert!(
        rules.contains(&Rule::SchemaInvalid) || rules.contains(&Rule::ManifestInvalid),
        "{rules:?}"
    );
}

#[test]
fn an_unreadable_manifest_is_named() {
    let repo = Repo::clean();
    fs::write(repo.manifest_path("notes"), "{ not json").unwrap();
    assert_fails_with(&repo, Rule::ManifestUnreadable);
}

#[test]
fn a_stale_lock_is_named() {
    let repo = Repo::clean();
    repo.edit("notes", |d| d["plugin"]["description"] = "Changed.".into());
    assert_fails_with(&repo, Rule::LockStale);
    assert_eq!(
        plugin_check::lock(repo.root(), true)
            .unwrap()
            .iter()
            .map(|v| v.rule)
            .collect::<Vec<_>>(),
        [Rule::LockStale]
    );
    // plugin-lock writes it fresh again.
    repo.relock();
    assert_eq!(repo.check(), Vec::<Violation>::new());
}

#[test]
fn a_missing_lock_is_named() {
    let repo = Repo::clean();
    fs::remove_file(repo.root().join("plugins.lock")).unwrap();
    assert_eq!(repo.rules(), [Rule::LockMissing]);
}

#[test]
fn a_migration_order_that_differs_from_migrators_toml_is_named() {
    let repo = Repo::clean();
    let path = repo.root().join("plugins.lock");
    let mut lock = repo.lock_json();
    // Follow `requires` (Loops first), which the frozen list must never do.
    lock["migration_order"] = serde_json::json!(["loops", "threads", "analytics", "web", "notes"]);
    fs::write(path, serde_json::to_string_pretty(&lock).unwrap() + "\n").unwrap();
    assert_fails_with(&repo, Rule::MigrationOrderMismatch);
}

#[test]
fn a_new_migrator_changes_the_frozen_list_and_makes_the_lock_stale() {
    let repo = Repo::clean();
    let path = repo.root().join("crates/platform/db/migrators.toml");
    let mut text = fs::read_to_string(&path).unwrap();
    text.push_str(
        "\n[[migrator]]\nschema = \"extra\"\ncrate = \"wrapt-extra\"\npath = \"crates/modules/extra/impl\"\n",
    );
    fs::write(path, text).unwrap();
    assert_fails_with(&repo, Rule::MigrationOrderMismatch);
    repo.relock();
    assert_eq!(repo.check(), Vec::<Violation>::new());
}

#[test]
fn ties_in_the_order_follow_migrators_toml() {
    let repo = Repo::clean();
    // Put notes first in migrators.toml: with no `requires` it now comes before analytics.
    let path = repo.root().join("crates/platform/db/migrators.toml");
    let text = fs::read_to_string(&path).unwrap();
    let notes = "\n[[migrator]]\nschema = \"notes\"\ncrate = \"wrapt-notes\"\npath = \"crates/modules/notes/impl\"\nplugin = \"notes\"\n";
    fs::write(
        &path,
        format!("{}{}", notes.trim_start(), text.replace(notes, "")),
    )
    .unwrap();
    repo.relock();
    let order = repo.lock_json()["order"].clone();
    assert_eq!(
        order,
        serde_json::json!(["notes", "loops", "threads", "analytics", "web-analytics"])
    );
}

#[test]
fn the_commands_parse() {
    let c = Cli::try_parse_from(["xtask", "plugin-check"]).expect("plugin-check");
    assert!(matches!(
        c.command,
        Command::PluginCheck {
            manifest_path: None,
            root: None
        }
    ));
    let c = Cli::try_parse_from(["xtask", "plugin-lock", "--check", "--root", "r"])
        .expect("plugin-lock");
    assert!(matches!(
        c.command,
        Command::PluginLock {
            check: true,
            manifest_path: None,
            root: Some(_)
        }
    ));
}

// ---- the real repository ----

#[test]
fn the_real_manifests_and_lock_pass_every_check() {
    let violations = plugin_check::check(&real_root()).expect("check");
    assert!(
        violations.is_empty(),
        "{}",
        violations
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n")
    );
}

#[test]
fn every_module_has_a_manifest_with_the_expected_ids() {
    let (plugins, violations) = plugin_check::load(&real_root()).expect("load");
    assert!(violations.is_empty(), "{violations:?}");
    let mut ids: Vec<&str> = plugins
        .iter()
        .map(|p| p.manifest.plugin.id.as_str())
        .collect();
    ids.sort_unstable();
    assert_eq!(
        ids,
        [
            "ab-tests",
            "analytics",
            "boards",
            "campaigns",
            "crm",
            "directory",
            "google-ads-connector",
            "linkedin-ads-connector",
            "loops",
            "mail",
            "meetings",
            "meta-ads-connector",
            "notes",
            "product-analytics",
            "revenue",
            "shell",
            "tasks",
            "threads",
            "web-analytics",
        ]
    );
    for p in &plugins {
        // Meetings (PL5), Boards, Notes, Revenue, Tasks, Analytics, Web Analytics, Product Analytics, CRM, A/B Tests and Mail (PL7) are removable;
        // the rest are not removable yet. One id per line, so each lane's change merges as a union.
        let removable = [
            "meetings",
            "boards",
            "notes",
            "revenue",
            "tasks",
            "analytics",
            "web-analytics",
            "product-analytics",
            "campaigns",
            "crm",
            "directory",
            "mail",
            "ab-tests",
            "meta-ads-connector",
            "google-ads-connector",
            "linkedin-ads-connector",
        ]
        .contains(&p.manifest.plugin.id.as_str());
        assert_eq!(
            p.manifest.plugin.removable, removable,
            "{}",
            p.manifest.plugin.id
        );
        let core = ["shell", "threads", "loops"].contains(&p.manifest.plugin.id.as_str());
        assert_eq!(p.manifest.plugin.core, core, "{}", p.manifest.plugin.id);
    }
}

#[test]
fn tasks_and_crm_depend_on_each_other_only_through_optional() {
    let (plugins, _) = plugin_check::load(&real_root()).expect("load");
    let get = |id: &str| {
        &plugins
            .iter()
            .find(|p| p.manifest.plugin.id == id)
            .expect("plugin")
            .manifest
            .dependencies
    };
    assert!(get("tasks").optional.contains_key("crm"));
    assert!(get("crm").optional.contains_key("tasks"));
    assert!(!get("tasks").requires.contains_key("crm"));
    assert!(!get("crm").requires.contains_key("tasks"));
    // Threads requires Loops yet migrates first (the frozen list follows migrators.toml).
    assert!(get("threads").requires.contains_key("loops"));
}

#[test]
fn the_lock_migration_order_is_the_declared_migration_plan_order() {
    // The frozen N-1 expectation: the existing database's history stays valid, so the lock's
    // list is exactly the order `MigrationPlan::declared` sorts registered migrators by.
    let declared: Vec<String> = wrapt_db::migrate::MigrationOrder::declared()
        .expect("declared order")
        .entries()
        .iter()
        .map(|e| e.schema.name().to_owned())
        .collect();
    let lock: Value =
        serde_json::from_str(&fs::read_to_string(real_root().join("plugins.lock")).unwrap())
            .unwrap();
    let listed: Vec<String> = lock["migration_order"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_owned())
        .collect();
    assert_eq!(listed, declared);
    // Every first-party plugin schema is in it, and the lock order puts Loops before Threads
    // while the migration order keeps Threads first.
    let order: Vec<&str> = lock["order"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    let at = |list: &[&str], id: &str| list.iter().position(|x| *x == id).unwrap();
    assert!(at(&order, "loops") < at(&order, "threads"));
    let mig: Vec<&str> = listed.iter().map(String::as_str).collect();
    assert!(at(&mig, "threads") < at(&mig, "loops"));
}

#[test]
fn a_plugin_schema_without_or_with_a_wrong_plugin_key_is_named() {
    // The `plugin` key of a `[[migrator]]` entry names the plugin that owns the schema; the db
    // crate creates the plugin's login role from it (ADR-0115, PL1b-2).
    let path = |repo: &Repo| repo.root().join("crates/platform/db/migrators.toml");
    let repo = Repo::clean();
    let text = fs::read_to_string(path(&repo)).unwrap();
    fs::write(
        path(&repo),
        text.replace("plugin = \"notes\"\n", "plugin = \"tasks\"\n"),
    )
    .unwrap();
    assert_fails_with(&repo, Rule::MigratorPluginMismatch);

    let repo = Repo::clean();
    let text = fs::read_to_string(path(&repo)).unwrap();
    fs::write(path(&repo), text.replace("plugin = \"notes\"\n", "")).unwrap();
    assert_fails_with(&repo, Rule::MigratorPluginMismatch);

    // A `plugin` key on a schema no plugin owns is wrong as well.
    let repo = Repo::clean();
    let mut text = fs::read_to_string(path(&repo)).unwrap();
    text.push_str(
        "\n[[migrator]]\nschema = \"extra\"\ncrate = \"wrapt-extra\"\npath = \"crates/modules/extra/impl\"\nplugin = \"ghost\"\n",
    );
    fs::write(path(&repo), text).unwrap();
    repo.relock();
    assert_fails_with(&repo, Rule::MigratorPluginMismatch);
}

// ---- a connector manifest under crates/services/integrations ----

const CONNECTOR_PATH: &str = "crates/services/integrations/acme";

fn connector_manifest() -> Value {
    serde_json::json!({
        "plugin": {
            "id": "acme-connector", "name": "Acme connector", "version": "0.1.0",
            "kind": "connector", "tier": "native", "license": "Apache-2.0",
            "repository": "https://git.example/wrapt/acme-connector",
            "removable": true, "core": false
        },
        "compat": {"wrapt": ">=0.1, <1", "plugin_api": "1"},
        "dependencies": {"requires": {}, "optional": {}},
        "native": {"impl_crate": CONNECTOR_PATH, "legacy_module": "acme"},
        "permissions": {}
    })
}

impl Repo {
    fn add_connector(&self) {
        let dir = self.root().join(CONNECTOR_PATH);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("wrapt-plugin.json"),
            serde_json::to_string_pretty(&connector_manifest()).unwrap() + "\n",
        )
        .unwrap();
        let wiring = self.root().join("crates/apps/app/wiring.toml");
        let mut text = fs::read_to_string(&wiring).unwrap();
        text.push_str("\n[plugins.acme-connector]\nadapter = \"modules::acme\"\n");
        fs::write(wiring, text).unwrap();
    }
}

#[test]
fn a_connector_manifest_under_the_integrations_root_is_found_and_locked() {
    let repo = Repo::clean();
    repo.add_connector();
    let (plugins, violations) = plugin_check::load(repo.root()).expect("load");
    assert!(violations.is_empty(), "{violations:?}");
    let found = plugins
        .iter()
        .find(|p| p.manifest.plugin.id == "acme-connector")
        .expect("the connector is discovered");
    assert_eq!(found.path, CONNECTOR_PATH);
    // Not locked yet: the committed lock is stale.
    assert_fails_with(&repo, Rule::LockStale);
    repo.relock();
    assert_eq!(repo.check(), Vec::<Violation>::new());
    let lock = repo.lock_json();
    let order = lock["order"].as_array().unwrap();
    // No schema and no migrator: it sorts after every plugin that has one.
    assert_eq!(order.last().unwrap(), "acme-connector");
    assert_eq!(
        lock["registration_order"]
            .as_array()
            .unwrap()
            .last()
            .unwrap(),
        "acme-connector"
    );
    assert!(
        lock["plugins"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["id"] == "acme-connector" && e["path"] == CONNECTOR_PATH)
    );
}

#[test]
fn a_directory_without_a_manifest_under_the_integrations_root_is_ignored() {
    let repo = Repo::clean();
    fs::create_dir_all(repo.root().join("crates/services/integrations/api")).unwrap();
    assert_eq!(repo.check(), Vec::<Violation>::new());
}

#[test]
fn a_stale_lock_after_changing_the_connector_manifest_is_named() {
    let repo = Repo::clean();
    repo.add_connector();
    repo.relock();
    let path = repo.root().join(CONNECTOR_PATH).join("wrapt-plugin.json");
    let mut doc: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    doc["plugin"]["description"] = serde_json::json!("changed");
    fs::write(&path, serde_json::to_string_pretty(&doc).unwrap() + "\n").unwrap();
    assert_fails_with(&repo, Rule::LockStale);
}

#[test]
fn a_removable_connector_in_optional_passes_and_in_requires_is_named() {
    let repo = Repo::clean();
    repo.add_connector();
    repo.edit("notes", |d| {
        d["dependencies"]["optional"]["acme-connector"] = serde_json::json!(">=0.1, <1");
    });
    repo.relock();
    assert_eq!(repo.check(), Vec::<Violation>::new());
    repo.edit("notes", |d| {
        d["dependencies"]["optional"] = serde_json::json!({"loops": ">=0.1, <1"});
        d["dependencies"]["requires"]["acme-connector"] = serde_json::json!(">=0.1, <1");
    });
    assert_fails_with(&repo, Rule::RemovableRequired);
}

// ---- foundation plugins (ADR-0126 section 1) ---------------------------------------------------

fn rule_fixture(name: &str) -> Repo {
    let dir = TempDir::new().expect("tempdir");
    copy_dir(
        &Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/plugin_check")
            .join(name),
        dir.path(),
    );
    Repo { dir }
}

fn rule_set(repo: &Repo) -> std::collections::BTreeSet<Rule> {
    repo.check().iter().map(|v| v.rule).collect()
}

fn only(rule: Rule) -> std::collections::BTreeSet<Rule> {
    std::collections::BTreeSet::from([rule])
}

#[test]
fn a_removable_foundation_that_others_require_passes() {
    let repo = rule_fixture("foundation-clean");
    assert_eq!(repo.check(), Vec::<Violation>::new());
    assert!(
        plugin_check::lock(repo.root(), true)
            .expect("lock --check")
            .is_empty()
    );
    // The foundation is removable and required, and removable-required does not fire.
    let fnd = fs::read_to_string(repo.manifest_path("fnd")).unwrap();
    assert!(fnd.contains(r#""removable": true"#) && fnd.contains(r#""foundation": true"#));
}

#[test]
fn removable_required_still_fires_for_a_removable_non_foundation() {
    let repo = rule_fixture("removable-required");
    assert_eq!(rule_set(&repo), only(Rule::RemovableRequired));
}

#[test]
fn a_foundation_outside_crates_modules_is_not_first_party() {
    let repo = rule_fixture("foundation-not-first-party");
    assert_eq!(rule_set(&repo), only(Rule::FoundationNotFirstParty));
}

#[test]
fn a_foundation_requiring_a_non_core_plugin_is_named() {
    let repo = rule_fixture("foundation-requires");
    assert_eq!(rule_set(&repo), only(Rule::FoundationRequires));
    // The same repository passes once the required plugin is core.
    repo.edit("thr", |d| d["plugin"]["core"] = true.into());
    repo.relock();
    assert_eq!(repo.check(), Vec::<Violation>::new());
}

#[test]
fn a_foundation_that_migrates_after_a_dependent_is_named() {
    // The lock is hand-made to follow the file, so only the derived staleness fires with it.
    let repo = rule_fixture("foundation-order-migrations");
    assert_eq!(
        rule_set(&repo),
        std::collections::BTreeSet::from([
            Rule::FoundationOrder,
            Rule::MigrationPlanStale,
            Rule::LockStale
        ])
    );
}

#[test]
fn a_foundation_that_registers_after_a_dependent_is_named_without_an_exception() {
    let repo = rule_fixture("foundation-order-registration");
    let rules = rule_set(&repo);
    assert!(rules.contains(&Rule::FoundationOrder), "{rules:?}");
    assert!(
        !rules.contains(&Rule::RegistrationOrderInvalid),
        "{rules:?}"
    );
}

#[test]
fn a_registration_exception_may_not_name_a_foundation() {
    // `threads` -> `loops` is a recorded exception; making `loops` a foundation breaks the rule.
    let repo = Repo::clean();
    repo.edit("loops", |d| d["plugin"]["foundation"] = true.into());
    repo.relock();
    assert_fails_with(&repo, Rule::FoundationOrder);
}

#[test]
fn foundation_delegation_names_a_missing_dependent() {
    let repo = rule_fixture("foundation-delegation-missing");
    assert_eq!(rule_set(&repo), only(Rule::FoundationDelegation));
    let detail = repo.check()[0].detail.clone();
    assert!(detail.contains("opt"), "{detail}");
}

#[test]
fn foundation_delegation_names_an_extra_plugin() {
    let repo = rule_fixture("foundation-delegation-extra");
    assert_eq!(rule_set(&repo), only(Rule::FoundationDelegation));
    let detail = repo.check()[0].detail.clone();
    assert!(detail.contains("stranger"), "{detail}");
}

#[test]
fn delegates_on_a_non_foundation_is_named() {
    let repo = rule_fixture("foundation-delegation-on-non-foundation");
    assert_eq!(rule_set(&repo), only(Rule::FoundationDelegation));
    let subject = repo.check()[0].subject.clone();
    assert_eq!(subject, "dep");
}

#[test]
fn the_foundation_rules_have_their_names() {
    for (rule, name) in [
        (Rule::FoundationNotFirstParty, "foundation-not-first-party"),
        (Rule::FoundationRequires, "foundation-requires"),
        (Rule::FoundationOrder, "foundation-order"),
        (Rule::FoundationDelegation, "foundation-delegation"),
    ] {
        assert_eq!(rule.name(), name);
    }
}

// ---- what a plugin adds to the Directory (ADR-0126 section 7) ----------------------------------

#[test]
fn a_plugin_with_directory_extensions_passes_and_the_lock_records_its_keys() {
    let repo = rule_fixture("directory-extensions");
    assert_eq!(repo.check(), Vec::<Violation>::new());
    let lock = repo.lock_json();
    let entry = |id: &str| {
        lock["plugins"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["id"] == id)
            .unwrap()
            .clone()
    };
    assert_eq!(
        entry("billing")["directory_keys"],
        serde_json::json!({
            "billing.customer": "identifier/organization/<source>:<customer>",
            "billing.seats": "number/account",
        })
    );
    // A plugin that adds nothing keeps the entry it had.
    assert!(entry("directory").get("directory_keys").is_none());
}

#[test]
fn a_directory_key_outside_the_plugins_namespace_is_named() {
    let repo = rule_fixture("directory-extensions");
    repo.edit("billing", |d| {
        d["provides"]["directory"]["attributes"][0]["key"] = "directory.seats".into();
    });
    assert_fails_with(&repo, Rule::DirectoryNamespace);
}

#[test]
fn a_declaring_plugin_without_a_directory_dependency_is_named() {
    let repo = rule_fixture("directory-extensions");
    repo.edit("billing", |d| {
        d["dependencies"]["optional"] = serde_json::json!({});
    });
    assert_fails_with(&repo, Rule::DirectoryEdge);
}

#[test]
fn a_changed_type_of_a_directory_key_is_refused_by_the_check_and_the_lock() {
    for change in [
        |d: &mut Value| d["provides"]["directory"]["attributes"][0]["type"] = "text".into(),
        |d: &mut Value| d["provides"]["directory"]["attributes"][0]["entity"] = "person".into(),
        |d: &mut Value| {
            d["provides"]["directory"]["identifier_kinds"][0]["format"] = "<customer>".into();
        },
    ] {
        let repo = rule_fixture("directory-extensions");
        repo.edit("billing", change);
        assert_fails_with(&repo, Rule::DirectoryKeyTypeChanged);
        // Writing the lock again does not launder the change.
        let before = repo.lock_json();
        let refused = plugin_check::lock(repo.root(), false).unwrap();
        assert_eq!(refused.len(), 1, "{refused:#?}");
        assert_eq!(refused[0].rule, Rule::DirectoryKeyTypeChanged);
        assert_eq!(repo.lock_json(), before);
    }
}

#[test]
fn directory_keys_may_be_added_and_relabelled() {
    let repo = rule_fixture("directory-extensions");
    repo.edit("billing", |d| {
        let list = d["provides"]["directory"]["attributes"]
            .as_array_mut()
            .unwrap();
        list[0]["label"] = "Paid seats".into();
        list.push(serde_json::json!({
            "key": "billing.plan", "entity": "account", "label": "Plan", "type": "text"
        }));
    });
    repo.relock();
    assert_eq!(repo.check(), Vec::<Violation>::new());
}

/// Three releases: a number, nothing, a text. The values of the first are still stored when the
/// third comes, so the second is refused already, by the check and by the lock.
#[test]
fn a_dropped_directory_key_cannot_come_back_with_another_type() {
    for list in ["attributes", "identifier_kinds"] {
        let repo = rule_fixture("directory-extensions");
        let mut dropped = Value::Null;
        repo.edit("billing", |d| {
            dropped = d["provides"]["directory"][list]
                .as_array_mut()
                .unwrap()
                .remove(0);
        });
        let before = repo.lock_json();
        assert_fails_with(&repo, Rule::DirectoryKeyRemoved);
        let refused = plugin_check::lock(repo.root(), false).unwrap();
        assert_eq!(refused.len(), 1, "{refused:#?}");
        assert_eq!(refused[0].rule, Rule::DirectoryKeyRemoved);
        assert_eq!(repo.lock_json(), before, "the lock still knows the key");
        // Another key beside it is no replacement; the key with another type is no new key.
        repo.edit("billing", |d| {
            dropped["entity"] = "person".into();
            d["provides"]["directory"][list]
                .as_array_mut()
                .unwrap()
                .push(dropped);
        });
        assert_fails_with(&repo, Rule::DirectoryKeyTypeChanged);
    }
}

/// A creation source next to the other declarations: the lock does not record it, and one that is
/// dropped or renamed is no refusal, because a source holds no values.
#[test]
fn a_plugin_may_declare_creation_sources() {
    let repo = rule_fixture("directory-extensions");
    let lock = repo.lock_json();
    repo.edit("billing", |d| {
        d["provides"]["directory"]["sources"] = serde_json::json!([source()]);
    });
    repo.relock();
    assert_eq!(repo.check(), Vec::<Violation>::new());
    let keys = |lock: &Value| {
        lock["plugins"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["directory_keys"].clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(keys(&repo.lock_json()), keys(&lock));
}

fn source() -> Value {
    serde_json::json!({
        "id": "billing.paying_customers", "creates": "organization", "label": "Paying customers",
        "description": "A customer with a paid plan becomes an organization.",
        "collects": ["Company name", "Company domain"],
        "purpose": "Know which organizations pay", "lawful_basis": "legitimate_interest",
        "data_class": "revenue", "backfill": true
    })
}

#[test]
fn a_creation_source_that_breaks_a_rule_is_named() {
    let broken = |change: fn(&mut Value), rule: Rule| {
        let repo = rule_fixture("directory-extensions");
        repo.edit("billing", |d| {
            let mut s = source();
            change(&mut s);
            d["provides"]["directory"]["sources"] = serde_json::json!([s]);
        });
        assert_fails_with(&repo, rule);
    };
    // Whatever the value: a source starts off, and no manifest says otherwise.
    broken(
        |s| s["default"] = false.into(),
        Rule::DirectorySourceDefault,
    );
    broken(|s| s["default"] = true.into(), Rule::DirectorySourceDefault);
    broken(|s| s["default"] = Value::Null, Rule::DirectorySourceDefault);
    broken(
        |s| s["id"] = "directory.paying_customers".into(),
        Rule::DirectoryNamespace,
    );
    broken(
        |s| s["lawful_basis"] = "marketing".into(),
        Rule::SchemaInvalid,
    );
    broken(
        |s| s["collects"] = serde_json::json!([]),
        Rule::SchemaInvalid,
    );
    broken(|s| s["purpose"] = " ".into(), Rule::SchemaInvalid);
    broken(
        |s| {
            s.as_object_mut().unwrap().remove("data_class");
        },
        Rule::SchemaInvalid,
    );
}

#[test]
fn the_directory_rules_have_their_names() {
    for (rule, name) in [
        (Rule::DirectoryNamespace, "directory-namespace"),
        (Rule::DirectoryEdge, "directory-edge"),
        (Rule::DirectoryKeyTypeChanged, "directory-key-type-changed"),
        (Rule::DirectoryKeyRemoved, "directory-key-removed"),
        (Rule::DirectorySourceDefault, "directory-source-default"),
    ] {
        assert_eq!(rule.name(), name);
    }
}

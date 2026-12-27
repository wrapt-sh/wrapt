//! `xtask plugin-migrations` (ADR-0115, PL1b-2): the migrator plan generated from `plugins.lock`
//! and the manifests, and `migrators.toml` block order as its checked output. Third-party
//! plugins here are synthetic (`.example` repositories), copied onto the clean fixture.

#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;
use tempfile::TempDir;
use xtask::plugin_check::{self, Rule};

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

    fn migrators_path(&self) -> PathBuf {
        self.root().join(plugin_check::MIGRATORS_PATH)
    }

    /// Adds a third-party plugin `id` owning `schema`, requiring `requires`, with its migrator
    /// block appended to `migrators.toml` (`[[migrator]]` order is whatever the caller makes it).
    fn add_third_party(&self, id: &str, schema: &str, requires: &[&str]) {
        let manifest: Value = serde_json::from_str(
            &fs::read_to_string(self.root().join("crates/modules/notes/wrapt-plugin.json"))
                .unwrap(),
        )
        .unwrap();
        let mut doc = manifest;
        doc["plugin"]["id"] = id.into();
        doc["plugin"]["name"] = id.into();
        doc["plugin"]["repository"] = format!("https://git.example/{id}").into();
        doc["plugin"]["core"] = false.into();
        doc["native"]["schema"] = schema.into();
        doc["native"]["api_crate"] = format!("crates/modules/{id}/api").into();
        doc["native"]["impl_crate"] = format!("crates/modules/{id}/impl").into();
        doc["native"]["migrations"] = format!("crates/modules/{id}/impl/migrations").into();
        doc["native"]["legacy_module"] = id.into();
        doc["native"]["key_prefixes"] = serde_json::json!([prefix(id)]);
        doc["permissions"]["scopes"] = serde_json::json!([format!("{schema}:read")]);
        let requires: serde_json::Map<String, Value> = requires
            .iter()
            .map(|r| ((*r).to_owned(), Value::from(">=0.1, <1")))
            .collect();
        doc["dependencies"]["requires"] = Value::Object(requires);
        doc["dependencies"]["optional"] = serde_json::json!({});
        let dir = self.root().join("crates/modules").join(id);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("wrapt-plugin.json"),
            serde_json::to_string_pretty(&doc).unwrap() + "\n",
        )
        .unwrap();
        let mut text = fs::read_to_string(self.migrators_path()).unwrap();
        text.push_str(&format!(
            "\n[[migrator]]\nschema = \"{schema}\"\ncrate = \"wrapt-{id}\"\npath = \"crates/modules/{id}/impl\"\nplugin = \"{id}\"\n"
        ));
        fs::write(self.migrators_path(), text).unwrap();
    }

    /// Sets the `requires` of a synthetic plugin's manifest.
    fn set_requires(&self, id: &str, requires: &[&str]) {
        let path = self
            .root()
            .join("crates/modules")
            .join(id)
            .join("wrapt-plugin.json");
        let mut doc: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        let map: serde_json::Map<String, Value> = requires
            .iter()
            .map(|r| ((*r).to_owned(), Value::from(">=0.1, <1")))
            .collect();
        doc["dependencies"]["requires"] = Value::Object(map);
        fs::write(path, serde_json::to_string_pretty(&doc).unwrap() + "\n").unwrap();
    }

    /// Appends a `[[migrator]]` block owned by no plugin.
    fn add_schema(&self, schema: &str, path: &str) {
        let mut text = fs::read_to_string(self.migrators_path()).unwrap();
        text.push_str(&format!(
            "\n[[migrator]]\nschema = \"{schema}\"\ncrate = \"wrapt-{schema}\"\npath = \"{path}\"\n"
        ));
        fs::write(self.migrators_path(), text).unwrap();
    }

    /// What a developer runs after a change: the migrator rewrite, then the lock.
    fn regenerate(&self) {
        let v = plugin_check::migrations(self.root(), false).unwrap();
        assert!(v.is_empty(), "{v:?}");
        let v = plugin_check::lock(self.root(), false).unwrap();
        assert!(v.is_empty(), "{v:?}");
    }

    fn file_order(&self) -> Vec<String> {
        plugin_check::migrators(self.root())
            .unwrap()
            .into_iter()
            .map(|m| m.schema)
            .collect()
    }

    fn frozen() -> Vec<String> {
        ["threads", "loops", "analytics", "web", "notes"]
            .map(str::to_owned)
            .to_vec()
    }

    fn plan(&self) -> Result<Vec<String>, Vec<String>> {
        let (plugins, violations) = plugin_check::load(self.root()).unwrap();
        assert!(violations.is_empty(), "{violations:?}");
        let migrators = plugin_check::migrators(self.root()).unwrap();
        plugin_check::migration_plan(&Self::frozen(), &plugins, &migrators)
    }
}

/// A unique key prefix of at most four capitals: two letters of each half of the id.
fn prefix(id: &str) -> String {
    let (a, b) = id.split_once('-').unwrap();
    format!("{}{}", &a[..2], &b[..2]).to_uppercase()
}

fn strings(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| (*s).to_owned()).collect()
}

#[test]
fn the_first_party_plan_is_the_frozen_list() {
    let repo = Repo::clean();
    assert_eq!(repo.plan().unwrap(), Repo::frozen());
    assert_eq!(repo.plan().unwrap(), repo.file_order());
}

#[test]
fn a_third_party_plugin_lands_after_everything_it_requires() {
    let repo = Repo::clean();
    // Declared in the file before the plugin it requires: the plan still orders them by requires.
    repo.add_third_party("acme-sync", "acme_sync", &["acme-base", "notes"]);
    repo.add_third_party("acme-base", "acme_base", &["loops"]);
    let plan = repo.plan().unwrap();
    assert_eq!(
        plan,
        strings(&[
            "threads",
            "loops",
            "analytics",
            "web",
            "notes",
            "acme_base",
            "acme_sync"
        ])
    );
}

#[test]
fn third_party_ties_are_broken_by_id() {
    let repo = Repo::clean();
    repo.add_third_party("zeta-tool", "zeta_tool", &["notes"]);
    repo.add_third_party("alpha-tool", "alpha_tool", &["notes"]);
    let plan = repo.plan().unwrap();
    assert_eq!(&plan[5..], strings(&["alpha_tool", "zeta_tool"]));
    // Deterministic: the same inputs, the same plan.
    assert_eq!(plan, repo.plan().unwrap());
}

#[test]
fn a_third_party_requires_cycle_is_an_error_naming_the_plugins() {
    let repo = Repo::clean();
    repo.add_third_party("acme-one", "acme_one", &["acme-two"]);
    repo.add_third_party("acme-two", "acme_two", &["acme-one"]);
    let left = repo.plan().unwrap_err();
    assert_eq!(left, strings(&["acme-one", "acme-two"]));
}

#[test]
fn the_rewrite_reorders_only_block_order_and_check_notices() {
    let repo = Repo::clean();
    repo.add_third_party("acme-sync", "acme_sync", &["acme-base"]);
    repo.add_third_party("acme-base", "acme_base", &[]);
    assert_eq!(
        repo.file_order()[5..],
        strings(&["acme_sync", "acme_base"]),
        "the fixture file lists the dependent first"
    );
    let before = fs::read_to_string(repo.migrators_path()).unwrap();

    let stale = plugin_check::migrations(repo.root(), true).unwrap();
    assert!(
        stale.iter().any(|v| v.rule == Rule::MigrationPlanStale),
        "{stale:?}"
    );
    assert_eq!(fs::read_to_string(repo.migrators_path()).unwrap(), before);

    assert!(
        plugin_check::migrations(repo.root(), false)
            .unwrap()
            .is_empty()
    );
    let after = fs::read_to_string(repo.migrators_path()).unwrap();
    assert_eq!(repo.file_order()[5..], strings(&["acme_base", "acme_sync"]));
    // Block contents and the preamble are untouched: same lines, different order.
    let mut a: Vec<&str> = before.lines().collect();
    let mut b: Vec<&str> = after.lines().collect();
    a.sort_unstable();
    b.sort_unstable();
    assert_eq!(a, b);
    assert!(after.starts_with("# Fixture migrator order.\n"));
    // Now it is current, and rewriting again changes nothing.
    assert!(
        plugin_check::migrations(repo.root(), true)
            .unwrap()
            .is_empty()
    );
    plugin_check::migrations(repo.root(), false).unwrap();
    assert_eq!(fs::read_to_string(repo.migrators_path()).unwrap(), after);
}

#[test]
fn plugin_check_reports_a_file_order_that_is_not_the_plan() {
    let repo = Repo::clean();
    let text = fs::read_to_string(repo.migrators_path()).unwrap();
    // Swap the first two blocks (threads, loops): still a permutation, no longer the plan.
    let blocks: Vec<&str> = text.split("\n\n").collect();
    let swapped = [blocks[0], blocks[2], blocks[1]]
        .iter()
        .chain(&blocks[3..])
        .copied()
        .collect::<Vec<_>>()
        .join("\n\n");
    fs::write(repo.migrators_path(), swapped).unwrap();
    let violations = plugin_check::check(repo.root()).unwrap();
    assert!(
        violations
            .iter()
            .any(|v| v.rule == Rule::MigrationPlanStale),
        "{violations:#?}"
    );
}

#[test]
fn the_real_repository_plan_equals_the_committed_order_and_the_declared_plan() {
    let root = real_root();
    assert!(
        plugin_check::migrations(&root, true).unwrap().is_empty(),
        "run `cargo xtask plugin-migrations` and commit it"
    );
    let lock: Value =
        serde_json::from_str(&fs::read_to_string(root.join("plugins.lock")).unwrap()).unwrap();
    let frozen: Vec<String> = lock["migration_order"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_owned())
        .collect();
    let (plugins, violations) = plugin_check::load(&root).unwrap();
    assert!(violations.is_empty(), "{violations:?}");
    let migrators = plugin_check::migrators(&root).unwrap();
    let generated = plugin_check::migration_plan(&frozen, &plugins, &migrators).unwrap();

    // The runtime order `MigrationPlan::declared` sorts registered migrators by.
    let declared: Vec<String> = wrapt_db::migrate::MigrationOrder::declared()
        .unwrap()
        .entries()
        .iter()
        .map(|e| e.schema.name().to_owned())
        .collect();
    assert_eq!(generated, declared);
    assert_eq!(generated, frozen);
}

#[test]
fn a_locked_plugin_that_later_requires_another_is_reordered_after_it() {
    let repo = Repo::clean();
    repo.add_third_party("acme-aaa", "acme_aaa", &[]);
    repo.add_third_party("acme-bbb", "acme_bbb", &[]);
    repo.regenerate();
    assert_eq!(repo.file_order()[5..], strings(&["acme_aaa", "acme_bbb"]));
    // Both are in the committed lock now; a later `requires` must still be honoured.
    repo.set_requires("acme-aaa", &["acme-bbb"]);
    repo.regenerate();
    assert_eq!(repo.file_order()[5..], strings(&["acme_bbb", "acme_aaa"]));
    let v = plugin_check::check(repo.root()).unwrap();
    // (The synthetic plugins have no wiring entry; every other check passes.)
    assert!(v.iter().all(|v| v.rule == Rule::WiringIncomplete), "{v:#?}");
}

#[test]
fn a_new_service_schema_lands_before_modules_and_fixtures() {
    let repo = Repo::clean();
    repo.add_schema("fx_demo", "crates/fixtures/demo");
    repo.regenerate();
    repo.add_schema("svc_new", "crates/services/svc/impl");
    repo.regenerate();
    let order = repo.file_order();
    assert_eq!(
        order.first().map(String::as_str),
        Some("svc_new"),
        "{order:?}"
    );
    assert_eq!(
        order.last().map(String::as_str),
        Some("fx_demo"),
        "{order:?}"
    );
    assert!(plugin_check::check(repo.root()).unwrap().is_empty());
}

impl Repo {
    /// Marks a synthetic plugin as a foundation.
    fn make_foundation(&self, id: &str) {
        let path = self
            .root()
            .join("crates/modules")
            .join(id)
            .join("wrapt-plugin.json");
        let mut doc: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        doc["plugin"]["foundation"] = true.into();
        fs::write(path, serde_json::to_string_pretty(&doc).unwrap() + "\n").unwrap();
    }

    fn lock_list(&self, key: &str) -> Vec<String> {
        let doc: Value =
            serde_json::from_str(&fs::read_to_string(self.root().join("plugins.lock")).unwrap())
                .unwrap();
        doc[key]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_owned())
            .collect()
    }
}

/// The clean fixture plus a platform and a service schema, a foundation `fnd-one` and a
/// dependent `dep-one` that requires it (declared before it, to prove the order is computed).
fn with_foundation() -> Repo {
    let repo = Repo::clean();
    repo.add_schema("fx_plat", "crates/platform/plat");
    repo.add_schema("fx_svc", "crates/services/svc/impl");
    repo.add_third_party("dep-one", "fx_dep", &["fnd-one"]);
    repo.add_third_party("fnd-one", "fx_fnd", &[]);
    repo.make_foundation("fnd-one");
    repo
}

#[test]
fn foundation_schema_lands_after_platform_and_service_and_before_the_frozen_modules() {
    let repo = with_foundation();
    let plan = repo.plan().unwrap();
    assert_eq!(
        plan,
        strings(&[
            "fx_plat",
            "fx_svc",
            "fx_fnd",
            "threads",
            "loops",
            "analytics",
            "web",
            "notes",
            "fx_dep"
        ])
    );
    // The generated file and the lock agree with the plan, and the check is clean.
    repo.regenerate();
    assert_eq!(repo.file_order(), plan);
    assert_eq!(repo.lock_list("migration_order"), plan);
    let v = plugin_check::migrations(repo.root(), true).unwrap();
    assert!(v.is_empty(), "{v:?}");
}

#[test]
fn foundation_registers_before_every_plugin_that_requires_it() {
    let repo = with_foundation();
    // A frozen first-party plugin that requires the foundation must still come after it.
    repo.set_requires("notes", &["fnd-one"]);
    repo.regenerate();
    let registration = repo.lock_list("registration_order");
    let at = |id: &str| registration.iter().position(|x| x == id).unwrap();
    assert!(at("fnd-one") < at("dep-one"), "{registration:?}");
    assert!(at("fnd-one") < at("notes"), "{registration:?}");
    assert_eq!(registration.len(), 7, "{registration:?}");
}

#[test]
fn the_generator_writes_delegates_for_the_foundations_entries_only() {
    let repo = with_foundation();
    repo.set_requires("notes", &["fnd-one"]);
    repo.regenerate();
    let entries = plugin_check::migrators(repo.root()).unwrap();
    let delegates = |schema: &str| {
        entries
            .iter()
            .find(|m| m.schema == schema)
            .unwrap()
            .delegates
            .clone()
    };
    // Sorted and unique: every native plugin that requires (or names optional) the foundation.
    assert_eq!(delegates("fx_fnd"), Some(strings(&["dep-one", "notes"])));
    assert_eq!(delegates("fx_dep"), None);
    assert_eq!(delegates("notes"), None);
    // A second run changes nothing, and a stale list is reported by the check.
    let v = plugin_check::migrations(repo.root(), true).unwrap();
    assert!(v.is_empty(), "{v:?}");
    let path = repo.migrators_path();
    let text = fs::read_to_string(&path).unwrap();
    fs::write(
        &path,
        text.replace(
            r#"delegates = ["dep-one", "notes"]"#,
            r#"delegates = ["notes"]"#,
        ),
    )
    .unwrap();
    let v = plugin_check::migrations(repo.root(), true).unwrap();
    assert_eq!(v.len(), 1, "{v:?}");
    assert_eq!(v[0].rule, Rule::MigrationPlanStale);
}

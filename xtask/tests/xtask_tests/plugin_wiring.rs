//! `xtask plugin-wiring` (ADR-0115, PL1b-2): `plugins_gen.rs` generated from `plugins.lock` and
//! `wiring.toml`, the frozen `registration_order` of the lock and the completeness of
//! `wiring.toml`. Third-party plugins here are synthetic (`.example` repositories).

#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::fs;
use std::path::{Path, PathBuf};

use clap::Parser;
use serde_json::Value;
use tempfile::TempDir;
use xtask::plugin_check::{self, Rule, Violation};
use xtask::plugin_wiring;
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

    fn path(&self, rel: &str) -> PathBuf {
        self.root().join(rel)
    }

    fn lock_json(&self) -> Value {
        serde_json::from_str(&fs::read_to_string(self.path("plugins.lock")).unwrap()).unwrap()
    }

    fn edit_lock(&self, change: impl FnOnce(&mut Value)) {
        let mut doc = self.lock_json();
        change(&mut doc);
        fs::write(
            self.path("plugins.lock"),
            serde_json::to_string_pretty(&doc).unwrap() + "\n",
        )
        .unwrap();
    }

    fn registration_order(&self) -> Vec<String> {
        self.lock_json()["registration_order"]
            .as_array()
            .expect("registration_order")
            .iter()
            .map(|v| v.as_str().unwrap().to_owned())
            .collect()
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

    fn wiring(&self, check_only: bool) -> Vec<Violation> {
        plugin_wiring::wiring(self.root(), check_only).expect("wiring")
    }

    fn generated(&self) -> String {
        fs::read_to_string(self.path(plugin_wiring::GENERATED_PATH)).unwrap()
    }

    /// Adds a third-party plugin `id` owning `schema`, requiring `requires`, with a migrator block
    /// and a `wiring.toml` entry.
    fn add_third_party(&self, id: &str, schema: &str, requires: &[&str]) {
        let mut doc: Value = serde_json::from_str(
            &fs::read_to_string(self.path("crates/modules/notes/wrapt-plugin.json")).unwrap(),
        )
        .unwrap();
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
        let dir = self.path("crates/modules").join(id);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("wrapt-plugin.json"),
            serde_json::to_string_pretty(&doc).unwrap() + "\n",
        )
        .unwrap();
        let migrators = self.path(plugin_check::MIGRATORS_PATH);
        let mut text = fs::read_to_string(&migrators).unwrap();
        text.push_str(&format!(
            "\n[[migrator]]\nschema = \"{schema}\"\ncrate = \"wrapt-{id}\"\npath = \"crates/modules/{id}/impl\"\nplugin = \"{id}\"\n"
        ));
        fs::write(migrators, text).unwrap();
        let wiring = self.path(plugin_wiring::WIRING_PATH);
        let mut text = fs::read_to_string(&wiring).unwrap();
        text.push_str(&format!(
            "\n[plugins.{id}]\nadapter = \"modules::{}\"\n",
            id.replace('-', "_")
        ));
        fs::write(wiring, text).unwrap();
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

fn calls(generated: &str) -> Vec<String> {
    generated
        .lines()
        .map(str::trim)
        .filter(|l| l.starts_with("crate::modules::"))
        .map(|l| l.trim_end_matches(';').to_owned())
        .collect()
}

// ---- generation -----------------------------------------------------------------------------

#[test]
fn generation_is_deterministic_and_marked_generated() {
    let repo = Repo::clean();
    let a = plugin_wiring::render(repo.root()).expect("render");
    let b = plugin_wiring::render(repo.root()).expect("render");
    assert_eq!(a, b);
    assert!(a.starts_with("// @generated"), "{a}");
    assert!(!a.contains("20"), "no timestamps: {a}");
}

#[test]
fn the_generated_sequence_follows_registration_order_with_the_post_hook() {
    let repo = Repo::clean();
    let text = plugin_wiring::render(repo.root()).expect("render");
    // `web-analytics` declares a post hook after `analytics`: it runs right after the analytics
    // call, before the web adapter's own call.
    assert_eq!(
        calls(&text),
        strings(&[
            "crate::modules::loops::register(app, &lates)",
            "crate::modules::threads::register(app, &lates)",
            "crate::modules::analytics::register(app, &lates)",
            "crate::modules::web::register_extra(app)",
            "crate::modules::web::register(app, &lates)",
            "crate::modules::notes::register(app, &lates)",
        ])
    );
}

/// One file serves both builds: what is not core is behind the feature `bundled-plugins`, and
/// without it the plugin is in the `ABSENT` table with the paths it owns.
#[test]
fn a_plugin_that_is_not_core_is_generated_for_the_build_with_and_without_it() {
    let repo = Repo::clean();
    let wiring = repo.path("crates/apps/app/wiring.toml");
    let mut text = fs::read_to_string(&wiring).unwrap();
    text.push_str("rest = [\"/api/v1/notes\"]\nshell = true\n");
    fs::write(&wiring, text).unwrap();
    let text = plugin_wiring::render(repo.root()).expect("render");
    let lines: Vec<&str> = text.lines().map(str::trim).collect();
    let gated = |line: &str| {
        let at = lines.iter().position(|l| *l == line).expect(line);
        lines[at - 1] == "#[cfg(feature = \"bundled-plugins\")]"
    };
    assert!(gated("crate::modules::notes::register(app, &lates);"));
    assert!(gated("crate::modules::notes::shell(parts, lates);"));
    assert!(!gated("crate::modules::loops::register(app, &lates);"));

    let absent = text.split("const ABSENT").nth(1).expect("the table");
    let absent = absent.split("];").next().unwrap();
    assert!(absent.contains("id: \"notes\""), "{absent}");
    assert!(absent.contains("rest: &[\"/api/v1/notes\"]"), "{absent}");
    assert!(!absent.contains("id: \"loops\""), "{absent}");
}

#[test]
fn a_path_or_a_shell_key_of_the_wrong_kind_fails() {
    for bad in ["rest = [\"api/v1/notes\"]\n", "rest = 1\n", "shell = 1\n"] {
        let repo = Repo::clean();
        let wiring = repo.path("crates/apps/app/wiring.toml");
        let mut text = fs::read_to_string(&wiring).unwrap();
        text.push_str(bad);
        fs::write(&wiring, text).unwrap();
        let found = repo.wiring(true);
        assert!(!found.is_empty(), "{bad}");
        assert!(
            found[0].detail.contains("rest") || found[0].detail.contains("shell"),
            "{bad}: {}",
            found[0].detail
        );
    }
}

#[test]
fn a_changed_registration_order_changes_the_sequence() {
    let repo = Repo::clean();
    repo.edit_lock(|d| {
        d["registration_order"] =
            serde_json::json!(["notes", "loops", "threads", "analytics", "web-analytics"]);
    });
    let text = plugin_wiring::render(repo.root()).expect("render");
    assert_eq!(
        calls(&text).first().map(String::as_str),
        Some("crate::modules::notes::register(app, &lates)")
    );
}

#[test]
fn writing_then_checking_passes_and_a_stale_file_fails() {
    let repo = Repo::clean();
    assert_eq!(
        repo.wiring(true).iter().map(|v| v.rule).collect::<Vec<_>>(),
        [Rule::WiringStale],
        "no file yet is stale"
    );
    assert!(repo.wiring(false).is_empty());
    assert!(repo.generated().starts_with("// @generated"));
    assert!(repo.wiring(true).is_empty());

    let path = repo.path(plugin_wiring::GENERATED_PATH);
    let mut text = fs::read_to_string(&path).unwrap();
    text.push_str("// hand edit\n");
    fs::write(&path, text).unwrap();
    let v = repo.wiring(true);
    assert_eq!(
        v.iter().map(|v| v.rule).collect::<Vec<_>>(),
        [Rule::WiringStale]
    );
    assert!(
        v[0].detail.contains("cargo xtask plugin-wiring"),
        "{}",
        v[0].detail
    );
    // Check mode never writes.
    assert!(fs::read_to_string(&path).unwrap().contains("hand edit"));
    // Writing repairs it.
    assert!(repo.wiring(false).is_empty());
    assert!(repo.wiring(true).is_empty());
}

#[test]
fn a_new_third_party_plugin_is_generated_after_what_it_requires() {
    let repo = Repo::clean();
    repo.add_third_party("pilot-board", "pilot", &["notes"]);
    repo.relock();
    assert_eq!(repo.registration_order().last().unwrap(), "pilot-board");
    let text = plugin_wiring::render(repo.root()).expect("render");
    let sequence = calls(&text);
    let at = |needle: &str| sequence.iter().position(|c| c.contains(needle)).unwrap();
    assert!(at("pilot_board::register") > at("notes::register"));
}

// ---- wiring.toml completeness ---------------------------------------------------------------

#[test]
fn a_plugin_without_a_wiring_entry_fails_plugin_check_and_the_generator() {
    let repo = Repo::clean();
    let path = repo.path(plugin_wiring::WIRING_PATH);
    let text = fs::read_to_string(&path)
        .unwrap()
        .replace("[plugins.notes]\nadapter = \"modules::notes\"\n", "");
    fs::write(&path, text).unwrap();
    assert!(
        repo.rules().contains(&Rule::WiringIncomplete),
        "{:?}",
        repo.check()
    );
    assert!(
        plugin_wiring::render(repo.root())
            .unwrap_err()
            .iter()
            .any(|v| v.rule == Rule::WiringIncomplete && v.detail.contains("notes"))
    );
}

#[test]
fn an_entry_for_an_unknown_plugin_fails() {
    let repo = Repo::clean();
    let path = repo.path(plugin_wiring::WIRING_PATH);
    let mut text = fs::read_to_string(&path).unwrap();
    text.push_str("\n[plugins.ghost-plugin]\nadapter = \"modules::ghost\"\n");
    fs::write(&path, text).unwrap();
    let v = repo.check();
    assert!(
        v.iter()
            .any(|v| v.rule == Rule::WiringIncomplete && v.detail.contains("ghost-plugin")),
        "{v:?}"
    );
}

#[test]
fn a_post_hook_after_an_unknown_plugin_fails() {
    let repo = Repo::clean();
    let path = repo.path(plugin_wiring::WIRING_PATH);
    let text = fs::read_to_string(&path)
        .unwrap()
        .replace("after = \"analytics\"", "after = \"nowhere\"");
    fs::write(&path, text).unwrap();
    assert!(repo.rules().contains(&Rule::WiringIncomplete));
}

#[test]
fn the_clean_fixture_passes_plugin_check() {
    let repo = Repo::clean();
    assert_eq!(repo.check(), Vec::<Violation>::new());
}

// ---- registration_order ---------------------------------------------------------------------

#[test]
fn the_lock_freezes_registration_order_and_plugin_lock_preserves_it() {
    let repo = Repo::clean();
    assert_eq!(
        repo.registration_order(),
        strings(&["loops", "threads", "analytics", "web-analytics", "notes"])
    );
    repo.edit_lock(|d| {
        d["registration_order"] =
            serde_json::json!(["notes", "analytics", "loops", "threads", "web-analytics"]);
    });
    repo.relock();
    assert_eq!(
        repo.registration_order(),
        strings(&["notes", "analytics", "loops", "threads", "web-analytics"])
    );
    assert_eq!(repo.check(), Vec::<Violation>::new());
}

#[test]
fn registration_order_must_be_a_permutation_of_the_plugins() {
    for change in [
        // a plugin missing
        serde_json::json!(["loops", "threads", "analytics", "web-analytics"]),
        // an unknown id
        serde_json::json!([
            "loops",
            "threads",
            "analytics",
            "web-analytics",
            "notes",
            "ghost"
        ]),
        // a duplicate
        serde_json::json!([
            "loops",
            "threads",
            "analytics",
            "web-analytics",
            "notes",
            "notes"
        ]),
    ] {
        let repo = Repo::clean();
        repo.edit_lock(|d| d["registration_order"] = change.clone());
        assert!(
            repo.rules().contains(&Rule::RegistrationOrderInvalid),
            "{change}: {:?}",
            repo.check()
        );
    }
}

#[test]
fn a_plugin_before_what_it_requires_is_rejected_unless_it_is_a_first_party_exception() {
    let repo = Repo::clean();
    // `web-analytics` requires `analytics`; it is not one of the recorded exceptions.
    repo.edit_lock(|d| {
        d["registration_order"] =
            serde_json::json!(["loops", "threads", "web-analytics", "analytics", "notes"]);
    });
    let v = repo.check();
    assert!(
        v.iter().any(|v| v.rule == Rule::RegistrationOrderInvalid
            && v.detail.contains("web-analytics")
            && v.detail.contains("analytics")),
        "{v:?}"
    );

    // `threads` before `loops` is today's first-party order and stays allowed.
    let repo = Repo::clean();
    repo.edit_lock(|d| {
        d["registration_order"] =
            serde_json::json!(["threads", "loops", "analytics", "web-analytics", "notes"]);
    });
    assert!(
        !repo.rules().contains(&Rule::RegistrationOrderInvalid),
        "{:?}",
        repo.check()
    );
}

#[test]
fn a_third_party_plugin_must_come_after_its_requirements() {
    let repo = Repo::clean();
    repo.add_third_party("pilot-board", "pilot", &["notes"]);
    repo.relock();
    assert!(
        !repo.rules().contains(&Rule::RegistrationOrderInvalid),
        "{:?}",
        repo.check()
    );
    repo.edit_lock(|d| {
        let mut order: Vec<Value> = d["registration_order"].as_array().unwrap().clone();
        let at = order.iter().position(|v| v == "pilot-board").unwrap();
        let moved = order.remove(at);
        order.insert(0, moved);
        d["registration_order"] = Value::Array(order);
    });
    assert!(
        repo.rules().contains(&Rule::RegistrationOrderInvalid),
        "{:?}",
        repo.check()
    );
}

// ---- the real repository --------------------------------------------------------------------

#[test]
fn the_real_repository_passes_check_and_its_generated_file_is_current() {
    let root = real_root();
    assert_eq!(plugin_check::check(&root).unwrap(), Vec::<Violation>::new());
    assert_eq!(
        plugin_wiring::wiring(&root, true).unwrap(),
        Vec::<Violation>::new()
    );
}

#[test]
fn the_real_registration_order_is_the_hand_written_one_of_87e6e5d71() {
    let lock: Value =
        serde_json::from_str(&fs::read_to_string(real_root().join("plugins.lock")).unwrap())
            .unwrap();
    let got: Vec<&str> = lock["registration_order"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(
        got,
        [
            // A foundation registers before everything that may require it (ADR-0126).
            "directory",
            "tasks",
            "ab-tests",
            "notes",
            "boards",
            "threads",
            "loops",
            "meetings",
            "crm",
            "campaigns",
            "mail",
            "shell",
            "analytics",
            "web-analytics",
            "product-analytics",
            "revenue",
            // Added after the hand-written list (PL6-2): a plugin without a migrator registers last.
            "google-ads-connector",
            "linkedin-ads-connector",
            "meta-ads-connector",
        ]
    );
}

#[test]
fn the_real_generated_sequence_runs_the_clickhouse_hook_right_after_analytics() {
    let text = plugin_wiring::render(&real_root()).expect("render");
    let sequence = calls(&text);
    let at = |needle: &str| sequence.iter().position(|c| c.contains(needle)).unwrap();
    assert_eq!(
        at("ab::register_clickhouse"),
        at("analytics::register(") + 1
    );
    assert_eq!(at("shell::register("), at("analytics::register(") - 1);
}

// ---- the command ----------------------------------------------------------------------------

#[test]
fn the_command_parses_with_check_and_root() {
    let cli = Cli::try_parse_from(["xtask", "plugin-wiring", "--check", "--root", "/tmp/r"])
        .expect("parse");
    assert!(matches!(
        cli.command,
        Command::PluginWiring { check: true, .. }
    ));
}

//! The one-release shims of ADR-0113: the `harness` binary alias, the old environment names and
//! the old keychain service. None needs a server.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::process::Command;

use wrapt_cli::store::{HARNESS_SERVICE, LEGACY_SERVICE, MigratingStore, SERVICE};
use wrapt_cli::{Env, MemoryStore, Secret, TokenStore};

const ORIGIN: &str = "http://127.0.0.1:65000";

fn clean(mut cmd: Command) -> Command {
    for (name, _) in std::env::vars() {
        if name.starts_with("WRAPT_")
            || name.starts_with("WORKPLACE_")
            || name.starts_with("HARNESS_")
        {
            cmd.env_remove(name);
        }
    }
    cmd
}

#[test]
fn the_alias_binaries_print_one_notice_and_run_as_wrapt() {
    let wrapt = clean(Command::new(env!("CARGO_BIN_EXE_wrapt")))
        .arg("--version")
        .output()
        .unwrap();
    assert_eq!(wrapt.status.code(), Some(0));
    assert!(wrapt.stderr.is_empty(), "wrapt prints no notice");
    for (name, path) in [
        ("harness", env!("CARGO_BIN_EXE_harness")), // legacy (ADR-0124): removed in WR3
        ("wp", env!("CARGO_BIN_EXE_wp")),           // legacy (ADR-0124): removed in WR3
    ] {
        let alias = clean(Command::new(path)).arg("--version").output().unwrap();
        assert_eq!(alias.status.code(), Some(0), "{name}");
        let stderr = String::from_utf8(alias.stderr).unwrap();
        assert_eq!(
            stderr.lines().count(),
            1,
            "{name}: one deprecation line only: {stderr}"
        );
        assert!(
            stderr.contains(&format!("`{name}` is now `wrapt`")) && stderr.contains("WR3"),
            "{name}: {stderr}"
        );
        assert_eq!(alias.stdout, wrapt.stdout, "{name}");
    }
}

#[test]
fn the_alias_keeps_the_exit_code_of_wp() {
    for path in [env!("CARGO_BIN_EXE_harness"), env!("CARGO_BIN_EXE_wp")] {
        let out = clean(Command::new(path)).arg("nonsense").output().unwrap();
        assert_eq!(out.status.code(), Some(2));
    }
}

#[test]
fn old_environment_names_are_read_and_the_new_name_wins() {
    let env = Env::empty()
        .with_var("HARNESS_URL", "http://old.example")
        .with_var("HARNESS_FORMAT", "json")
        .with_var("WORKPLACE_FORMAT", "ndjson");
    assert_eq!(env.var("WORKPLACE_URL"), Some("http://old.example"));
    assert_eq!(env.var("WORKPLACE_FORMAT"), Some("ndjson"));
    assert_eq!(env.var("WORKPLACE_TOKEN"), None);
}

#[test]
fn three_generations_of_names_resolve_newest_first() {
    let env = Env::empty()
        .with_var("HARNESS_URL", "http://harness.example")
        .with_var("WORKPLACE_URL", "http://wrapt.example")
        .with_var("WRAPT_URL", "http://wrapt.example")
        .with_var("HARNESS_FORMAT", "json")
        .with_var("WORKPLACE_FORMAT", "ndjson")
        .with_var("HARNESS_TOKEN", "harness-token")
        .with_var("WORKPLACE_PROJECT", "");
    assert_eq!(env.var("WORKPLACE_URL"), Some("http://wrapt.example"));
    assert_eq!(env.var("WRAPT_URL"), Some("http://wrapt.example"));
    assert_eq!(env.var("HARNESS_URL"), Some("http://wrapt.example"));
    assert_eq!(env.var("WRAPT_FORMAT"), Some("ndjson"));
    assert_eq!(env.var("WRAPT_TOKEN"), Some("harness-token"));
    assert_eq!(
        env.var("WRAPT_PROJECT"),
        None,
        "an empty value is unset here"
    );
}

#[test]
fn the_process_environment_keeps_wrapt_variables() {
    let env = Env::from_vars([
        ("WRAPT_URL", "http://wrapt.example"),
        ("WORKPLACE_FORMAT", "json"),
        ("HARNESS_TOKEN", "t"),
        ("HOME", "/home/example"),
        ("UNRELATED", "dropped"),
    ]);
    assert_eq!(env.var("WRAPT_URL"), Some("http://wrapt.example"));
    assert_eq!(env.var("WRAPT_FORMAT"), Some("json"));
    assert_eq!(env.var("WRAPT_TOKEN"), Some("t"));
    assert_eq!(env.var("HOME"), Some("/home/example"));
    assert_eq!(env.var("UNRELATED"), None);
}

#[test]
fn the_sandbox_binary_override_is_read_newest_first() {
    let get = |pairs: &'static [(&'static str, &'static str)]| {
        move |n: &str| {
            pairs
                .iter()
                .find(|(k, _)| *k == n)
                .map(|(_, v)| std::ffi::OsString::from(v))
        }
    };
    let found = wrapt_cli::runner::sandbox_binary_override(get(&[
        ("HARNESS_SANDBOX_BIN", "/old"),
        ("WRAPT_SANDBOX_BIN", "/new"),
    ]));
    assert_eq!(found.as_deref(), Some(std::path::Path::new("/new")));
    let found = wrapt_cli::runner::sandbox_binary_override(get(&[("HARNESS_SANDBOX_BIN", "/old")]));
    assert_eq!(found.as_deref(), Some(std::path::Path::new("/old")));
    assert!(wrapt_cli::runner::sandbox_binary_override(get(&[])).is_none());
}

#[test]
fn the_service_names() {
    assert_eq!(SERVICE, "wrapt");
    assert_eq!(LEGACY_SERVICE, "workplace"); // legacy (ADR-0124): removed in WR3
    assert_eq!(HARNESS_SERVICE, "harness"); // legacy (ADR-0124): removed in WR3
}

/// The three services of the binary: `wrapt`, then `workplace`, then `harness`.
type Chain = MigratingStore<MemoryStore, MigratingStore<MemoryStore, MemoryStore>>;

fn chain() -> Chain {
    MigratingStore::new(
        MemoryStore::new(),
        MigratingStore::new(MemoryStore::new(), MemoryStore::new()),
    )
}

#[test]
fn credentials_only_under_workplace_are_found_copied_to_wrapt_and_the_old_removed() {
    let s = chain();
    s.legacy()
        .primary()
        .set(ORIGIN, &Secret::new("workplace-token"))
        .unwrap();
    assert_eq!(s.get(ORIGIN).unwrap().unwrap().expose(), "workplace-token");
    assert_eq!(
        s.primary().get(ORIGIN).unwrap().unwrap().expose(),
        "workplace-token"
    );
    assert!(s.legacy().primary().get(ORIGIN).unwrap().is_none());
    assert!(s.legacy().legacy().get(ORIGIN).unwrap().is_none());
}

#[test]
fn credentials_only_under_harness_reach_wrapt_and_workplace_wins_over_harness() {
    let s = chain();
    s.legacy()
        .legacy()
        .set(ORIGIN, &Secret::new("harness-token"))
        .unwrap();
    assert_eq!(s.get(ORIGIN).unwrap().unwrap().expose(), "harness-token");
    assert_eq!(
        s.primary().get(ORIGIN).unwrap().unwrap().expose(),
        "harness-token"
    );
    assert!(s.legacy().legacy().get(ORIGIN).unwrap().is_none());
    let s = chain();
    s.legacy().legacy().set(ORIGIN, &Secret::new("h")).unwrap();
    s.legacy().primary().set(ORIGIN, &Secret::new("w")).unwrap();
    assert_eq!(s.get(ORIGIN).unwrap().unwrap().expose(), "w");
}

#[test]
fn logout_clears_all_three_services() {
    let s = chain();
    s.primary().set(ORIGIN, &Secret::new("a")).unwrap();
    s.legacy().primary().set(ORIGIN, &Secret::new("b")).unwrap();
    s.legacy().legacy().set(ORIGIN, &Secret::new("c")).unwrap();
    assert!(s.delete(ORIGIN).unwrap());
    assert!(s.primary().get(ORIGIN).unwrap().is_none());
    assert!(s.legacy().primary().get(ORIGIN).unwrap().is_none());
    assert!(s.legacy().legacy().get(ORIGIN).unwrap().is_none());
}

/// A keychain that holds nothing and refuses every write.
struct RefusingStore;

impl TokenStore for RefusingStore {
    fn get(&self, _origin: &str) -> Result<Option<Secret>, wrapt_cli::exit::CliError> {
        Ok(None)
    }
    fn set(&self, _origin: &str, _token: &Secret) -> Result<(), wrapt_cli::exit::CliError> {
        Err(wrapt_cli::exit::CliError::failure("keychain is locked"))
    }
    fn delete(&self, _origin: &str) -> Result<bool, wrapt_cli::exit::CliError> {
        Ok(false)
    }
}

#[test]
fn a_failing_copy_keeps_the_old_entry() {
    let s = MigratingStore::new(RefusingStore, MemoryStore::new());
    s.legacy().set(ORIGIN, &Secret::new("old-token")).unwrap();
    assert_eq!(s.get(ORIGIN).unwrap().unwrap().expose(), "old-token");
    assert_eq!(
        s.legacy().get(ORIGIN).unwrap().unwrap().expose(),
        "old-token",
        "the old entry is removed only after the copy succeeded"
    );
}

fn store() -> MigratingStore<MemoryStore, MemoryStore> {
    MigratingStore::new(MemoryStore::new(), MemoryStore::new())
}

#[test]
fn a_token_under_the_old_service_moves_to_the_new_one() {
    let s = store();
    s.legacy().set(ORIGIN, &Secret::new("old-token")).unwrap();
    assert_eq!(s.get(ORIGIN).unwrap().unwrap().expose(), "old-token");
    assert_eq!(
        s.primary().get(ORIGIN).unwrap().unwrap().expose(),
        "old-token"
    );
    assert!(s.legacy().get(ORIGIN).unwrap().is_none());
}

#[test]
fn a_token_under_the_new_service_wins() {
    let s = store();
    s.legacy().set(ORIGIN, &Secret::new("old-token")).unwrap();
    s.primary().set(ORIGIN, &Secret::new("new-token")).unwrap();
    assert_eq!(s.get(ORIGIN).unwrap().unwrap().expose(), "new-token");
}

#[test]
fn nothing_anywhere_is_none() {
    assert!(store().get(ORIGIN).unwrap().is_none());
}

#[test]
fn logout_deletes_both() {
    let s = store();
    s.legacy().set(ORIGIN, &Secret::new("old")).unwrap();
    s.primary().set(ORIGIN, &Secret::new("new")).unwrap();
    assert!(s.delete(ORIGIN).unwrap());
    assert!(s.primary().get(ORIGIN).unwrap().is_none());
    assert!(s.legacy().get(ORIGIN).unwrap().is_none());
    assert!(!s.delete(ORIGIN).unwrap());
}

#[test]
fn login_writes_the_new_service_and_drops_the_old_entry() {
    let s = store();
    s.legacy().set(ORIGIN, &Secret::new("stale")).unwrap();
    s.set(ORIGIN, &Secret::new("fresh")).unwrap();
    assert_eq!(s.primary().get(ORIGIN).unwrap().unwrap().expose(), "fresh");
    assert!(s.legacy().get(ORIGIN).unwrap().is_none());
}

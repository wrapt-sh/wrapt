//! The local install creates its own integrations key:
//! the gate, the file's place, the host runner's protected paths, and the owner's case end to end
//! (connect Granola, restart, the stored credential still opens). The end-to-end test needs
//! `WRAPT_TEST_DATABASE_URL`; the rest do not.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::path::{Path, PathBuf};

use serde_json::json;
use support::integrations::Api;
use support::{config_from_dir, temp_config_dir};
use wrapt_app::config::AppConfig;
use wrapt_app::local_key::{FILE_NAME, apply_with};
use wrapt_app::relocation::keys::KeyValues;
use wrapt_core::Ctx;
use wrapt_integrations_api::granola::GranolaNoteRead;
use wrapt_integrations_granola::fake::{FakeGranola, Fixtures, ids};
use wrapt_sandbox::host::policy::{ProtectedPaths, check_paths};

const DUMMY_DB: &str = "postgres://u:pw-3@db.example/wrapt";
const PEPPER: &str = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=";
const CATALOG: &str = "/api/v1/integrations/catalog";
const CONNECT: &str = "/api/v1/integrations/connections:connect";

fn development(dir: &Path, settings: &[(&str, &str)]) -> AppConfig {
    config_from_dir(dir, DUMMY_DB, settings)
}

fn key_file(dir: &Path) -> PathBuf {
    dir.join(FILE_NAME)
}

fn dev_dir() -> tempfile::TempDir {
    temp_config_dir(&["default", "development"])
}

#[test]
fn development_on_the_host_without_a_key_creates_one_in_the_config_dir() {
    let dir = dev_dir();
    let mut config = development(dir.path(), &[]);
    assert!(config.integrations.master_key().is_none());
    let path = apply_with(&mut config, Some(false)).unwrap().unwrap();
    assert_eq!(path, key_file(dir.path()));
    let text = std::fs::read_to_string(&path).unwrap();
    let configured = config.integrations.local_master_key.as_ref().unwrap();
    assert_eq!(configured.expose(), text.trim());
    assert!(config.integrations.master_key().is_some());
    // Another start reads the same key.
    let mut again = development(dir.path(), &[]);
    apply_with(&mut again, Some(false)).unwrap().unwrap();
    assert_eq!(
        again
            .integrations
            .local_master_key
            .as_ref()
            .unwrap()
            .expose(),
        configured.expose()
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
}

#[test]
fn a_configured_key_wins_and_no_file_is_created() {
    let dir = dev_dir();
    let configured = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=";
    let mut config = development(
        dir.path(),
        &[("WRAPT__INTEGRATIONS__LOCAL_MASTER_KEY", configured)],
    );
    assert_eq!(apply_with(&mut config, Some(false)).unwrap(), None);
    assert_eq!(
        config
            .integrations
            .local_master_key
            .as_ref()
            .unwrap()
            .expose(),
        configured
    );
    assert!(!key_file(dir.path()).exists());
}

#[test]
fn selfhost_never_creates_a_key() {
    let dir = temp_config_dir(&["default", "selfhost"]);
    let mut config = config_from_dir(
        dir.path(),
        DUMMY_DB,
        &[
            ("WRAPT_ENV", "selfhost"),
            ("WRAPT__MIGRATOR__URL", "postgres://m:pw-4@db.example/wrapt"),
            ("WRAPT__PRIVACY__PEPPER", PEPPER),
            ("WRAPT__IDENTITY__PUBLIC_ORIGIN", "http://localhost:8080"),
            ("WRAPT__HTTP__APP_ORIGIN", "http://localhost:8080"),
        ],
    );
    assert!(config.is_selfhost());
    assert_eq!(apply_with(&mut config, Some(false)).unwrap(), None);
    assert!(config.integrations.local_master_key.is_none());
    assert!(!key_file(dir.path()).exists());
}

#[test]
fn a_container_or_an_unknown_host_never_creates_a_key() {
    for facts in [Some(true), None] {
        let dir = dev_dir();
        let mut config = development(dir.path(), &[]);
        assert_eq!(apply_with(&mut config, facts).unwrap(), None);
        assert!(config.integrations.local_master_key.is_none());
        assert!(!key_file(dir.path()).exists());
    }
}

#[cfg(unix)]
#[test]
fn a_config_dir_the_process_cannot_write_runs_unconfigured() {
    use std::os::unix::fs::PermissionsExt;

    /// Restores write access so the temporary directory can be removed.
    struct Restore(PathBuf);
    impl Drop for Restore {
        fn drop(&mut self) {
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o700));
        }
    }

    let dir = dev_dir();
    let mut config = development(dir.path(), &[]);
    let _restore = Restore(dir.path().to_path_buf());
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o500)).unwrap();
    let probe = dir.path().join("probe");
    if std::fs::write(&probe, b"x").is_ok() {
        // Running as root: a read-only directory still accepts writes.
        std::fs::remove_file(&probe).unwrap();
        return;
    }
    assert_eq!(apply_with(&mut config, Some(false)).unwrap(), None);
    assert!(config.integrations.local_master_key.is_none());
    assert!(!key_file(dir.path()).exists());
    let leftovers: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains("integrations-master"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

#[test]
fn a_malformed_key_file_refuses_the_start_and_is_left_alone() {
    let dir = dev_dir();
    let content = "not-a-key-secretcontent";
    std::fs::write(key_file(dir.path()), content).unwrap();
    let mut config = development(dir.path(), &[]);
    let message = apply_with(&mut config, Some(false)).unwrap_err();
    assert!(
        message.contains(&key_file(dir.path()).display().to_string()),
        "{message}"
    );
    assert!(!message.contains(content), "{message}");
    assert!(config.integrations.local_master_key.is_none());
    assert_eq!(
        std::fs::read_to_string(key_file(dir.path())).unwrap(),
        content
    );
}

#[test]
fn the_key_sits_where_the_host_runner_protects_and_beside_no_run_root() {
    let dir = dev_dir();
    let mut config = development(dir.path(), &[]);
    let path = apply_with(&mut config, Some(false)).unwrap().unwrap();
    let key_dir = path.parent().unwrap().to_path_buf();
    assert_eq!(
        key_dir.canonicalize().unwrap(),
        dir.path().canonicalize().unwrap()
    );
    let protected = ProtectedPaths {
        config_dir: Some(key_dir.clone()),
        ..ProtectedPaths::default()
    };
    assert!(check_paths(std::slice::from_ref(&key_dir), &protected).is_err());
    let parent = key_dir.parent().unwrap().to_path_buf();
    assert!(check_paths(&[parent], &protected).is_err());
    let run_root = std::env::current_dir().unwrap().join("var").join("runner");
    assert!(check_paths(&[run_root], &protected).is_ok());
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn the_owners_install_connects_granola_and_still_opens_it_after_a_restart() {
    let fake = FakeGranola::start(Fixtures::load_default()).await;
    let dir = dev_dir();
    let test = wrapt_testkit::TestDb::new().await.unwrap();
    support::grant_platform_roles(&test).await;
    let url = test.url_with_password();
    let base_url = fake.base_url();
    let settings = [("WRAPT__INTEGRATIONS__GRANOLA__BASE_URL", base_url.as_str())];

    // First start: no key anywhere, so the server creates one.
    let mut config = config_from_dir(dir.path(), &url, &settings);
    assert!(config.integrations.master_key().is_none());
    let path = apply_with(&mut config, Some(false)).unwrap().unwrap();
    let key_bytes = std::fs::read(&path).unwrap();
    assert!(KeyValues::from_config(&config).configured("integrations_master_key"));
    let first = support::realtime::app_from_config(test, config, true).await;
    let api = Api::from_app(first).await;

    let (status, _, catalog) = api.call(Some(&api.maya), "GET", CATALOG, None).await;
    assert_eq!(status, 200, "{catalog}");
    let configured = |id: &str| {
        catalog
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["id"] == id)
            .unwrap_or_else(|| panic!("{id} is not in the catalog"))["configured"]
            .clone()
    };
    assert_eq!(configured("granola"), true, "{catalog}");
    assert_eq!(configured("github"), false, "{catalog}");
    assert_eq!(configured("google"), false, "{catalog}");

    let body = json!({
        "provider": "granola",
        "scope_kind": "org",
        "config": {"folder_id": ids::WRAPT_FOLDER},
        "secrets": {"api_key": fake.api_key()},
    });
    let (status, _, connected) = api
        .call(Some(&api.maya), "POST", CONNECT, Some(&body))
        .await;
    assert_eq!(status, 200, "{connected}");

    // Restart: the app goes away, the database stays, the configuration is loaded again.
    let support::TestApp { test, app, clock } = api.t;
    drop(app);
    drop(clock);
    let mut config = config_from_dir(dir.path(), &url, &settings);
    assert!(config.integrations.master_key().is_none());
    let again = apply_with(&mut config, Some(false)).unwrap().unwrap();
    assert_eq!(again, path);
    assert_eq!(
        std::fs::read(&path).unwrap(),
        key_bytes,
        "the key is unchanged"
    );
    assert!(KeyValues::from_config(&config).configured("integrations_master_key"));
    let second = support::realtime::app_from_config(test, config, false).await;

    let system = Ctx::system("test", second.clock.clone());
    match second
        .app
        .platform
        .granola_notes()
        .note(&system, ids::NORTHWIND_1)
        .await
        .unwrap()
    {
        GranolaNoteRead::Found(note) => assert_eq!(note.id, ids::NORTHWIND_1),
        other => panic!("the stored credential did not open: {other:?}"),
    }
}

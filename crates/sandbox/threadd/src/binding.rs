//! Binding files for hooks, git and the workspace, independent of the console tunnel.

use crate::{Error, Settings, protocol::ThreadBinding, socket};
use serde_json::Value;
use std::path::Path;

/// The latest binding, including fields a later task group may need.
#[derive(Clone)]
pub struct Binding {
    /// Fields G4a/G5 read locally.
    pub fields: ThreadBinding,
    /// Full binding as received. Never log it.
    pub raw: Value,
    /// Clone URLs supplied alongside the binding, retained for G6.
    pub repo_urls: Value,
}

/// Recursively remove secret-named object fields, including those nested in arrays.
#[must_use]
pub fn without_secrets(value: &Value) -> Value {
    match value {
        Value::Object(m) => Value::Object(
            m.iter()
                .filter(|(key, _)| {
                    let key = key.to_ascii_lowercase();
                    !["token", "secret", "password"]
                        .iter()
                        .any(|needle| key.contains(needle))
                })
                .map(|(k, v)| (k.clone(), without_secrets(v)))
                .collect(),
        ),
        Value::Array(a) => Value::Array(a.iter().map(without_secrets).collect()),
        _ => value.clone(),
    }
}

pub(crate) fn apply(settings: &Settings, binding: &Binding) -> Result<(), Error> {
    let owner = socket::dev_owner()?;
    let home = settings.data_root.join("home");
    let context_dir = settings.data_root.join("workspace/.wrapt");
    std::fs::create_dir_all(&home)?;
    std::fs::create_dir_all(&context_dir)?;
    for (key, value) in [
        ("user.name", &binding.fields.owner.display_name),
        ("user.email", &binding.fields.owner.git_email),
        // The `commit-msg` hook of the image adds `Wrapt-Thread: <key>` (SV3 D22).
        ("harness.thread", &binding.fields.thread),
    ] {
        let result = std::process::Command::new("git")
            .arg("config")
            .arg("--file")
            .arg(home.join(".gitconfig"))
            .arg("--")
            .arg(key)
            .arg(value)
            .output()?;
        if !result.status.success() {
            return Err(Error::Message("cannot set binding git identity".into()));
        }
    }
    let context = context_dir.join("CONTEXT.md");
    if let Some((uid, gid)) = owner {
        for path in [
            &home,
            &home.join(".gitconfig"),
            &settings.data_root.join("workspace"),
            &context_dir,
        ] {
            own(path, uid, gid)?;
        }
    }
    // After the ownership transfer: the write happens as the dev user, never as root (PL6-F1).
    crate::harness::home_write(&context, binding.fields.context_md.as_bytes(), 0o644)?;
    if !binding.fields.harnesses.is_empty() {
        // A new binding rewrote the document; the harness sections are added again.
        crate::harness::apply_context(&context, &binding.fields.harnesses)?;
    }
    socket::atomic_write(
        &settings.thread_json,
        &serde_json::to_vec(&without_secrets(&binding.raw))
            .map_err(|_| Error::Message("invalid binding".into()))?,
        0o644,
    )?;
    Ok(())
}

fn own(path: &Path, uid: u32, gid: u32) -> Result<(), Error> {
    std::os::unix::fs::chown(path, Some(uid), Some(gid))?;
    Ok(())
}

#[cfg(test)]
mod order_tests {
    /// As root the harness context is written by a child running as dev, which cannot create a
    /// file in a directory that still belongs to root: the ownership transfer must come first.
    /// Root and dev identities cannot be faked in a unit test, so the order is pinned here.
    #[test]
    fn the_harness_context_is_written_after_the_ownership_transfer() {
        let source = include_str!("binding.rs");
        let body = &source[source.find("pub(crate) fn apply").unwrap()..];
        let own_loop = body.find("own(path, uid, gid)?;").unwrap();
        let harness = body.find("crate::harness::apply_context(").unwrap();
        let base = body.find("crate::harness::home_write(").unwrap();
        assert!(own_loop < base && base < harness);
    }
}

#[cfg(test)]
mod symlink_tests {
    use super::*;
    use serde_json::json;

    fn binding() -> Binding {
        let raw = json!({"schema":1,"thread":"TH-1","sandbox":"sb","generation":1,"resume":false,
            "owner":{"display_name":"Ada Example","git_email":"ada@example.test"},
            "agent":"claude","model":"m","autonomy":"autonomous","driver":"chat",
            "repos":[],"context_md":"# Goal\n"});
        Binding {
            fields: serde_json::from_value(raw.clone()).unwrap(),
            raw,
            repo_urls: json!({}),
        }
    }

    fn settings(root: &Path) -> Settings {
        Settings {
            data_root: root.join("data"),
            thread_json: root.join("run/thread.json"),
            ..Settings::default()
        }
    }

    #[test]
    fn the_context_is_written_normally() {
        let root = tempfile::tempdir().unwrap();
        apply(&settings(root.path()), &binding()).unwrap();
        let written = std::fs::read_to_string(root.path().join("data/workspace/.wrapt/CONTEXT.md"));
        assert_eq!(written.unwrap(), "# Goal\n");
    }

    #[test]
    fn a_planted_symlink_at_the_context_or_its_directory_is_not_followed() {
        let root = tempfile::tempdir().unwrap();
        let outside = root.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        let victim = outside.join("CONTEXT.md");
        std::fs::write(&victim, "untouched").unwrap();
        let workspace = root.path().join("data/workspace");
        std::fs::create_dir_all(workspace.join(".wrapt")).unwrap();
        std::os::unix::fs::symlink(&victim, workspace.join(".wrapt/CONTEXT.md")).unwrap();
        assert!(apply(&settings(root.path()), &binding()).is_err());
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "untouched");
        std::fs::remove_dir_all(workspace.join(".wrapt")).unwrap();
        std::os::unix::fs::symlink(&outside, workspace.join(".wrapt")).unwrap();
        std::fs::remove_file(&victim).unwrap();
        assert!(apply(&settings(root.path()), &binding()).is_err());
        assert!(!victim.exists());
    }
}

//! A Codex login shared by every thread of a host runner (ADR-0054 "Amendment (2026-12-09)").
//!
//! On a host runner every thread is a process of one account on one machine, like `codex` in
//! several terminals, which share `~/.codex/auth.json`. With `--codex-auth-shared-dir` threadd
//! keeps one `auth.json` per login (credential and login revision) in that directory, on the
//! runner's memory volume, and makes `--codex-auth-path` a link to it. Codex reloads the file
//! before it refreshes and after a refused refresh, so one file never goes stale the way
//! per-thread copies do.
//!
//! threadd never writes a login file a Codex process may be using: while the file has a live
//! holder a new thread only joins it ([`publish`]); it is written (newest wins, [`replaces`])
//! only when nobody holds it.
//!
//! Layout of a login directory (`<root>/<credential hash>-r<revision>`, 0700): `auth.json` (0600),
//! `auth.lock` (the lock every threadd of the runner takes to publish or release; Codex does not
//! take it), `holders/<h>`, a link to each holding thread's own `--codex-auth-path`, and
//! `newest.json`, which the last holder leaves when it removes the file: the removed pair's
//! access-token `exp` and `last_refresh` only, no credential. A delivery older than that is not
//! used to seed the file at once ([`Published::Older`]): the core is asked again. Nothing here
//! logs content.

use std::{
    fs::{self, File, OpenOptions, TryLockError},
    io,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use base64::Engine as _;
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::secret_file;

/// How long a publish or release waits for another threadd's lock.
const LOCK_WAIT: Duration = Duration::from_secs(2);
const LOCK_POLL: Duration = Duration::from_millis(10);

fn hex32(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .take(16)
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The directory of one login: the credential (a fixed-shape name whatever its id) and the
/// login revision of the delivery. An administrator's new login has a new revision, so a late
/// delivery of the previous one never touches the new one's file.
#[must_use]
pub fn login_dir(root: &Path, credential_id: &str, login_revision: u64) -> PathBuf {
    root.join(format!("{}-r{login_revision}", hex32(credential_id)))
}

fn holder_name(own: &Path) -> String {
    hex32(&own.to_string_lossy())
}

/// What [`publish`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Published {
    /// The thread's link points at the login's file.
    Linked,
    /// Nothing was changed: nobody holds the login, its file is gone, and the delivery is older
    /// than the pair the last holder removed. Ask the core again; it holds the newer pair once
    /// that holder's write-back landed (its release barrier flushes it before the removal).
    Older,
}

/// The access token's JWT `exp` (seconds), decoded without a signature check.
fn access_token_exp(doc: &Value) -> Option<i64> {
    let token = doc.pointer("/tokens/access_token")?.as_str()?;
    let middle = token.split('.').nth(1)?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(middle.trim_end_matches('='))
        .ok()?;
    let claims: Value = serde_json::from_slice(&bytes).ok()?;
    let exp = claims.get("exp")?;
    #[allow(clippy::cast_possible_truncation)]
    exp.as_i64().or_else(|| exp.as_f64().map(|f| f as i64))
}

fn last_refresh(doc: &Value) -> Option<jiff::Timestamp> {
    doc.get("last_refresh")?.as_str()?.parse().ok()
}

/// Whether `new` is newer than `old`: `Some(true)` newer, `Some(false)` known to be not newer
/// (older or as new), `None` when nothing tells. The access token's `exp` decides first (OpenAI
/// stamps it at every refresh); on a tie or where one side lacks it, `last_refresh` (Codex writes
/// it at every login and refresh). The core has the same rule (`pool::freshness::codex_newer`).
#[must_use]
pub fn newer(new: &str, old: &str) -> Option<bool> {
    newer_stamp(&Stamp::of(new)?, &Stamp::of(old)?)
}

/// The age of a pair: its access token's `exp` and its `last_refresh`. Not a credential.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct Stamp {
    exp: Option<i64>,
    last_refresh: Option<jiff::Timestamp>,
}

impl Stamp {
    fn of(doc: &str) -> Option<Self> {
        let doc = serde_json::from_str::<Value>(doc)
            .ok()
            .filter(Value::is_object)?;
        Some(Self {
            exp: access_token_exp(&doc),
            last_refresh: last_refresh(&doc),
        })
    }
}

fn newer_stamp(new: &Stamp, old: &Stamp) -> Option<bool> {
    let (new_exp, old_exp) = (new.exp, old.exp);
    if let (Some(a), Some(b)) = (new_exp, old_exp)
        && a != b
    {
        return Some(a > b);
    }
    let (new_at, old_at) = (new.last_refresh, old.last_refresh);
    if let (Some(a), Some(b)) = (new_at, old_at)
        && a != b
    {
        return Some(a > b);
    }
    let comparable =
        (new_exp.is_some() && old_exp.is_some()) || (new_at.is_some() && old_at.is_some());
    comparable.then_some(false)
}

/// The account of an `auth.json`: `tokens.account_id`, else the API key.
fn account(doc: &str) -> Option<String> {
    let v: Value = serde_json::from_str(doc).ok()?;
    let text = |p: &str| {
        v.pointer(p)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    text("/tokens/account_id").or_else(|| text("/OPENAI_API_KEY"))
}

/// Whether a delivery replaces a login file **nobody holds**: when there is none, it is not an
/// `auth.json` of an account, it is of another account, or it is not known to be at least as
/// new as the delivery.
#[must_use]
pub fn replaces(current: Option<&str>, delivery: &str) -> bool {
    let Some(current) = current else {
        return true;
    };
    if current == delivery {
        return false;
    }
    match (account(current), account(delivery)) {
        (None, _) => return true,
        (Some(a), Some(b)) if a != b => return true,
        _ => {}
    }
    newer(delivery, current) != Some(false)
}

fn private_dir(path: &Path) -> io::Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    if let Some((uid, gid)) = crate::socket::dev_owner()? {
        std::os::unix::fs::chown(path, Some(uid), Some(gid))?;
    }
    Ok(())
}

/// The root must exist already, as a directory and not a link: the runner made it on memory.
/// threadd never creates it, so a missing volume can never lead to a write on disk.
fn check_root(root: &Path) -> io::Result<()> {
    if fs::symlink_metadata(root)?.is_dir() {
        Ok(())
    } else {
        Err(io::Error::other(
            "the shared Codex login directory is not a directory",
        ))
    }
}

fn lock(dir: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(dir.join("auth.lock"))?;
    let until = Instant::now() + LOCK_WAIT;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(TryLockError::WouldBlock) if Instant::now() < until => {
                std::thread::sleep(LOCK_POLL);
            }
            Err(TryLockError::WouldBlock) => {
                return Err(io::Error::other("the shared Codex login stayed locked"));
            }
            Err(TryLockError::Error(e)) => return Err(e),
        }
    }
}

/// Replaces `path` with a symlink to `target`, atomically (a new link renamed over it).
fn link(path: &Path, target: &Path) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("link has no parent"))?;
    let tmp = parent.join(format!(".link-{}", uuid::Uuid::new_v4()));
    std::os::unix::fs::symlink(target, &tmp)?;
    let result = fs::rename(&tmp, path);
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// A holder is live while its thread's own link still points at this login's file.
fn live(holder: &Path, file: &Path) -> bool {
    fs::read_link(holder)
        .and_then(fs::read_link)
        .is_ok_and(|target| target == file)
}

/// Removes dead holders; returns how many live ones remain.
fn prune(holders: &Path, file: &Path) -> usize {
    let Ok(entries) = fs::read_dir(holders) else {
        return 0;
    };
    let mut alive = 0;
    for entry in entries.flatten() {
        let path = entry.path();
        if live(&path, file) {
            alive += 1;
        } else {
            let _ = fs::remove_file(&path);
        }
    }
    alive
}

/// Publishes a delivered login for this thread: `own` (its `--codex-auth-path`) becomes a link
/// to the login's file, and the thread a holder of it.
///
/// While another thread holds the file, a Codex process may be refreshing it, so it is joined
/// as it is: never read, compared or written. When nobody holds it, the delivery seeds it
/// unless the file is at least as new ([`replaces`]); when the file is gone, unless the delivery
/// is older than the pair the last holder removed ([`Published::Older`]), which `accept_older`
/// overrides (the core answered the older pair again and again: its newer write-back was lost).
///
/// # Errors
/// The root is missing, the lock stayed taken, or a file operation failed.
pub fn publish(
    root: &Path,
    credential_id: &str,
    login_revision: u64,
    delivery: &str,
    own: &Path,
    accept_older: bool,
) -> io::Result<Published> {
    check_root(root)?;
    let dir = login_dir(root, credential_id, login_revision);
    private_dir(&dir)?;
    let _lock = lock(&dir)?;
    let file = dir.join("auth.json");
    let holders = dir.join("holders");
    private_dir(&holders)?;
    if prune(&holders, &file) == 0 {
        let current = match fs::read_to_string(&file) {
            Ok(text) => Some(text),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            // Not UTF-8: not an auth.json.
            Err(e) if e.kind() == io::ErrorKind::InvalidData => Some(String::new()),
            Err(e) => return Err(e),
        };
        if current.is_none() && !accept_older && older_than_removed(&dir, delivery) {
            return Ok(Published::Older);
        }
        if replaces(current.as_deref(), delivery) {
            secret_file::write(&file, delivery.as_bytes(), true)?;
        }
    }
    link(&holders.join(holder_name(own)), own)?;
    private_dir(
        own.parent()
            .ok_or_else(|| io::Error::other("credential path has no parent"))?,
    )?;
    link(own, &file)?;
    Ok(Published::Linked)
}

const NEWEST: &str = "newest.json";

/// Whether `delivery` is known to be older than the pair the last holder removed.
fn older_than_removed(dir: &Path, delivery: &str) -> bool {
    let removed = fs::read(dir.join(NEWEST))
        .ok()
        .and_then(|b| serde_json::from_slice::<Stamp>(&b).ok());
    match (removed, Stamp::of(delivery)) {
        (Some(removed), Some(delivery)) => newer_stamp(&removed, &delivery) == Some(true),
        _ => false,
    }
}

/// Records the age of the pair about to be removed (no credential), replacing an older record.
fn remember_removed(dir: &Path, file: &Path) -> io::Result<()> {
    let Some(stamp) = fs::read_to_string(file).ok().and_then(|t| Stamp::of(&t)) else {
        return Ok(());
    };
    if stamp.exp.is_none() && stamp.last_refresh.is_none() {
        return Ok(());
    }
    let json = serde_json::to_vec(&stamp).map_err(io::Error::other)?;
    secret_file::write(&dir.join(NEWEST), &json, true)
}

/// Releases this thread's hold once its own link is gone: the login's file is removed when no
/// live holder remains. A login directory that does not exist (the volume is gone) is released.
///
/// # Errors
/// The lock stayed taken, or the file could not be removed.
pub fn release(
    root: &Path,
    credential_id: &str,
    login_revision: u64,
    own: &Path,
) -> io::Result<()> {
    let dir = login_dir(root, credential_id, login_revision);
    if !dir.is_dir() {
        return Ok(());
    }
    let _lock = lock(&dir)?;
    let file = dir.join("auth.json");
    let holders = dir.join("holders");
    let _ = fs::remove_file(holders.join(holder_name(own)));
    if prune(&holders, &file) == 0 {
        remember_removed(&dir, &file)?;
        secret_file::remove(&file)?;
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::{newer, replaces};
    use base64::Engine as _;
    use serde_json::json;

    fn doc(account: &str, exp: Option<i64>, last_refresh: Option<&str>) -> String {
        let part = |v: serde_json::Value| {
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(v.to_string())
        };
        let access = exp.map_or_else(
            || "opaque-fictional".to_owned(),
            |e| {
                format!(
                    "{}.{}.sig",
                    part(json!({"alg": "none"})),
                    part(json!({"exp": e}))
                )
            },
        );
        let mut v = json!({"tokens": {"account_id": account, "access_token": access}});
        if let Some(t) = last_refresh {
            v["last_refresh"] = json!(t);
        }
        v.to_string()
    }

    #[test]
    fn freshness_follows_the_expiry_then_the_last_refresh() {
        let a = doc("acct", Some(100), Some("2026-12-09T12:00:00Z"));
        let later = doc("acct", Some(200), Some("2026-12-09T11:00:00Z"));
        assert_eq!(newer(&later, &a), Some(true));
        assert_eq!(newer(&a, &later), Some(false));
        let same_exp_later_refresh = doc("acct", Some(100), Some("2026-12-09T13:00:00Z"));
        assert_eq!(newer(&same_exp_later_refresh, &a), Some(true));
        let opaque = doc("acct", None, Some("2026-12-09T14:00:00Z"));
        assert_eq!(newer(&opaque, &a), Some(true));
        assert_eq!(newer(&a, &a), Some(false));
        let key = json!({"OPENAI_API_KEY": "sk-fictional"}).to_string();
        assert_eq!(newer(&key, &a), None);
        assert_eq!(newer("not json", &a), None);
    }

    #[test]
    fn a_free_file_is_replaced_unless_at_least_as_new_and_of_the_same_account() {
        let delivery = doc("acct", Some(200), None);
        assert!(replaces(None, &delivery));
        assert!(!replaces(Some(&delivery), &delivery));
        assert!(!replaces(Some(&doc("acct", Some(300), None)), &delivery));
        assert!(!replaces(Some(&doc("acct", Some(200), None)), &delivery));
        assert!(replaces(Some(&doc("acct", Some(100), None)), &delivery));
        assert!(replaces(Some(&doc("other", Some(300), None)), &delivery));
        assert!(replaces(Some("{\"tok"), &delivery));
        let key = json!({"OPENAI_API_KEY": "sk-fictional"}).to_string();
        let key2 = json!({"OPENAI_API_KEY": "sk-other"}).to_string();
        assert!(replaces(Some(&key), &key2));
    }
}

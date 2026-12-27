//! The local install's integrations master key file (plan `2026-12-08-integrations-local-key`).
//!
//! The file holds the base64 of 32 random bytes and a newline, the same format as
//! `[integrations] local_master_key`. The composition root decides when and where to use it.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::config::MASTER_KEY_BYTES;

use wrapt_config::Secret;

/// A key read from or written to the key file.
#[derive(Debug)]
pub struct LocalKey {
    /// The base64 key, redacted in `Debug`.
    pub value: Secret,
    /// Whether this call created the file.
    pub created: bool,
}

/// Why the key file could not be used. Messages name the path, never the content.
#[derive(Debug, thiserror::Error)]
pub enum LocalKeyError {
    /// The file exists but is not a valid key. It is never overwritten.
    #[error(
        "the integrations key file {path} is not a valid key; restore it from a backup, or delete it and reconnect every integration",
        path = .path.display()
    )]
    Malformed {
        /// The key file.
        path: PathBuf,
    },
    /// The file or its directory could not be read or created.
    #[error("the integrations key file {path} cannot be used: {source}", path = .path.display())]
    Io {
        /// The key file.
        path: PathBuf,
        /// The underlying error.
        #[source]
        source: std::io::Error,
    },
}

/// Temporary files are named `<TEMPORARY_PREFIX><uuid><TEMPORARY_SUFFIX>`; the key's own name
/// never matches.
const TEMPORARY_PREFIX: &str = ".integrations-master.key.";
const TEMPORARY_SUFFIX: &str = ".tmp";

/// A start holds its temporary file for milliseconds; one older than this was left by a start that
/// stopped between writing and removing it.
const STALE_TEMPORARY: Duration = Duration::from_secs(10 * 60);

/// Read the key at `path`, or create it when the file is missing. Then remove the stale temporary
/// files beside it: one may be a copy of the key.
///
/// # Errors
/// [`LocalKeyError::Malformed`] when the file is not a 32-byte base64 key, and
/// [`LocalKeyError::Io`] when the file or its directory cannot be read or created.
pub fn load_or_create(path: &Path) -> Result<LocalKey, LocalKeyError> {
    let key = read_or_create(path)?;
    remove_stale_temporaries(
        path.parent()
            .filter(|d| !d.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new(".")),
    );
    Ok(key)
}

fn read_or_create(path: &Path) -> Result<LocalKey, LocalKeyError> {
    let io = |source| LocalKeyError::Io {
        path: path.to_path_buf(),
        source,
    };
    match read_existing(path) {
        Ok(value) => {
            return Ok(LocalKey {
                value,
                created: false,
            });
        }
        Err(LocalKeyError::Io { source, .. }) if source.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        create_dir(dir).map_err(io)?;
    }
    let value = generate().map_err(io)?;
    let dir = path.parent().filter(|d| !d.as_os_str().is_empty());
    let tmp = dir.unwrap_or_else(|| Path::new(".")).join(temporary_name());
    let written = write_private(&tmp, &format!("{value}\n"));
    let linked = written.and_then(|()| std::fs::hard_link(&tmp, path));
    let _ = std::fs::remove_file(&tmp);
    match linked {
        Ok(()) => Ok(LocalKey {
            value: Secret::new(value),
            created: true,
        }),
        // Another process published its key first: use it.
        Err(e) if e.kind() == ErrorKind::AlreadyExists => Ok(LocalKey {
            value: read_existing(path)?,
            created: false,
        }),
        Err(e) => Err(io(e)),
    }
}

/// The temporary file a start writes beside the key before publishing it.
fn temporary_name() -> String {
    format!(
        "{TEMPORARY_PREFIX}{}{TEMPORARY_SUFFIX}",
        uuid::Uuid::now_v7()
    )
}

/// Remove the temporary files in `dir` older than [`STALE_TEMPORARY`]. A younger one may belong to
/// a start in progress, and the key never matches the name. Failures are logged and skipped.
fn remove_stale_temporaries(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let temporary = name.to_str().is_some_and(|n| {
            n.len() > TEMPORARY_PREFIX.len() + TEMPORARY_SUFFIX.len()
                && n.starts_with(TEMPORARY_PREFIX)
                && n.ends_with(TEMPORARY_SUFFIX)
        });
        if !temporary || !entry.file_type().is_ok_and(|t| t.is_file()) {
            continue;
        }
        // The age is the filesystem's: the file's mtime against the system clock. This runs at
        // startup, before a Ctx and its Clock exist.
        let stale = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|modified| modified.elapsed().ok())
            .is_some_and(|age| age > STALE_TEMPORARY);
        if !stale {
            continue;
        }
        let path = entry.path();
        match std::fs::remove_file(&path) {
            Ok(()) => tracing::info!(
                path = %path.display(),
                "removed a stale temporary integrations key file"
            ),
            Err(e) => tracing::warn!(
                path = %path.display(),
                error = %e,
                "a stale temporary integrations key file could not be removed"
            ),
        }
    }
}

/// Read and validate an existing key file; tighten its mode when others can read it.
fn read_existing(path: &Path) -> Result<Secret, LocalKeyError> {
    let io = |source| LocalKeyError::Io {
        path: path.to_path_buf(),
        source,
    };
    let bytes = std::fs::read(path).map_err(io)?;
    let malformed = || LocalKeyError::Malformed {
        path: path.to_path_buf(),
    };
    let text = std::str::from_utf8(&bytes).map_err(|_| malformed())?;
    if crate::config::decode_master_key(text).is_none() {
        return Err(malformed());
    }
    #[cfg(unix)]
    tighten(path);
    Ok(Secret::new(text.trim()))
}

#[cfg(unix)]
fn tighten(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let Ok(meta) = std::fs::metadata(path) else {
        return;
    };
    if meta.permissions().mode() & 0o077 != 0 {
        match std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)) {
            Ok(()) => tracing::warn!(
                path = %path.display(),
                "the integrations key file was readable by others; its mode is now 0600"
            ),
            Err(e) => tracing::warn!(
                path = %path.display(),
                error = %e,
                "the integrations key file is readable by others and its mode could not be tightened"
            ),
        }
    }
}

fn create_dir(dir: &Path) -> std::io::Result<()> {
    if dir.is_dir() {
        return Ok(());
    }
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir)
}

fn generate() -> std::io::Result<String> {
    use base64::Engine as _;
    let mut key = [0u8; MASTER_KEY_BYTES];
    aws_lc_rs::rand::fill(&mut key)
        .map_err(|_| std::io::Error::other("the system random generator failed"))?;
    let text = base64::engine::general_purpose::STANDARD.encode(key);
    zeroize::Zeroize::zeroize(&mut key);
    Ok(text)
}

fn write_private(path: &Path, content: &str) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(content.as_bytes())?;
    file.sync_all()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    struct Dir(PathBuf);

    impl Dir {
        fn new() -> Self {
            Self(std::env::temp_dir().join(format!("wrapt-local-key-{}", uuid::Uuid::now_v7())))
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[cfg(unix)]
    fn mode(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn a_missing_file_is_created_private_with_a_valid_key() {
        let dir = Dir::new();
        let path = dir.0.join("conf").join("integrations-master.key");
        let key = load_or_create(&path).unwrap();
        assert!(key.created);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.ends_with('\n'));
        let decoded = crate::config::decode_master_key(&text).unwrap();
        assert_eq!(decoded.len(), MASTER_KEY_BYTES);
        assert_eq!(key.value.expose(), text.trim());
        #[cfg(unix)]
        {
            assert_eq!(mode(&path), 0o600);
            assert_eq!(mode(path.parent().unwrap()), 0o700);
        }
    }

    #[test]
    fn a_second_call_returns_the_same_key_and_changes_nothing() {
        let dir = Dir::new();
        let path = dir.0.join("integrations-master.key");
        let first = load_or_create(&path).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        let second = load_or_create(&path).unwrap();
        assert!(first.created);
        assert!(!second.created);
        assert_eq!(first.value.expose(), second.value.expose());
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
    }

    #[test]
    fn malformed_content_is_refused_by_name_and_left_alone() {
        use base64::Engine as _;
        let short = base64::engine::general_purpose::STANDARD.encode([7u8; 16]);
        for content in ["not-base64-@@@-secretcontent", short.as_str(), ""] {
            let dir = Dir::new();
            std::fs::create_dir_all(&dir.0).unwrap();
            let path = dir.0.join("integrations-master.key");
            std::fs::write(&path, content).unwrap();
            let err = load_or_create(&path).unwrap_err();
            assert!(matches!(err, LocalKeyError::Malformed { .. }), "{err:?}");
            let message = err.to_string();
            assert!(message.contains(&path.display().to_string()), "{message}");
            if !content.is_empty() {
                assert!(!message.contains(content), "{message}");
            }
            assert_eq!(std::fs::read_to_string(&path).unwrap(), content);
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_group_readable_file_is_tightened() {
        use std::os::unix::fs::PermissionsExt;
        let dir = Dir::new();
        let path = dir.0.join("integrations-master.key");
        let created = load_or_create(&path).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let again = load_or_create(&path).unwrap();
        assert!(!again.created);
        assert_eq!(again.value.expose(), created.value.expose());
        assert_eq!(mode(&path), 0o600);
    }

    #[test]
    fn eight_racing_callers_end_with_one_key_and_no_temporary_file() {
        let dir = Dir::new();
        let path = dir.0.join("conf").join("integrations-master.key");
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let path = path.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    load_or_create(&path).unwrap()
                })
            })
            .collect();
        let keys: Vec<LocalKey> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        let first = keys[0].value.expose().to_owned();
        assert!(keys.iter().all(|k| k.value.expose() == first));
        assert_eq!(keys.iter().filter(|k| k.created).count(), 1);
        let leftovers: Vec<_> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }

    /// The key and the temporary files a start writes beside it never become commit candidates
    ///. Only the repository's own rules count, not a global excludes file.
    #[test]
    fn git_ignores_the_key_and_its_temporary_files() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../..");
        let paths = [
            "config/integrations-master.key".to_owned(),
            format!("config/{}", temporary_name()),
        ];
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(&root)
            .args([
                "-c",
                "core.excludesFile=/dev/null",
                "check-ignore",
                "--no-index",
            ])
            .args(&paths)
            .output()
            .unwrap();
        let ignored = String::from_utf8(out.stdout).unwrap();
        for path in &paths {
            assert!(
                ignored.lines().any(|l| l == path),
                "{path} is not git-ignored; ignored: {ignored:?}; stderr: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }

    /// A temporary file a stopped start left behind (a copy of the key, or a hard link to it) is
    /// removed at the next start; a fresh one, which a start in progress may still need, other
    /// files and the key itself stay.
    #[test]
    fn a_stale_temporary_file_is_removed_and_the_key_and_a_fresh_one_stay() {
        let dir = Dir::new();
        let path = dir.0.join("integrations-master.key");
        let key = load_or_create(&path).unwrap();
        let stale_copy = dir.0.join(temporary_name());
        let stale_link = dir.0.join(temporary_name());
        let fresh = dir.0.join(temporary_name());
        let other = dir.0.join("notes.tmp");
        for p in [&stale_copy, &fresh, &other] {
            std::fs::write(p, format!("{}\n", key.value.expose())).unwrap();
        }
        std::fs::hard_link(&path, &stale_link).unwrap();
        // A day before the key was written (the workspace takes the time from a Clock, not now()).
        let day_ago =
            std::fs::metadata(&path).unwrap().modified().unwrap() - Duration::from_secs(24 * 3600);
        for p in [&stale_copy, &stale_link] {
            std::fs::File::options()
                .write(true)
                .open(p)
                .unwrap()
                .set_modified(day_ago)
                .unwrap();
        }
        let again = load_or_create(&path).unwrap();
        assert!(!again.created);
        assert_eq!(again.value.expose(), key.value.expose());
        assert!(!stale_copy.exists(), "the stale copy stayed");
        assert!(!stale_link.exists(), "the stale link stayed");
        assert!(fresh.exists());
        assert!(other.exists());
        assert_eq!(
            std::fs::read_to_string(&path).unwrap().trim(),
            key.value.expose()
        );
    }
}

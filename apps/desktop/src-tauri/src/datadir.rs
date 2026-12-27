//! Moves the Workplace-era application-data directory to the Wrapt one (ADR-0124 shim). No Tauri
//! types.
//!
//! Tauri derives the directory from the bundle identifier, so renaming the identifier from
//! `com.workplace.desktop` to `com.wrapt.desktop` leaves `instances.json`, the per-instance web
//! stores and the sign-out and removal journals in the old directory. The directory is moved as a
//! whole, before any instance loads, so every instance keeps its UUID and its stores.

use std::fs;
use std::io;
use std::path::Path;

/// The bundle identifier of the Workplace-era shell.
pub const LEGACY_IDENTIFIER: &str = "com.workplace.desktop"; // legacy (ADR-0124): removed in WR3

/// What [`migrate`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Migration {
    /// There was no old directory (a new install, or already moved).
    NothingToMove,
    /// The old directory became the new one.
    Moved,
    /// The new directory already holds data; neither directory was touched.
    KeptNew,
}

/// Moves the directory `legacy` to `new` unless `new` already holds data.
///
/// * `legacy` missing: nothing happens, so a second run is a no-op.
/// * `new` missing or an empty directory: `legacy` is renamed to `new` (one rename, so a crash
///   leaves one complete directory).
/// * `new` holds entries: nothing is moved and nothing is overwritten.
///
/// # Errors
/// The I/O error of the rename or of reading the directories.
pub fn migrate(legacy: &Path, new: &Path) -> io::Result<Migration> {
    if !legacy.is_dir() {
        return Ok(Migration::NothingToMove);
    }
    if new.exists() {
        if !new.is_dir() || fs::read_dir(new)?.next().is_some() {
            return Ok(Migration::KeptNew);
        }
        fs::remove_dir(new)?;
    } else if let Some(parent) = new.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::rename(legacy, new)?;
    Ok(Migration::Moved)
}

/// The legacy directory next to `new`: the same parent, named by [`LEGACY_IDENTIFIER`].
#[must_use]
pub fn legacy_dir_of(new: &Path) -> Option<std::path::PathBuf> {
    Some(new.parent()?.join(LEGACY_IDENTIFIER))
}

/// Moves the old directory next to `new` into place; see [`migrate`].
///
/// # Errors
/// As [`migrate`].
pub fn migrate_beside(new: &Path) -> io::Result<Migration> {
    match legacy_dir_of(new) {
        Some(legacy) => migrate(&legacy, new),
        None => Ok(Migration::NothingToMove),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    const ID: &str = "0192a000-0000-7000-8000-000000000001";

    /// A pre-sweep layout: the list, both journals, a notified file and an instance's web store.
    fn old_layout(dir: &Path) {
        fs::create_dir_all(dir.join("stores").join(ID)).unwrap();
        fs::create_dir_all(dir.join("notified")).unwrap();
        fs::write(dir.join("instances.json"), format!(r#"[{{"id":"{ID}"}}]"#)).unwrap();
        fs::write(dir.join("removals.json"), "[]").unwrap();
        fs::write(dir.join("signouts.json"), "[]").unwrap();
        fs::write(dir.join("notified").join(format!("{ID}.json")), "{}").unwrap();
        fs::write(dir.join("stores").join(ID).join("Cookies"), "c").unwrap();
    }

    #[test]
    fn the_old_directory_moves_whole_and_keeps_every_instance_id() {
        let base = tempfile::tempdir().unwrap();
        let new = base.path().join("com.wrapt.desktop");
        let old = base.path().join(LEGACY_IDENTIFIER);
        old_layout(&old);
        assert_eq!(migrate_beside(&new).unwrap(), Migration::Moved);
        assert!(!old.exists());
        assert!(
            fs::read_to_string(new.join("instances.json"))
                .unwrap()
                .contains(ID)
        );
        for rel in [
            "removals.json",
            "signouts.json",
            "stores/0192a000-0000-7000-8000-000000000001/Cookies",
            "notified/0192a000-0000-7000-8000-000000000001.json",
        ] {
            assert!(new.join(rel).exists(), "{rel}");
        }
    }

    #[test]
    fn a_second_run_does_nothing() {
        let base = tempfile::tempdir().unwrap();
        let new = base.path().join("com.wrapt.desktop");
        old_layout(&base.path().join(LEGACY_IDENTIFIER));
        assert_eq!(migrate_beside(&new).unwrap(), Migration::Moved);
        assert_eq!(migrate_beside(&new).unwrap(), Migration::NothingToMove);
        assert!(new.join("instances.json").exists());
    }

    #[test]
    fn a_new_directory_with_data_is_never_overwritten() {
        let base = tempfile::tempdir().unwrap();
        let new = base.path().join("com.wrapt.desktop");
        let old = base.path().join(LEGACY_IDENTIFIER);
        old_layout(&old);
        fs::create_dir_all(&new).unwrap();
        fs::write(new.join("instances.json"), "[]").unwrap();
        assert_eq!(migrate_beside(&new).unwrap(), Migration::KeptNew);
        assert_eq!(
            fs::read_to_string(new.join("instances.json")).unwrap(),
            "[]"
        );
        assert!(old.join("instances.json").exists(), "the old data stays");
    }

    #[test]
    fn an_empty_new_directory_is_replaced() {
        let base = tempfile::tempdir().unwrap();
        let new = base.path().join("com.wrapt.desktop");
        old_layout(&base.path().join(LEGACY_IDENTIFIER));
        fs::create_dir_all(&new).unwrap();
        assert_eq!(migrate_beside(&new).unwrap(), Migration::Moved);
        assert!(new.join("instances.json").exists());
    }

    #[test]
    fn a_fresh_install_has_nothing_to_move() {
        let base = tempfile::tempdir().unwrap();
        let new = base.path().join("com.wrapt.desktop");
        assert_eq!(migrate_beside(&new).unwrap(), Migration::NothingToMove);
        assert!(!new.exists());
    }
}

//! Where the packages of process plugins live: `<store>/programs/<id>/<version>/`, one folder for
//! each version, next to the log and the dump of an update that is under way. Of the version
//! before the installed one only the screens stay, for pages that are still open.

use std::io;
use std::path::{Path, PathBuf};

use wrapt_plugin_sdk::manifest::Manifest;
use wrapt_plugin_sdk::package;
use wrapt_plugin_sdk::refusal::Refusal;
use wrapt_plugin_sdk::web;

/// The folder of one plugin.
#[derive(Debug, Clone)]
pub(crate) struct Folder(PathBuf);

fn disk(e: &io::Error) -> Refusal {
    Refusal::FetchFailed(format!("the plugin store cannot be written: {e}"))
}

/// `Ok` for a file or folder that is already gone.
fn gone(result: io::Result<()>) -> io::Result<()> {
    match result {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

/// The folders in a folder.
fn folders(path: &Path) -> Vec<PathBuf> {
    let entries = std::fs::read_dir(path).into_iter().flatten().flatten();
    entries
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect()
}

/// Creates a folder only the server's user can open: a dump and the log hold people's data.
fn private_folder(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt as _;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
}

impl Folder {
    /// The folder of plugin `id`, whose form the caller has checked. The configured store may be a
    /// relative path (the default is), and a program starts in a folder of its own, from where that
    /// path leads somewhere else.
    pub(crate) fn of(store: &Path, id: &str) -> Self {
        let folder = store.join("programs").join(id);
        Self(std::path::absolute(&folder).unwrap_or(folder))
    }

    /// Where a download waits until it is checked: the same disk, so the package is not copied.
    pub(crate) fn staging(store: &Path) -> io::Result<tempfile::TempDir> {
        let dir = store.join("programs");
        private_folder(&dir)?;
        tempfile::Builder::new()
            .prefix(".download-")
            .tempdir_in(dir)
    }

    pub(crate) fn package(&self, version: &str) -> PathBuf {
        self.0.join(version)
    }

    pub(crate) fn program(&self, manifest: &Manifest) -> PathBuf {
        let name = manifest
            .process
            .as_ref()
            .map_or("", |process| &process.program);
        self.package(&manifest.plugin.version.to_string())
            .join("bin")
            .join(name)
    }

    pub(crate) fn log(&self) -> PathBuf {
        self.0.join("program.log")
    }

    /// The plugin's data before an update. It exists only while the update is under way and only
    /// when it is complete.
    pub(crate) fn dump(&self) -> PathBuf {
        self.0.join("before-update.dump")
    }

    /// The dump while it is being written. The other name says that it is complete.
    pub(crate) fn dump_part(&self) -> PathBuf {
        self.dump().with_extension("part")
    }

    /// Unpacks a checked archive. The folder of the version appears when it is complete.
    pub(crate) fn unpack(&self, archive: &Path, version: &str) -> Result<(), Refusal> {
        private_folder(&self.0).map_err(|e| disk(&e))?;
        let staged = tempfile::Builder::new()
            .prefix(".unpack-")
            .tempdir_in(&self.0)
            .map_err(|e| disk(&e))?;
        package::unpack(archive, staged.path())?;
        let to = self.package(version);
        gone(std::fs::remove_dir_all(&to)).map_err(|e| disk(&e))?;
        std::fs::rename(staged.keep(), &to).map_err(|e| disk(&e))
    }

    /// The built screens of a version.
    pub(crate) fn screens(&self, version: &str) -> PathBuf {
        self.package(version).join(web::FOLDER)
    }

    /// Deletes the packages of every other version, except the screens of `before`.
    pub(crate) fn keep_only(&self, version: &str, before: Option<&str>) {
        let delete = |path: &Path| {
            if let Err(error) = std::fs::remove_dir_all(path) {
                tracing::warn!(path = %path.display(), %error, "an old package stays");
            }
        };
        for package in folders(&self.0) {
            let name = package.file_name().unwrap_or_default();
            if name == version {
                continue;
            }
            if before.is_some_and(|before| name == before) && package.join(web::FOLDER).is_dir() {
                for part in folders(&package) {
                    if part.file_name().unwrap_or_default() != web::FOLDER {
                        delete(&part);
                    }
                }
            } else {
                delete(&package);
            }
        }
    }

    pub(crate) fn remove_package(&self, version: &str) -> io::Result<()> {
        gone(std::fs::remove_dir_all(self.package(version)))
    }

    pub(crate) fn remove_dump(&self) -> io::Result<()> {
        gone(std::fs::remove_file(self.dump_part()))?;
        gone(std::fs::remove_file(self.dump()))
    }

    /// Deletes the packages, the log and the dump.
    pub(crate) fn remove(&self) -> io::Result<()> {
        gone(std::fs::remove_dir_all(&self.0))
    }

    /// The end of the log: at most `lines` lines.
    pub(crate) fn last_lines(&self, lines: usize) -> String {
        use std::io::{Read as _, Seek as _};
        const TAIL: u64 = 64 * 1024;
        let read = || -> io::Result<Vec<u8>> {
            let mut file = std::fs::File::open(self.log())?;
            let length = file.metadata()?.len();
            file.seek(io::SeekFrom::Start(length.saturating_sub(TAIL)))?;
            let mut text = Vec::new();
            file.read_to_end(&mut text)?;
            Ok(text)
        };
        let text = read().unwrap_or_default();
        let text = String::from_utf8_lossy(&text);
        let all: Vec<&str> = text.lines().collect();
        all[all.len().saturating_sub(lines)..].join("\n")
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn only_the_screens_of_the_version_before_stay() {
        let store = tempfile::tempdir().unwrap();
        let folder = Folder::of(store.path(), "counters");
        for version in ["1.0.0", "1.1.0", "1.2.0"] {
            for part in ["bin", "migrations", "web"] {
                std::fs::create_dir_all(folder.package(version).join(part)).unwrap();
                std::fs::write(folder.package(version).join(part).join("file"), "").unwrap();
            }
        }
        std::fs::write(folder.log(), "a line\n").unwrap();

        folder.keep_only("1.2.0", Some("1.1.0"));
        assert!(!folder.package("1.0.0").exists());
        assert!(folder.screens("1.1.0").join("file").is_file());
        assert!(!folder.package("1.1.0").join("bin").exists());
        assert!(!folder.package("1.1.0").join("migrations").exists());
        assert!(folder.package("1.2.0").join("bin/file").is_file());

        folder.keep_only("1.2.0", None);
        assert!(!folder.package("1.1.0").exists());
        assert!(folder.package("1.2.0").join("bin/file").is_file());
        assert_eq!(folder.last_lines(5), "a line");
    }
}

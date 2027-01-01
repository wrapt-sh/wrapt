//! The folder of a plugin's two sockets.
//!
//! Every start gets a new folder with the mode 0700, so no other user of the computer can reach
//! the sockets and no socket of an earlier start is in the way.

use std::io;
use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};

use rand::Rng as _;
use tokio::net::UnixListener;

/// The longest path a Unix socket may have: 104 bytes with the final zero on macOS, 108 on Linux.
const MAX_SOCKET_PATH: usize = 103;

/// Wrapt's end.
const CORE: &str = "core.sock";
/// The plugin's end.
const PLUGIN: &str = "plugin.sock";

/// The folder of one start. It is removed when the value is dropped.
#[derive(Debug)]
pub struct SocketDir {
    path: PathBuf,
}

impl SocketDir {
    /// Creates a new folder below `parent`, or below the system's folder for temporary files when
    /// a socket in `parent` would have a path that the system cannot open.
    ///
    /// # Errors
    /// The folder could not be created.
    pub fn create(parent: &Path) -> io::Result<Self> {
        let name = format!("p-{:016x}", rand::thread_rng().r#gen::<u64>());
        let fits =
            |parent: &Path| parent.join(&name).join(PLUGIN).as_os_str().len() <= MAX_SOCKET_PATH;
        let temp = std::env::temp_dir();
        let parent = if fits(parent) {
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(parent)?;
            parent
        } else if fits(&temp) {
            temp.as_path()
        } else {
            Path::new("/tmp")
        };
        let path = parent.join(name);
        // Not recursive: it fails when the folder exists, so the folder is this program's own.
        std::fs::DirBuilder::new().mode(0o700).create(&path)?;
        Ok(Self { path })
    }

    /// The folder.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The socket on which Wrapt answers.
    #[must_use]
    pub fn core(&self) -> PathBuf {
        self.path.join(CORE)
    }

    /// The socket on which the plugin answers.
    #[must_use]
    pub fn plugin(&self) -> PathBuf {
        self.path.join(PLUGIN)
    }
}

impl Drop for SocketDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// Listens on `path`; only the owner can connect.
///
/// # Errors
/// The socket could not be created.
pub fn listen(path: &Path) -> io::Result<UnixListener> {
    let listener = UnixListener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(listener)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_folder_is_private_and_goes_away() {
        let parent = tempfile::tempdir().unwrap();
        let dir = SocketDir::create(parent.path()).unwrap();
        let mode = std::fs::metadata(dir.path()).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
        let _listener = listen(&dir.core()).unwrap();
        let mode = std::fs::metadata(dir.core()).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        let path = dir.path().to_owned();
        drop(dir);
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn a_long_parent_still_gives_a_path_that_opens() {
        let parent = tempfile::tempdir().unwrap();
        let long = parent.path().join("x".repeat(120));
        let dir = SocketDir::create(&long).unwrap();
        listen(&dir.plugin()).unwrap();
    }
}

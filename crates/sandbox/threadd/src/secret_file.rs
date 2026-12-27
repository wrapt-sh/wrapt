//! Runtime secret files: restrictive permissions and ownership before publication.

use std::{
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::Path,
};

/// The GitHub credential file (`{token, expires_at, repositories, denied}`) sits next to the
/// agent credentials file on tmpfs and shares its ownership, mode and lifetime.
pub(crate) const GITHUB_FILE: &str = "github-credential.json";

pub(crate) fn github_path(credentials_file: &Path) -> std::path::PathBuf {
    credentials_file.with_file_name(GITHUB_FILE)
}

pub(crate) fn write(path: &Path, content: &[u8], private_parent: bool) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("secret file has no parent"))?;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(if private_parent { 0o700 } else { 0o755 })
        .create(parent)?;
    let owner = crate::socket::dev_owner()?;
    if private_parent {
        std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))?;
        if let Some((uid, gid)) = owner {
            std::os::unix::fs::chown(parent, Some(uid), Some(gid))?;
        }
    }
    let tmp = parent.join(format!(".credential-{}", uuid::Uuid::new_v4()));
    let result = (|| {
        let mut file = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&tmp)?;
        file.write_all(content)?;
        if let Some((uid, gid)) = owner {
            std::os::unix::fs::chown(&tmp, Some(uid), Some(gid))?;
        }
        file.sync_all()?;
        std::fs::rename(&tmp, path)?;
        std::fs::File::open(parent)?.sync_all()
    })();
    let _ = std::fs::remove_file(tmp);
    result
}

pub(crate) fn remove(path: &Path) -> io::Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        _ => Err(io::Error::other("credential file still present")),
    }
}

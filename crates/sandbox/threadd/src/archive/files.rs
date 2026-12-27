//! Filesystem and gzip work, called only at startup or from blocking workers.

use std::{
    io::{self, BufRead, Read, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::SystemTime,
};

use base64::{Engine, engine::general_purpose::STANDARD};
use flate2::{Compression, read::GzDecoder, write::GzEncoder};
use sha2::{Digest, Sha256};

use super::{Chunks, Session};

fn invalid() -> io::Error {
    io::Error::other("invalid session archive")
}

fn home(root: &Path, session: &Session) -> PathBuf {
    root.join("home").join(format!(".{}", session.agent))
}

pub(super) fn load(root: &Path) -> io::Result<Option<Session>> {
    // Volumes of earlier generations keep their file under the old home directory (ADR-0113,
    // ADR-0124 shim, removed in WR3): `.wrapt`, then `.workplace`, then `.harness`;
    // `record` writes only the new one.
    let mut read = Err(io::Error::from(io::ErrorKind::NotFound));
    for dir in [".wrapt", ".workplace", ".harness"] {
        // legacy (ADR-0124): removed in WR3
        read = std::fs::read(root.join("home").join(dir).join("session.json"));
        if !matches!(&read, Err(e) if e.kind() == io::ErrorKind::NotFound) {
            break;
        }
    }
    match read {
        Ok(bytes) => {
            let session: Session = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
            Session::new(&session.agent, &session.session_id)
                .map(Some)
                .map_err(|_| invalid())
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

pub(super) fn record(root: &Path, session: &Session) -> io::Result<()> {
    let path = root.join("home/.wrapt/session.json");
    let parent = path.parent().ok_or_else(invalid)?;
    std::fs::create_dir_all(parent)?;
    if let Some((uid, gid)) = crate::socket::dev_owner()? {
        std::os::unix::fs::chown(parent, Some(uid), Some(gid))?;
    }
    publish(
        &path,
        &serde_json::to_vec(session).map_err(|_| invalid())?,
        0o644,
    )
}

/// A relay path is checked as text as well as Path: Path::components normalizes empty/dot
/// components and would otherwise accept paths that the relay explicitly forbids.
pub(super) fn valid_path(session: &Session, path: &str) -> bool {
    let components: Vec<_> = path.split('/').collect();
    if components
        .iter()
        .any(|s| s.is_empty() || matches!(*s, "." | "..") || s.contains('\0'))
    {
        return false;
    }
    match (session.agent.as_str(), components.as_slice()) {
        ("claude", ["projects", _, file]) => *file == format!("{}.jsonl", session.session_id),
        ("codex", ["sessions", year, month, day, file]) => {
            year.len() == 4
                && year.bytes().all(|b| b.is_ascii_digit())
                && month.len() == 2
                && month.parse::<u8>().is_ok_and(|m| (1..=12).contains(&m))
                && day.len() == 2
                && day.parse::<u8>().is_ok_and(|d| (1..=31).contains(&d))
                && file.starts_with("rollout-")
                && file.ends_with(&format!("-{}.jsonl", session.session_id))
        }
        _ => false,
    }
}

pub(super) fn discover(root: &Path, session: &Session) -> io::Result<Option<PathBuf>> {
    // OpenCode's sessions live in its database, which is not archived (ADR-0118 OS5c-1).
    if session.agent == "opencode" {
        return Ok(None);
    }
    let home = home(root, session);
    match std::fs::symlink_metadata(&home) {
        Ok(metadata) if metadata.is_dir() => {}
        Ok(_) => return Ok(None),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    }
    let mut dirs = vec![home.join(if session.agent == "claude" {
        "projects"
    } else {
        "sessions"
    })];
    let mut best: Option<(SystemTime, PathBuf)> = None;
    while let Some(dir) = dirs.pop() {
        // Do not follow symlinked agent stores or subdirectories out of the agent home.
        let metadata = match std::fs::symlink_metadata(&dir) {
            Ok(metadata) => metadata,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        if !metadata.is_dir() {
            continue;
        }
        for entry in std::fs::read_dir(&dir)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            let path = entry.path();
            if kind.is_dir() {
                // Claude has exactly one project directory level; Codex is recursive.
                if session.agent == "codex" || dir == home.join("projects") {
                    dirs.push(path);
                }
            } else if kind.is_file() {
                let relative = path.strip_prefix(&home).map_err(|_| invalid())?;
                if !relative.to_str().is_some_and(|p| valid_path(session, p)) {
                    continue;
                }
                let modified = entry.metadata()?.modified()?;
                if best
                    .as_ref()
                    .is_none_or(|(at, old)| modified > *at || (modified == *at && path > *old))
                {
                    best = Some((modified, path));
                }
            }
        }
    }
    Ok(best.map(|(_, path)| path))
}

pub(super) struct Snapshot {
    pub path: String,
    pub sha256: String,
    pub gzip: Vec<u8>,
    pub bytes: usize,
}

// Count the complete compressed length without retaining an oversized archive in memory.
struct Limited {
    content: Vec<u8>,
    bytes: usize,
    max: usize,
}
impl Write for Limited {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.bytes = self.bytes.checked_add(data.len()).ok_or_else(invalid)?;
        if self.bytes <= self.max {
            self.content.extend_from_slice(data);
        }
        Ok(data.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// The session file, with every credential value replaced before it is hashed and compressed:
/// the agent may have printed one (`env`), and the archive is stored for months and restored on
/// every resume. The hash is of the redacted content, which is what a restore verifies.
pub(super) fn snapshot(
    root: &Path,
    session: &Session,
    max: usize,
    redactor: &crate::redact::Redactor,
) -> io::Result<Option<Snapshot>> {
    let Some(path) = discover(root, session)? else {
        return Ok(None);
    };
    let mut file = std::io::BufReader::new(std::fs::File::open(&path)?);
    let mut hash = Sha256::new();
    let mut gzip = GzEncoder::new(
        Limited {
            content: Vec::new(),
            bytes: 0,
            max,
        },
        Compression::default(),
    );
    // Line by line: a credential value never spans a newline.
    let mut line = Vec::new();
    loop {
        line.clear();
        if file.read_until(b'\n', &mut line)? == 0 {
            break;
        }
        let line = redactor.redact_bytes(&line);
        hash.update(&line);
        gzip.write_all(&line)?;
    }
    let gzip = gzip.finish()?;
    let relative = path
        .strip_prefix(home(root, session))
        .map_err(|_| invalid())?;
    let relative = relative.to_str().ok_or_else(invalid)?.to_owned();
    Ok(Some(Snapshot {
        path: relative,
        sha256: format!("{:x}", hash.finalize()),
        gzip: gzip.content,
        bytes: gzip.bytes,
    }))
}

pub(super) fn restore(
    root: &Path,
    session: &Session,
    chunks: Chunks,
    max: usize,
) -> io::Result<()> {
    if !valid_path(session, &chunks.path) {
        return Err(invalid());
    }
    let text: String = chunks.content.into_values().collect();
    let gzip = STANDARD.decode(text).map_err(|_| invalid())?;
    if gzip.len() > max {
        return Err(invalid());
    }
    // Verify before creating directories. Stream both passes: a valid, highly compressible
    // session may be much larger than the compressed archive limit.
    let mut decoder = GzDecoder::new(gzip.as_slice());
    let mut hash = Sha256::new();
    let mut buffer = [0; 64 * 1024];
    loop {
        let n = decoder.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
    }
    if format!("{:x}", hash.finalize()) != chunks.sha256 {
        return Err(invalid());
    }
    let home = home(root, session);
    let path = home.join(chunks.path);
    let parent = path.parent().ok_or_else(invalid)?;
    private_parents(&root.join("home"), parent)?;
    publish_with(&path, 0o600, |file| {
        io::copy(&mut GzDecoder::new(gzip.as_slice()), file).map(|_| ())
    })
}

fn private_parents(base: &Path, parent: &Path) -> io::Result<()> {
    std::fs::create_dir_all(base)?;
    let owner = crate::socket::dev_owner()?;
    let mut current = base.to_path_buf();
    for component in parent
        .strip_prefix(base)
        .map_err(|_| invalid())?
        .components()
    {
        current.push(component);
        match std::fs::symlink_metadata(&current) {
            Ok(metadata) if !metadata.is_dir() => return Err(invalid()),
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                std::fs::DirBuilder::new().mode(0o700).create(&current)?;
                std::fs::set_permissions(&current, std::fs::Permissions::from_mode(0o700))?;
                if let Some((uid, gid)) = owner {
                    std::os::unix::fs::chown(&current, Some(uid), Some(gid))?;
                }
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn publish(path: &Path, content: &[u8], mode: u32) -> io::Result<()> {
    publish_with(path, mode, |file| file.write_all(content))
}

fn publish_with(
    path: &Path,
    mode: u32,
    write: impl FnOnce(&mut std::fs::File) -> io::Result<()>,
) -> io::Result<()> {
    let parent = path.parent().ok_or_else(invalid)?;
    let tmp = parent.join(format!(".session-{}", uuid::Uuid::new_v4()));
    let result = (|| {
        let mut file = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(mode)
            .open(&tmp)?;
        file.set_permissions(std::fs::Permissions::from_mode(mode))?;
        write(&mut file)?;
        if let Some((uid, gid)) = crate::socket::dev_owner()? {
            std::os::unix::fs::chown(&tmp, Some(uid), Some(gid))?;
        }
        file.sync_all()?;
        std::fs::rename(&tmp, path)?;
        std::fs::File::open(parent)?.sync_all()
    })();
    let _ = std::fs::remove_file(tmp);
    result
}

#[cfg(test)]
mod legacy_session_tests {
    use super::*;

    fn put(root: &Path, dir: &str, session: &Session) {
        let dir = root.join("home").join(dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("session.json"),
            serde_json::to_vec(session).unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn a_pre_rename_thread_keeps_its_session() {
        let root = tempfile::tempdir().unwrap();
        let old = Session::new("claude", "old-session").unwrap();
        put(root.path(), ".harness", &old);
        assert_eq!(
            load(root.path()).unwrap().unwrap().session_id,
            "old-session"
        );
    }

    #[test]
    fn a_pre_sweep_volume_resumes_from_the_workplace_directory() {
        let root = tempfile::tempdir().unwrap();
        put(
            root.path(),
            ".workplace",
            &Session::new("claude", "workplace-session").unwrap(),
        );
        assert_eq!(
            load(root.path()).unwrap().unwrap().session_id,
            "workplace-session"
        );
    }

    #[test]
    fn the_newest_file_wins_and_only_the_new_path_is_written() {
        let root = tempfile::tempdir().unwrap();
        put(
            root.path(),
            ".harness",
            &Session::new("claude", "harness-session").unwrap(),
        );
        put(
            root.path(),
            ".workplace",
            &Session::new("claude", "workplace-session").unwrap(),
        );
        assert_eq!(
            load(root.path()).unwrap().unwrap().session_id,
            "workplace-session"
        );
        put(
            root.path(),
            ".wrapt",
            &Session::new("claude", "new-session").unwrap(),
        );
        assert_eq!(
            load(root.path()).unwrap().unwrap().session_id,
            "new-session"
        );
        let fresh = tempfile::tempdir().unwrap();
        record(fresh.path(), &Session::new("codex", "written").unwrap()).unwrap();
        assert!(fresh.path().join("home/.wrapt/session.json").exists());
        assert!(!fresh.path().join("home/.workplace").exists());
        assert!(!fresh.path().join("home/.harness").exists());
    }
}

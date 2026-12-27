//! Bounded JSON lines, atomic runtime files and Unix socket permissions.

use std::io::{self, Write};
use std::os::unix::fs::{FileTypeExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;

use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::UnixListener;

/// Maximum JSON bytes before the newline. Never allocate an unbounded input line.
pub const MAX_LINE_BYTES: usize = 1024 * 1024;

/// Cancellation-safe line decoder: partial input is kept in the decoder between calls.
pub struct LineReader<R> {
    read: R,
    pending: Vec<u8>,
}

impl<R: AsyncBufRead + Unpin> LineReader<R> {
    /// Wrap a buffered byte stream.
    pub fn new(read: R) -> Self {
        Self {
            read,
            pending: Vec::new(),
        }
    }

    /// Read one bounded line, excluding LF (and an optional CR).
    ///
    /// # Errors
    /// Refuses oversize lines immediately, without retaining or reporting their contents.
    pub async fn next_line(&mut self) -> io::Result<Option<Vec<u8>>> {
        loop {
            let buf = self.read.fill_buf().await?;
            if buf.is_empty() {
                return Ok(if self.pending.is_empty() {
                    None
                } else {
                    Some(std::mem::take(&mut self.pending))
                });
            }
            let end = buf.iter().position(|b| *b == b'\n');
            let take = end.unwrap_or(buf.len());
            if self.pending.len() + take > MAX_LINE_BYTES {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "JSON line exceeds 1 MiB",
                ));
            }
            self.pending.extend_from_slice(&buf[..take]);
            self.read.consume(take + usize::from(end.is_some()));
            if end.is_some() {
                let mut line = std::mem::take(&mut self.pending);
                if line.last() == Some(&b'\r') {
                    line.pop();
                }
                return Ok(Some(line));
            }
        }
    }
}

pub(crate) async fn write_json<W: AsyncWrite + Unpin>(
    write: &mut W,
    v: &serde_json::Value,
) -> io::Result<()> {
    let mut bytes = serde_json::to_vec(v)?;
    if bytes.len() > MAX_LINE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "JSON line exceeds 1 MiB",
        ));
    }
    bytes.push(b'\n');
    write.write_all(&bytes).await
}

pub(crate) fn atomic_write(path: &Path, bytes: &[u8], mode: u32) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("file has no parent"))?;
    std::fs::create_dir_all(parent)?;
    let tmp = parent.join(format!(".threadd-{}", uuid::Uuid::new_v4()));
    let result = (|| {
        let mut f = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(bytes)?;
        f.set_permissions(std::fs::Permissions::from_mode(mode))?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)?;
        std::fs::File::open(parent)?.sync_all()
    })();
    let _ = std::fs::remove_file(tmp);
    result
}

pub(crate) fn is_root() -> bool {
    std::fs::read_to_string("/proc/self/status")
        .is_ok_and(|s| crate::cli::user_from_status(&s).is_some())
}

/// Resolve a group from `/etc/group`, also accepting a numeric override for tests.
///
/// # Errors
/// Returns an error when the group database cannot be read or has no matching group.
pub fn group_id(group: &str) -> io::Result<u32> {
    if let Ok(gid) = group.parse() {
        return Ok(gid);
    }
    std::fs::read_to_string("/etc/group")?
        .lines()
        .find_map(|l| {
            let mut f = l.split(':');
            (f.next()? == group).then_some(())?;
            f.next()?;
            f.next()?.parse().ok()
        })
        .ok_or_else(|| io::Error::other("socket group not found"))
}

pub(crate) fn dev_owner() -> io::Result<Option<(u32, u32)>> {
    if !is_root() {
        return Ok(None);
    }
    std::fs::read_to_string("/etc/passwd")?
        .lines()
        .find_map(|l| {
            let mut f = l.split(':');
            (f.next()? == "dev").then_some(())?;
            f.next()?;
            Some((f.next()?.parse().ok()?, f.next()?.parse().ok()?))
        })
        .map(Some)
        .ok_or_else(|| io::Error::other("dev user not found"))
}

pub(crate) fn bind(path: &Path, mode: u32, group: Option<&str>) -> io::Result<UnixListener> {
    if let Ok(md) = std::fs::symlink_metadata(path) {
        if !md.file_type().is_socket() {
            return Err(io::Error::other(
                "socket path is occupied by a non-socket file",
            ));
        }
        std::fs::remove_file(path)?;
    }
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("socket has no parent"))?;
    std::fs::create_dir_all(parent)?;
    // Publish only after permissions are set, so control.sock is never world-accessible.
    let staging = parent.join(format!(
        ".s-{}",
        &uuid::Uuid::new_v4().simple().to_string()[..8]
    ));
    let result = (|| {
        let socket = std::os::unix::net::UnixListener::bind(&staging)?;
        std::fs::set_permissions(&staging, std::fs::Permissions::from_mode(mode))?;
        if is_root() {
            std::os::unix::fs::chown(&staging, Some(0), group.map(group_id).transpose()?)?;
        }
        socket.set_nonblocking(true)?;
        std::fs::rename(&staging, path)?;
        UnixListener::from_std(socket)
    })();
    let _ = std::fs::remove_file(staging);
    result
}

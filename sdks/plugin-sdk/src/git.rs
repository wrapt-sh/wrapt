//! Fetching and reading plugin repositories with the `git` binary (ADR-0115 section 5, PL3b D2,
//! D3, D12).
//!
//! Everything is synchronous `std::process`; the service wraps calls in `spawn_blocking`. Every
//! command runs with `GIT_TERMINAL_PROMPT=0`, `protocol.ext.allow=never`,
//! `core.hooksPath=/dev/null`, a timeout and `--` before URLs.

use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};

use sha2::{Digest, Sha256};

pub use crate::proc::{FETCH_TIMEOUT, LOCAL_TIMEOUT};
use crate::proc::{Output, Streaming, git, run};
use crate::refusal::Refusal;

/// Largest archive hashed or extracted (D13).
pub const MAX_ARCHIVE_BYTES: u64 = 64 * 1024 * 1024;
/// Largest single file read with [`read_file_at`].
pub const MAX_FILE_BYTES: u64 = 1024 * 1024;

/// Where a repository comes from, after the URL checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// `https://`, `ssh://` or `git@host:path`.
    Remote(String),
    /// A path on this machine (also from `file://`); only when the instance allows it.
    Local(PathBuf),
}

impl Source {
    /// Check a repository URL: `https://`, `ssh://`, `user@host:path`, and a local path or
    /// `file://` only when `allow_local`. A leading `-`, a remote helper such as `ext::`, white
    /// space and everything else is refused with [`Refusal::SourceNotAllowed`].
    ///
    /// # Errors
    /// [`Refusal::SourceNotAllowed`].
    pub fn parse(url: &str, allow_local: bool) -> Result<Self, Refusal> {
        let deny = |why: &str| Refusal::SourceNotAllowed(format!("{why}: {url:?}"));
        if url.is_empty() {
            return Err(deny("empty URL"));
        }
        if url.starts_with('-') {
            return Err(deny("a URL must not start with '-'"));
        }
        if url.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(deny("white space and control characters are not allowed"));
        }
        if let Some((head, _)) = url.split_once("::")
            && head
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            return Err(deny("remote helpers are not allowed"));
        }
        let authority_ok = |rest: &str| {
            let host = rest.split('/').next().unwrap_or_default();
            let host = host.rsplit('@').next().unwrap_or_default();
            !host.is_empty() && !host.starts_with('-') && !host.starts_with(':')
        };
        if let Some(rest) = url.strip_prefix("https://") {
            return if authority_ok(rest) {
                Ok(Source::Remote(url.to_string()))
            } else {
                Err(deny("no host"))
            };
        }
        if let Some(rest) = url.strip_prefix("ssh://") {
            return if authority_ok(rest) {
                Ok(Source::Remote(url.to_string()))
            } else {
                Err(deny("no host"))
            };
        }
        let local = |path: &str| -> Result<Source, Refusal> {
            if !allow_local {
                return Err(deny("local sources are not allowed on this instance"));
            }
            Ok(Source::Local(PathBuf::from(path)))
        };
        if let Some(rest) = url.strip_prefix("file://") {
            let path = rest.strip_prefix("localhost").unwrap_or(rest);
            return if path.starts_with('/') {
                local(path)
            } else {
                Err(deny("a file:// URL needs an absolute path"))
            };
        }
        if url.contains("://") {
            return Err(deny("only https://, ssh:// and git@host:path are allowed"));
        }
        if url.starts_with('/') || url.starts_with("./") || url.starts_with("../") {
            return local(url);
        }
        if let Some((user_host, path)) = url.split_once(':')
            && let Some((user, host)) = user_host.split_once('@')
            && !user.is_empty()
            && user
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
            && host
                .bytes()
                .next()
                .is_some_and(|b| b.is_ascii_alphanumeric())
            && host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
            && !path.is_empty()
        {
            return Ok(Source::Remote(url.to_string()));
        }
        Err(deny("only https://, ssh:// and git@host:path are allowed"))
    }

    /// True for a local path.
    #[must_use]
    pub fn is_local(&self) -> bool {
        matches!(self, Source::Local(_))
    }

    fn arg(&self) -> String {
        match self {
            Source::Remote(url) => url.clone(),
            Source::Local(path) => path.to_string_lossy().into_owned(),
        }
    }
}

fn failed(what: &str, out: &Output) -> Refusal {
    Refusal::FetchFailed(format!("{what}: {}", out.stderr_trimmed()))
}

fn spawn_failed(e: String) -> Refusal {
    Refusal::FetchFailed(e)
}

fn valid_tag_name(tag: &str) -> bool {
    !tag.is_empty()
        && tag.len() <= 200
        && tag
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphanumeric())
        && !tag.contains("..")
        && !tag.ends_with(['/', '.'])
        && !tag.contains("//")
        && !tag.ends_with(".lock")
        && tag
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'+' | b'/'))
}

fn valid_commit(commit: &str) -> bool {
    commit.len() == 40
        && commit
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn check_commit(commit: &str) -> Result<(), Refusal> {
    if valid_commit(commit) {
        Ok(())
    } else {
        Err(Refusal::FetchFailed(format!(
            "{commit:?} is not a 40-digit commit id"
        )))
    }
}

fn check_subdir(subdir: &str) -> Result<(), Refusal> {
    if crate::marketplace::valid_subdir(subdir) {
        Ok(())
    } else {
        Err(Refusal::FetchFailed(format!("invalid subdir {subdir:?}")))
    }
}

fn init_bare(dest: &Path) -> Result<(), Refusal> {
    std::fs::create_dir_all(dest).map_err(|e| Refusal::FetchFailed(e.to_string()))?;
    let mut cmd = git(None, false);
    cmd.args([
        "-c",
        "init.defaultBranch=main",
        "init",
        "--bare",
        "-q",
        "--",
    ])
    .arg(dest);
    let out = run(&mut cmd, None, LOCAL_TIMEOUT).map_err(spawn_failed)?;
    if out.status.success() {
        Ok(())
    } else {
        Err(failed("git init", &out))
    }
}

/// Fetch one tag (shallow) into a throw-away bare repository at `dest` and return the commit it
/// peels to. The tag object is kept, so [`crate::signing::verify_tag`] can check it.
///
/// # Errors
/// [`Refusal::TagMissing`] when the remote has no such tag, [`Refusal::FetchFailed`] otherwise.
pub fn fetch_tag(source: &Source, tag: &str, dest: &Path) -> Result<String, Refusal> {
    if !valid_tag_name(tag) {
        return Err(Refusal::TagMissing(tag.to_string()));
    }
    init_bare(dest)?;
    let mut cmd = git(Some(dest), source.is_local());
    cmd.args(["fetch", "--quiet", "--depth", "1", "--no-tags", "--"])
        .arg(source.arg())
        .arg(format!("+refs/tags/{tag}:refs/tags/{tag}"));
    let out = run(&mut cmd, None, FETCH_TIMEOUT).map_err(spawn_failed)?;
    if !out.status.success() {
        return if out.stderr.contains("couldn't find remote ref") {
            Err(Refusal::TagMissing(tag.to_string()))
        } else {
            Err(failed("git fetch", &out))
        };
    }
    peel(dest, tag)
}

/// Fetch one ref (a branch or tag; the remote's `HEAD` when `None`) shallowly into a throw-away
/// bare repository at `dest` and return the commit it points at. Used to read a marketplace
/// index.
///
/// # Errors
/// [`Refusal::FetchFailed`] when the ref does not exist or the fetch fails.
pub fn fetch_ref(source: &Source, ref_name: Option<&str>, dest: &Path) -> Result<String, Refusal> {
    let wanted = ref_name.unwrap_or("HEAD");
    if ref_name.is_some() && !valid_tag_name(wanted) {
        return Err(Refusal::FetchFailed(format!("invalid ref {wanted:?}")));
    }
    init_bare(dest)?;
    let mut cmd = git(Some(dest), source.is_local());
    cmd.args(["fetch", "--quiet", "--depth", "1", "--no-tags", "--"])
        .arg(source.arg())
        .arg(wanted);
    let out = run(&mut cmd, None, FETCH_TIMEOUT).map_err(spawn_failed)?;
    if !out.status.success() {
        return Err(failed("git fetch", &out));
    }
    let mut cmd = git(Some(dest), false);
    cmd.args(["rev-parse", "--verify", "--quiet", "FETCH_HEAD^{commit}"]);
    let out = run(&mut cmd, None, LOCAL_TIMEOUT).map_err(spawn_failed)?;
    let id = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if out.status.success() && valid_commit(&id) {
        Ok(id)
    } else {
        Err(Refusal::FetchFailed(format!("{wanted:?} is not a commit")))
    }
}

/// The commit a tag of `repo_dir` peels to.
///
/// # Errors
/// [`Refusal::TagMissing`] when there is no such tag.
pub fn peel(repo_dir: &Path, tag: &str) -> Result<String, Refusal> {
    if !valid_tag_name(tag) {
        return Err(Refusal::TagMissing(tag.to_string()));
    }
    let mut cmd = git(Some(repo_dir), false);
    cmd.args(["rev-parse", "--verify", "--quiet"])
        .arg(format!("refs/tags/{tag}^{{commit}}"));
    let out = run(&mut cmd, None, LOCAL_TIMEOUT).map_err(spawn_failed)?;
    let id = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if out.status.success() && valid_commit(&id) {
        Ok(id)
    } else {
        Err(Refusal::TagMissing(tag.to_string()))
    }
}

/// Fetch one commit into `dest` (shallow; for hosts that refuse a fetch by id, a full fetch of
/// the branches), for index entries without a tag.
///
/// # Errors
/// [`Refusal::FetchFailed`] when the commit cannot be obtained.
pub fn fetch_commit(source: &Source, commit: &str, dest: &Path) -> Result<(), Refusal> {
    check_commit(commit)?;
    init_bare(dest)?;
    let mut cmd = git(Some(dest), source.is_local());
    cmd.args(["fetch", "--quiet", "--depth", "1", "--no-tags", "--"])
        .arg(source.arg())
        .arg(commit);
    let shallow = run(&mut cmd, None, FETCH_TIMEOUT).map_err(spawn_failed)?;
    if !shallow.status.success() {
        let mut cmd = git(Some(dest), source.is_local());
        cmd.args(["fetch", "--quiet", "--no-tags", "--"])
            .arg(source.arg())
            .arg("+refs/heads/*:refs/remotes/origin/*");
        let full = run(&mut cmd, None, FETCH_TIMEOUT).map_err(spawn_failed)?;
        if !full.status.success() {
            return Err(failed("git fetch", &full));
        }
    }
    let mut cmd = git(Some(dest), false);
    cmd.args(["cat-file", "-e"])
        .arg(format!("{commit}^{{commit}}"));
    let out = run(&mut cmd, None, LOCAL_TIMEOUT).map_err(spawn_failed)?;
    if out.status.success() {
        Ok(())
    } else {
        Err(Refusal::FetchFailed(format!(
            "the repository does not contain commit {commit}"
        )))
    }
}

fn archive_cmd(repo_dir: &Path, commit: &str, subdir: &str) -> std::process::Command {
    let mut cmd = git(Some(repo_dir), false);
    cmd.args(["-c", "tar.umask=0002", "archive", "--format=tar", commit]);
    if !subdir.is_empty() {
        cmd.args(["--", subdir]);
    }
    cmd
}

struct Limited<R> {
    inner: R,
    read: u64,
    limit: u64,
}

impl<R: Read> Read for Limited<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.read += n as u64;
        if self.read > self.limit {
            return Err(std::io::Error::new(
                std::io::ErrorKind::FileTooLarge,
                "archive too large",
            ));
        }
        Ok(n)
    }
}

fn io_refusal(e: &std::io::Error, limit: u64) -> Refusal {
    if e.kind() == std::io::ErrorKind::FileTooLarge {
        Refusal::ArchiveTooLarge(limit)
    } else {
        Refusal::FetchFailed(e.to_string())
    }
}

/// SHA-256 (hex) of `git -c tar.umask=0002 archive --format=tar <commit> -- <subdir>` (the whole
/// tree when `subdir` is empty), streamed, with the archive capped at [`MAX_ARCHIVE_BYTES`].
///
/// # Errors
/// [`Refusal::ArchiveTooLarge`] or [`Refusal::FetchFailed`].
pub fn archive_hash(repo_dir: &Path, commit: &str, subdir: &str) -> Result<String, Refusal> {
    archive_hash_with_limit(repo_dir, commit, subdir, MAX_ARCHIVE_BYTES)
}

/// [`archive_hash`] with another size cap.
///
/// # Errors
/// As [`archive_hash`].
pub fn archive_hash_with_limit(
    repo_dir: &Path,
    commit: &str,
    subdir: &str,
    limit: u64,
) -> Result<String, Refusal> {
    check_commit(commit)?;
    check_subdir(subdir)?;
    let mut proc =
        Streaming::spawn(&mut archive_cmd(repo_dir, commit, subdir)).map_err(spawn_failed)?;
    let stdout = proc.stdout().map_err(spawn_failed)?;
    let mut reader = Limited {
        inner: stdout,
        read: 0,
        limit,
    };
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => hasher.update(&buf[..n]),
            Err(e) => {
                proc.abort();
                return Err(io_refusal(&e, limit));
            }
        }
    }
    proc.finish()
        .map_err(|e| Refusal::FetchFailed(format!("git archive: {e}")))?;
    Ok(format!("{:x}", hasher.finalize()))
}

/// The bytes of `path` at `commit`, or `None` when the commit has no such file (at most
/// [`MAX_FILE_BYTES`]).
///
/// # Errors
/// [`Refusal::FetchFailed`] when git fails, [`Refusal::ArchiveTooLarge`] for a big file.
pub fn read_file_at(repo_dir: &Path, commit: &str, path: &str) -> Result<Option<Vec<u8>>, Refusal> {
    check_commit(commit)?;
    if path.is_empty() || !crate::marketplace::valid_subdir(path) {
        return Err(Refusal::FetchFailed(format!("invalid path {path:?}")));
    }
    let mut cmd = git(Some(repo_dir), false);
    cmd.args([
        "ls-tree",
        "-z",
        "--format=%(objecttype) %(objectsize)",
        commit,
        "--",
        path,
    ]);
    let out = run(&mut cmd, None, LOCAL_TIMEOUT).map_err(spawn_failed)?;
    if !out.status.success() {
        return Err(failed("git ls-tree", &out));
    }
    let line = String::from_utf8_lossy(&out.stdout)
        .trim_matches('\0')
        .to_string();
    if line.is_empty() {
        return Ok(None);
    }
    let mut parts = line.split(' ');
    if parts.next() != Some("blob") {
        return Ok(None);
    }
    let size: u64 = parts
        .next()
        .and_then(|s| s.parse().ok())
        .unwrap_or(u64::MAX);
    if size > MAX_FILE_BYTES {
        return Err(Refusal::ArchiveTooLarge(MAX_FILE_BYTES));
    }
    let mut cmd = git(Some(repo_dir), false);
    cmd.args(["cat-file", "blob"])
        .arg(format!("{commit}:{path}"));
    let out = run(&mut cmd, None, LOCAL_TIMEOUT).map_err(spawn_failed)?;
    if out.status.success() {
        Ok(Some(out.stdout))
    } else {
        Err(failed("git cat-file", &out))
    }
}

// Extraction -------------------------------------------------------------------------------

/// Extract the archive of `commit` and `subdir` into `dest`, with `subdir/` stripped from every
/// path, using only std. Refuses absolute paths, `..`, hard links, devices, symlinks that point
/// outside `dest` and any entry that would be written through a symlink; the total size is
/// capped at [`MAX_ARCHIVE_BYTES`].
///
/// # Errors
/// [`Refusal::ArchiveTooLarge`] or [`Refusal::FetchFailed`].
pub fn extract(repo_dir: &Path, commit: &str, subdir: &str, dest: &Path) -> Result<(), Refusal> {
    extract_with_limit(repo_dir, commit, subdir, dest, MAX_ARCHIVE_BYTES)
}

/// [`extract`] with another size cap.
///
/// # Errors
/// As [`extract`].
pub fn extract_with_limit(
    repo_dir: &Path,
    commit: &str,
    subdir: &str,
    dest: &Path,
    limit: u64,
) -> Result<(), Refusal> {
    check_commit(commit)?;
    check_subdir(subdir)?;
    std::fs::create_dir_all(dest).map_err(|e| Refusal::FetchFailed(e.to_string()))?;
    let mut proc =
        Streaming::spawn(&mut archive_cmd(repo_dir, commit, subdir)).map_err(spawn_failed)?;
    let stdout = proc.stdout().map_err(spawn_failed)?;
    let mut reader = Limited {
        inner: stdout,
        read: 0,
        limit,
    };
    let mut links: Vec<(PathBuf, String)> = Vec::new();
    let tarred = untar(&mut reader, subdir, dest, &mut links).and_then(|()| {
        // Every link is known now: resolve the whole graph (forward references and chains
        // included) before anything is published.
        check_link_graph(&links).inspect_err(|_| {
            for (rel, _) in &links {
                let _ = std::fs::remove_file(dest.join(rel));
            }
        })
    });
    match tarred {
        Ok(()) => {
            // Read the padding so git can exit cleanly.
            if let Err(e) = std::io::copy(&mut reader, &mut std::io::sink()) {
                proc.abort();
                return Err(io_refusal(&e, limit));
            }
            proc.finish()
                .map_err(|e| Refusal::FetchFailed(format!("git archive: {e}")))
        }
        Err(TarError::Io(e)) => {
            proc.abort();
            Err(io_refusal(&e, limit))
        }
        Err(TarError::Refused(why)) => {
            proc.abort();
            Err(Refusal::FetchFailed(why))
        }
    }
}

enum TarError {
    Io(std::io::Error),
    Refused(String),
}

impl From<std::io::Error> for TarError {
    fn from(e: std::io::Error) -> Self {
        TarError::Io(e)
    }
}

fn refuse<T>(why: impl Into<String>) -> Result<T, TarError> {
    Err(TarError::Refused(why.into()))
}

fn octal(field: &[u8]) -> Option<u64> {
    if field.first().is_some_and(|b| b & 0x80 != 0) {
        return None; // base-256: not produced for plugin-sized archives
    }
    let text: String = field
        .iter()
        .take_while(|b| **b != 0)
        .map(|b| *b as char)
        .collect();
    let text = text.trim();
    if text.is_empty() {
        return Some(0);
    }
    u64::from_str_radix(text, 8).ok()
}

fn cstr(field: &[u8]) -> String {
    let end = field.iter().position(|b| *b == 0).unwrap_or(field.len());
    String::from_utf8_lossy(&field[..end]).into_owned()
}

fn read_block<R: Read>(r: &mut R) -> Result<Option<[u8; 512]>, TarError> {
    let mut block = [0u8; 512];
    let mut filled = 0;
    while filled < 512 {
        let n = r.read(&mut block[filled..])?;
        if n == 0 {
            return if filled == 0 {
                Ok(None)
            } else {
                refuse("truncated archive")
            };
        }
        filled += n;
    }
    Ok(Some(block))
}

fn read_data<R: Read>(r: &mut R, size: u64, keep: bool) -> Result<Vec<u8>, TarError> {
    let mut data = Vec::new();
    if keep {
        if size > 1024 * 1024 {
            return refuse("an archive header is too large");
        }
        data.resize(usize::try_from(size).unwrap_or_default(), 0);
        r.read_exact(&mut data)?;
    } else {
        std::io::copy(&mut r.take(size), &mut std::io::sink())?;
    }
    skip_padding(r, size)?;
    Ok(data)
}

fn skip_padding<R: Read>(r: &mut R, size: u64) -> Result<(), TarError> {
    let pad = (512 - size % 512) % 512;
    if pad > 0 {
        std::io::copy(&mut r.take(pad), &mut std::io::sink())?;
    }
    Ok(())
}

fn parse_pax(data: &[u8]) -> Result<Vec<(String, String)>, TarError> {
    let mut out = Vec::new();
    let mut rest = data;
    while !rest.is_empty() {
        let Some(space) = rest.iter().position(|b| *b == b' ') else {
            return refuse("bad pax record");
        };
        let len: usize = String::from_utf8_lossy(&rest[..space])
            .parse()
            .map_err(|_| TarError::Refused("bad pax record length".into()))?;
        if len <= space + 1 || len > rest.len() {
            return refuse("bad pax record length");
        }
        let record = &rest[space + 1..len];
        let record = record.strip_suffix(b"\n").unwrap_or(record);
        let text = String::from_utf8_lossy(record).into_owned();
        if let Some((k, v)) = text.split_once('=') {
            out.push((k.to_string(), v.to_string()));
        }
        rest = &rest[len..];
    }
    Ok(out)
}

/// The relative path of an entry inside `dest`, or `None` for entries that are the subdir itself
/// or one of its parents.
fn relative(name: &str, subdir: &str) -> Result<Option<PathBuf>, TarError> {
    let name = name.trim_end_matches('/');
    if name.is_empty() || name.contains('\0') {
        return refuse("an entry has an empty name");
    }
    let inside = if subdir.is_empty() {
        name
    } else if name == subdir || subdir.starts_with(&format!("{name}/")) {
        return Ok(None);
    } else if let Some(rest) = name.strip_prefix(&format!("{subdir}/")) {
        rest
    } else {
        return refuse(format!("{name:?} is outside {subdir:?}"));
    };
    let mut rel = PathBuf::new();
    for part in inside.split('/') {
        if part.is_empty() || part == "." || part == ".." || part.contains('\\') {
            return refuse(format!("unsafe path {name:?}"));
        }
        rel.push(part);
    }
    Ok(Some(rel))
}

/// Refuse to touch `dest/rel` when a parent is a symlink.
fn check_parents(dest: &Path, rel: &Path) -> Result<(), TarError> {
    let mut at = dest.to_path_buf();
    let parent = rel.parent().unwrap_or(Path::new(""));
    for part in parent.components() {
        at.push(part);
        match std::fs::symlink_metadata(&at) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return refuse(format!(
                    "{} would be written through a symlink",
                    rel.display()
                ));
            }
            Ok(meta) if !meta.is_dir() => {
                return refuse(format!("{} is below a file", rel.display()));
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                std::fs::create_dir(&at)?;
            }
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

fn symlink_stays_inside(rel: &Path, target: &str) -> bool {
    if target.is_empty() || target.starts_with('/') || target.contains('\0') {
        return false;
    }
    let mut depth = i64::try_from(rel.components().count()).unwrap_or(i64::MAX) - 1;
    for component in Path::new(target).components() {
        match component {
            Component::Normal(_) => depth += 1,
            Component::CurDir => {}
            Component::ParentDir => {
                depth -= 1;
                if depth < 0 {
                    return false;
                }
            }
            _ => return false,
        }
    }
    true
}

/// Resolves every symlink of the extracted tree against the others, as the filesystem would, and
/// refuses one that leaves the destination or loops. `links` are the paths relative to the
/// destination with their targets.
fn check_link_graph(links: &[(PathBuf, String)]) -> Result<(), TarError> {
    const MAX_HOPS: usize = 40;
    let by_path: std::collections::BTreeMap<Vec<String>, &str> = links
        .iter()
        .map(|(rel, target)| (names(rel), target.as_str()))
        .collect();
    for (rel, target) in links {
        let outside = || {
            refuse(format!(
                "symlink {} points outside the plugin",
                rel.display()
            ))
        };
        let mut at: Vec<String> = names(rel);
        at.pop();
        let mut queue: std::collections::VecDeque<String> = split_target(target);
        let mut hops = 0;
        while let Some(part) = queue.pop_front() {
            match part.as_str() {
                "." => {}
                ".." => {
                    if at.pop().is_none() {
                        return outside();
                    }
                }
                _ => {
                    at.push(part);
                    if let Some(next) = by_path.get(&at) {
                        hops += 1;
                        if hops > MAX_HOPS {
                            return refuse(format!(
                                "symlink {} loops or chains too deeply",
                                rel.display()
                            ));
                        }
                        if next.starts_with('/') || next.is_empty() {
                            return outside();
                        }
                        at.pop();
                        for p in split_target(next).into_iter().rev() {
                            queue.push_front(p);
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

fn names(p: &Path) -> Vec<String> {
    p.components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect()
}

fn split_target(t: &str) -> std::collections::VecDeque<String> {
    t.split('/')
        .filter(|p| !p.is_empty())
        .map(str::to_owned)
        .collect()
}

fn untar<R: Read>(
    r: &mut R,
    subdir: &str,
    dest: &Path,
    links: &mut Vec<(PathBuf, String)>,
) -> Result<(), TarError> {
    let mut pax: Vec<(String, String)> = Vec::new();
    while let Some(block) = read_block(r)? {
        if block.iter().all(|b| *b == 0) {
            return Ok(());
        }
        let stored = octal(&block[148..156]);
        let sum: u64 = block
            .iter()
            .enumerate()
            .map(|(i, b)| {
                if (148..156).contains(&i) {
                    32
                } else {
                    u64::from(*b)
                }
            })
            .sum();
        if stored != Some(sum) {
            return refuse("bad archive header checksum");
        }
        let Some(size) = octal(&block[124..136]) else {
            return refuse("bad entry size");
        };
        let kind = block[156];
        let mut name = cstr(&block[0..100]);
        if &block[257..262] == b"ustar" {
            let prefix = cstr(&block[345..500]);
            if !prefix.is_empty() {
                name = format!("{prefix}/{name}");
            }
        }
        let mut link = cstr(&block[157..257]);
        let mode = octal(&block[100..108]).unwrap_or(0o644);
        match kind {
            b'g' => {
                read_data(r, size, false)?;
            }
            b'x' => {
                let data = read_data(r, size, true)?;
                pax = parse_pax(&data)?;
            }
            b'0' | 0 | b'5' | b'2' => {
                let mut size = size;
                for (k, v) in std::mem::take(&mut pax) {
                    match k.as_str() {
                        "path" => name = v,
                        "linkpath" => link = v,
                        "size" => size = v.parse().unwrap_or(size),
                        _ => {}
                    }
                }
                let Some(rel) = relative(&name, subdir)? else {
                    read_data(r, size, false)?;
                    continue;
                };
                let target = dest.join(&rel);
                if rel.as_os_str().is_empty() {
                    read_data(r, size, false)?;
                    continue;
                }
                check_parents(dest, &rel)?;
                match kind {
                    b'5' => {
                        match std::fs::symlink_metadata(&target) {
                            Ok(meta) if meta.is_dir() => {}
                            Ok(_) => return refuse(format!("{} already exists", rel.display())),
                            Err(_) => std::fs::create_dir(&target)?,
                        }
                        read_data(r, size, false)?;
                    }
                    b'2' => {
                        if !symlink_stays_inside(&rel, &link) {
                            return refuse(format!(
                                "symlink {} points outside the plugin",
                                rel.display()
                            ));
                        }
                        make_symlink(&link, &target)?;
                        links.push((rel.clone(), link.clone()));
                        read_data(r, size, false)?;
                    }
                    _ => {
                        let mut file = create_file(&target, mode)?;
                        let copied = std::io::copy(&mut r.take(size), &mut file)?;
                        file.flush()?;
                        if copied != size {
                            return refuse("truncated archive");
                        }
                        skip_padding(r, size)?;
                    }
                }
            }
            other => {
                return refuse(format!(
                    "unsupported archive entry type {:?} for {name:?}",
                    other as char
                ));
            }
        }
    }
    Ok(())
}

fn create_file(path: &Path, mode: u64) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(if mode & 0o111 != 0 { 0o755 } else { 0o644 });
    }
    #[cfg(not(unix))]
    let _ = mode;
    options.open(path)
}

#[cfg(unix)]
fn make_symlink(link: &str, target: &Path) -> Result<(), TarError> {
    std::os::unix::fs::symlink(link, target)?;
    Ok(())
}

#[cfg(not(unix))]
fn make_symlink(_link: &str, _target: &Path) -> Result<(), TarError> {
    refuse("symlinks are not supported on this platform")
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn entry(name: &str, kind: u8, link: &str, data: &[u8]) -> Vec<u8> {
        let mut h = [0u8; 512];
        h[..name.len()].copy_from_slice(name.as_bytes());
        h[100..107].copy_from_slice(b"0000644");
        let size = format!("{:011o}", data.len());
        h[124..135].copy_from_slice(size.as_bytes());
        h[156] = kind;
        h[157..157 + link.len()].copy_from_slice(link.as_bytes());
        h[257..262].copy_from_slice(b"ustar");
        h[148..156].fill(b' ');
        let sum: u32 = h.iter().map(|b| u32::from(*b)).sum();
        h[148..155].copy_from_slice(format!("{sum:06o}\0").as_bytes());
        let mut out = h.to_vec();
        out.extend_from_slice(data);
        out.resize(out.len().div_ceil(512) * 512, 0);
        out
    }

    /// Unpacks into the folder `in` of a temporary one, which nobody else writes to.
    fn run_untar(entries: &[Vec<u8>]) -> (tempfile::TempDir, Result<(), String>) {
        let dir = tempfile::tempdir().unwrap();
        let into = dir.path().join("in");
        std::fs::create_dir(&into).unwrap();
        let mut tar: Vec<u8> = entries.concat();
        tar.extend_from_slice(&[0u8; 1024]);
        let result = untar(&mut tar.as_slice(), "", &into, &mut Vec::new()).map_err(|e| match e {
            TarError::Io(e) => e.to_string(),
            TarError::Refused(why) => why,
        });
        (dir, result)
    }

    #[test]
    fn plain_entries_extract() {
        let (dir, r) = run_untar(&[entry("a/b.txt", b'0', "", b"hi")]);
        r.unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.path().join("in/a/b.txt")).unwrap(),
            "hi"
        );
    }

    #[test]
    fn traversal_and_absolute_names_are_refused() {
        for name in ["../x", "a/../../x", "/etc/x", "a/./b"] {
            let (dir, r) = run_untar(&[entry(name, b'0', "", b"x")]);
            assert!(r.is_err(), "{name}");
            assert!(!dir.path().join("x").exists(), "{name}");
        }
    }

    #[test]
    fn no_write_through_a_symlink_and_no_special_files() {
        let (_d, r) = run_untar(&[entry("l", b'2', "sub", b""), entry("l/x", b'0', "", b"x")]);
        assert!(r.unwrap_err().contains("symlink"));
        let (_d, r) = run_untar(&[entry("h", b'1', "a", b"")]);
        assert!(r.unwrap_err().contains("unsupported"));
        let (_d, r) = run_untar(&[entry("up", b'2', "../x", b"")]);
        assert!(r.unwrap_err().contains("outside"));
        let (_d, r) = run_untar(&[entry("d/up", b'2', "../x", b"")]);
        r.unwrap();
        let (_d, r) = run_untar(&[entry("d/up", b'2', "../../x", b"")]);
        assert!(r.is_err());
    }

    #[test]
    fn a_damaged_header_is_refused() {
        let mut e = entry("a", b'0', "", b"x");
        e[0] = b'b';
        let (_d, r) = run_untar(&[e]);
        assert!(r.unwrap_err().contains("checksum"));
    }
}

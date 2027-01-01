//! Blocking git and signature work of the marketplace flow (PL3b D12, D13). Callers run these in
//! `spawn_blocking`; nothing here touches the database.

use sha2::{Digest as _, Sha256};
use wrapt_plugin_sdk::git::{self, Source};
use wrapt_plugin_sdk::marketplace::{
    self, LOOKUP_FILE_NAMES, LOOKUP_SIGNATURE_FILE_NAMES, MAX_INDEX_BYTES,
};
use wrapt_plugin_sdk::refusal::Refusal;
use wrapt_plugin_sdk::signing::{self, AllowedSigners};

/// Where a marketplace's index is read from.
#[derive(Debug, Clone)]
pub(crate) struct IndexSource {
    pub source: Source,
    pub ref_name: Option<String>,
    pub subdir: String,
}

/// A marketplace index as it came from its repository, before any trust is placed in it. The order
/// from here on is always the same: [`verify`], then whose index it is and its number, and only
/// then what it says.
#[derive(Debug)]
pub(crate) struct FetchedIndex {
    /// The commit the files were read at.
    pub commit: String,
    /// The index file as bytes (what the signature covers).
    pub bytes: Vec<u8>,
    /// The detached signature, if the repository has one.
    pub signature: Option<Vec<u8>>,
}

impl FetchedIndex {
    /// The JSON of the index. Nothing in it was looked at.
    pub(crate) fn document(&self) -> Result<serde_json::Value, Refusal> {
        serde_json::from_slice(&self.bytes).map_err(|e| invalid(&e.to_string()))
    }

    /// The SHA-256 of the file.
    pub(crate) fn sha256(&self) -> String {
        format!("{:x}", Sha256::digest(&self.bytes))
    }
}

fn invalid(message: &str) -> Refusal {
    Refusal::IndexInvalid {
        pointer: String::new(),
        message: message.to_owned(),
    }
}

fn join(subdir: &str, name: &str) -> String {
    if subdir.is_empty() {
        name.to_owned()
    } else {
        format!("{subdir}/{name}")
    }
}

/// The first of `names` (the Wrapt name, then the one before the rename, ADR-0124) that exists
/// under `subdir` at `commit`.
fn read_first(
    repo: &std::path::Path,
    commit: &str,
    subdir: &str,
    names: &[&str],
) -> Result<Option<Vec<u8>>, Refusal> {
    for name in names {
        if let Some(bytes) = git::read_file_at(repo, commit, &join(subdir, name))? {
            return Ok(Some(bytes));
        }
    }
    Ok(None)
}

/// Fetches the repository shallowly into a throw-away directory and reads the index and its
/// signature at the fetched commit.
pub(crate) fn fetch_index(from: &IndexSource) -> Result<FetchedIndex, Refusal> {
    let scratch = tempfile::tempdir().map_err(|e| Refusal::FetchFailed(e.to_string()))?;
    let repo = scratch.path().join("repo");
    let commit = git::fetch_ref(&from.source, from.ref_name.as_deref(), &repo)?;
    let bytes = read_first(&repo, &commit, &from.subdir, &LOOKUP_FILE_NAMES)?
        .ok_or(Refusal::IndexMissing)?;
    let signature = read_first(&repo, &commit, &from.subdir, &LOOKUP_SIGNATURE_FILE_NAMES)?;
    if bytes.len() > MAX_INDEX_BYTES {
        let message = format!("the index is larger than {MAX_INDEX_BYTES} bytes");
        return Err(invalid(&message));
    }
    Ok(FetchedIndex {
        commit,
        bytes,
        signature,
    })
}

/// Verifies the index signature against `keys` (public key lines).
pub(crate) fn verify(fetched: &FetchedIndex, keys: &[String]) -> Result<(), Refusal> {
    let signers = AllowedSigners::new(keys)?;
    signing::verify_index(&fetched.bytes, fetched.signature.as_deref(), &signers)
}

/// A plugin version fetched and verified against its pins (D2, D3): the repository is kept in a
/// throw-away directory until the value is dropped, so the bytes can be extracted from it.
#[derive(Debug)]
pub(crate) struct Verified {
    _scratch: tempfile::TempDir,
    repo: std::path::PathBuf,
    /// The pinned commit (equal to the index's).
    pub commit: String,
    /// The verified archive hash (equal to the index's).
    pub sha256: String,
    /// `wrapt-plugin.json` (else `workplace-plugin.json`) at the pinned commit.
    pub manifest_text: String,
    /// The tag signature was verified with an approved key.
    pub tag_verified: bool,
}

/// What the index pins for one version of a plugin.
#[derive(Debug, Clone)]
pub(crate) struct Pins {
    pub subdir: String,
    pub tag: Option<String>,
    pub commit: String,
    pub sha256: String,
}

/// Fetches a version by tag or by commit, checks the signature policy (a marketplace with
/// approved `keys` requires a signed tag), the commit pin and the archive hash, and reads the
/// manifest.
pub(crate) fn fetch_release(
    source: &Source,
    pins: &Pins,
    keys: &[String],
) -> Result<Verified, Refusal> {
    let scratch = tempfile::tempdir().map_err(|e| Refusal::FetchFailed(e.to_string()))?;
    let repo = scratch.path().join("repo");
    let mut tag_verified = false;
    match &pins.tag {
        Some(tag) => {
            let actual = git::fetch_tag(source, tag, &repo)?;
            if keys.is_empty() {
                if actual != pins.commit {
                    return Err(Refusal::CommitMismatch {
                        expected: pins.commit.clone(),
                        actual,
                    });
                }
            } else {
                let signers = AllowedSigners::new(keys)?;
                signing::verify_tag(&repo, tag, &pins.commit, &signers)?;
                tag_verified = true;
            }
        }
        None => {
            if !keys.is_empty() {
                return Err(Refusal::TagUnsigned(format!(
                    "the entry for commit {} has no tag, and the marketplace is signed",
                    pins.commit
                )));
            }
            git::fetch_commit(source, &pins.commit, &repo)?;
        }
    }
    let actual = git::archive_hash(&repo, &pins.commit, &pins.subdir)?;
    if actual != pins.sha256 {
        return Err(Refusal::HashMismatch {
            expected: pins.sha256.clone(),
            actual,
        });
    }
    let bytes = read_first(
        &repo,
        &pins.commit,
        &pins.subdir,
        &wrapt_plugin_sdk::manifest::LOOKUP_FILE_NAMES,
    )?
    .ok_or(Refusal::ManifestMissing)?;
    let manifest_text = String::from_utf8(bytes)
        .map_err(|_| Refusal::ManifestInvalid("the manifest is not UTF-8 text".into()))?;
    Ok(Verified {
        _scratch: scratch,
        repo,
        commit: pins.commit.clone(),
        sha256: pins.sha256.clone(),
        manifest_text,
        tag_verified,
    })
}

/// The verified bytes extracted into a staging directory under `<store>/.staging/`, not yet
/// published. Dropping it removes the directory, so every exit path cleans up.
#[derive(Debug)]
pub(crate) struct Staged {
    _stage: tempfile::TempDir,
    /// The extracted tree.
    pub tree: std::path::PathBuf,
}

/// Extracts the verified bytes into a staging directory (nothing is published yet).
pub(crate) fn stage_content(
    verified: &Verified,
    subdir: &str,
    store: &std::path::Path,
) -> Result<Staged, Refusal> {
    let io = |e: std::io::Error| Refusal::FetchFailed(e.to_string());
    let staging_root = store.join(".staging");
    std::fs::create_dir_all(&staging_root).map_err(io)?;
    let stage = tempfile::Builder::new()
        .prefix("stage-")
        .tempdir_in(&staging_root)
        .map_err(io)?;
    let tree = stage.path().join("tree");
    git::extract(&verified.repo, &verified.commit, subdir, &tree)?;
    Ok(Staged {
        _stage: stage,
        tree,
    })
}

/// Publishes a validated staged tree with an atomic rename to `<store>/by-hash/<sha256>/`. A
/// directory with that hash is reused untouched.
pub(crate) fn publish_staged(
    staged: &Staged,
    sha256: &str,
    store: &std::path::Path,
) -> Result<(), Refusal> {
    let io = |e: std::io::Error| Refusal::FetchFailed(e.to_string());
    let by_hash = store.join("by-hash");
    std::fs::create_dir_all(&by_hash).map_err(io)?;
    let target = by_hash.join(sha256);
    if target.is_dir() {
        return Ok(());
    }
    match std::fs::rename(&staged.tree, &target) {
        Ok(()) => Ok(()),
        // Another install published the same bytes first.
        Err(_) if target.is_dir() => Ok(()),
        Err(e) => Err(io(e)),
    }
}

/// What the index pins for one version, after the fetched bytes were checked against it.
#[derive(Debug, Clone)]
pub(crate) struct Release {
    pub commit: String,
    pub sha256: String,
    /// The tag signature was verified with an approved key.
    pub tag_verified: bool,
}

/// How long the download of a package may take.
const ARCHIVE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(900);

/// Downloads the archive of a process plugin into `into` and checks its size and its hash. The
/// index that names the hash was verified when it was read, so nothing else about the archive is
/// trusted before this.
pub(crate) async fn fetch_archive(
    entry: &marketplace::ArchiveEntry,
    allow_local: bool,
    into: &std::path::Path,
) -> Result<std::path::PathBuf, Refusal> {
    use wrapt_plugin_sdk::package::{self, MAX_ARCHIVE_BYTES};
    let failed = |e: &dyn std::fmt::Display| Refusal::FetchFailed(e.to_string());
    let to = into.join("package.zip");
    if let Some(path) = entry.url.strip_prefix("file://") {
        if !allow_local {
            return Err(Refusal::FetchFailed(
                "packages from a local path are not allowed on this server".to_owned(),
            ));
        }
        let size = tokio::fs::metadata(path)
            .await
            .map_err(|e| failed(&e))?
            .len();
        if size > MAX_ARCHIVE_BYTES {
            return Err(failed(&"the package is too large"));
        }
        tokio::fs::copy(path, &to).await.map_err(|e| failed(&e))?;
    } else {
        download(&entry.url, &to, MAX_ARCHIVE_BYTES).await?;
    }
    let archive = to.clone();
    let actual = tokio::task::spawn_blocking(move || package::sha256(&archive))
        .await
        .map_err(|e| failed(&e))?
        .map_err(|e| failed(&e))?;
    if actual != entry.sha256 {
        return Err(Refusal::HashMismatch {
            expected: entry.sha256.clone(),
            actual,
        });
    }
    Ok(to)
}

async fn download(url: &str, to: &std::path::Path, most: u64) -> Result<(), Refusal> {
    use tokio::io::AsyncWriteExt as _;
    // The address may hold a signed query: errors do not repeat it.
    let failed = |e: reqwest::Error| Refusal::FetchFailed(e.without_url().to_string());
    let disk = |e: std::io::Error| Refusal::FetchFailed(e.to_string());
    crate::service_tier::client::rustls_provider();
    let client = reqwest::Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::limited(5))
        .connect_timeout(std::time::Duration::from_secs(20))
        .timeout(ARCHIVE_TIMEOUT)
        .build()
        .map_err(failed)?;
    let mut answer = client
        .get(url)
        .header(reqwest::header::USER_AGENT, "wrapt")
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(failed)?;
    let mut file = tokio::fs::File::create_new(to).await.map_err(disk)?;
    let mut size = 0;
    while let Some(chunk) = answer.chunk().await.map_err(failed)? {
        size += chunk.len() as u64;
        if size > most {
            return Err(Refusal::FetchFailed("the package is too large".to_owned()));
        }
        file.write_all(&chunk).await.map_err(disk)?;
    }
    file.flush().await.map_err(disk)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use std::path::Path;

    use super::*;

    fn sh(dir: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .current_dir(dir)
            .args([
                "-c",
                "commit.gpgsign=false",
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.example",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    }

    /// A one-commit repository with the given files; returns its path guard.
    fn repo(files: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        sh(dir.path(), &["init", "-q", "-b", "main"]);
        for (name, text) in files {
            std::fs::write(dir.path().join(name), text).unwrap();
        }
        sh(dir.path(), &["add", "-A"]);
        sh(dir.path(), &["commit", "-q", "-m", "one"]);
        dir
    }

    fn index(id: &str) -> String {
        format!(r#"{{"marketplace":{{"id":"{id}","name":"Example"}},"plugins":[]}}"#)
    }

    fn fetch(dir: &tempfile::TempDir) -> Result<FetchedIndex, Refusal> {
        fetch_index(&IndexSource {
            source: Source::Local(dir.path().to_path_buf()),
            ref_name: None,
            subdir: String::new(),
        })
    }

    fn id(index: &FetchedIndex) -> String {
        let head = marketplace::read_head(&index.document().unwrap());
        head.unwrap().id
    }

    #[test]
    fn the_index_is_read_under_the_wrapt_name_or_the_one_before_the_rename() {
        let new = repo(&[
            ("wrapt-marketplace.json", &index("new")),
            ("wrapt-marketplace.json.sig", "sig-new"),
        ]);
        let got = fetch(&new).unwrap();
        assert_eq!(id(&got), "new");
        assert_eq!(got.signature.as_deref(), Some(&b"sig-new"[..]));
        // A repository published before the sweep.
        let old = repo(&[
            ("workplace-marketplace.json", &index("old")),
            ("workplace-marketplace.json.sig", "sig-old"),
        ]);
        let got = fetch(&old).unwrap();
        assert_eq!(id(&got), "old");
        assert_eq!(got.signature.as_deref(), Some(&b"sig-old"[..]));
        // The new name wins when both exist.
        let both = repo(&[
            ("wrapt-marketplace.json", &index("new")),
            ("workplace-marketplace.json", &index("old")),
        ]);
        assert_eq!(id(&fetch(&both).unwrap()), "new");
        let none = repo(&[("README", "x")]);
        assert!(matches!(fetch(&none), Err(Refusal::IndexMissing)));
    }

    #[test]
    fn the_manifest_is_read_under_the_wrapt_name_or_the_one_before_the_rename() {
        for (files, expect) in [
            (vec![("wrapt-plugin.json", "{\"n\":1}")], Some("{\"n\":1}")),
            (
                vec![("workplace-plugin.json", "{\"o\":1}")],
                Some("{\"o\":1}"),
            ),
            (
                vec![
                    ("wrapt-plugin.json", "{\"n\":1}"),
                    ("workplace-plugin.json", "{\"o\":1}"),
                ],
                Some("{\"n\":1}"),
            ),
            (vec![("README", "x")], None),
        ] {
            let dir = repo(&files);
            let commit = sh(dir.path(), &["rev-parse", "HEAD"]);
            let got = read_first(
                dir.path(),
                &commit,
                "",
                &wrapt_plugin_sdk::manifest::LOOKUP_FILE_NAMES,
            )
            .unwrap();
            assert_eq!(
                got.as_deref().map(|b| std::str::from_utf8(b).unwrap()),
                expect
            );
        }
    }
}

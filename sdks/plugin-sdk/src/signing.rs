//! SSH signatures of the marketplace index and of plugin tags (ADR-0115 section 5, PL3b D1, D2,
//! D4), checked with `ssh-keygen -Y verify` and `git verify-tag`.
//!
//! Signer keys always come from the caller (the keys an admin approved), never from the object
//! under verification.

use std::path::{Path, PathBuf};

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD};
use sha2::{Digest, Sha256};

use crate::marketplace::{INDEX_NAMESPACE, LEGACY_INDEX_NAMESPACE};
use crate::proc::{LOCAL_TIMEOUT, Scratch, git, run};
use crate::refusal::Refusal;

/// The principal of every approved key in the allowed-signers files.
pub const PRINCIPAL: &str = "marketplace";
/// The `ssh-keygen -Y` namespace git uses for tags.
pub const TAG_NAMESPACE: &str = "git";

fn bad_key(why: &str) -> Refusal {
    Refusal::invalid("/marketplace/keys", why)
}

/// The kind of key that the official marketplace is signed with.
pub const OFFICIAL_KIND: &str = "ssh-ed25519";

/// Any length but none at all.
const ANY: usize = 0;

/// The kinds of key that `ssh-keygen -Y` signs with, and the lengths of the fields behind the kind.
const KINDS: &[(&str, &[usize])] = &[
    (OFFICIAL_KIND, &[32]),
    ("sk-ssh-ed25519@openssh.com", &[32, ANY]),
    ("ecdsa-sha2-nistp256", &[8, 65]),
    ("ecdsa-sha2-nistp384", &[8, 97]),
    ("ecdsa-sha2-nistp521", &[8, 133]),
    ("sk-ecdsa-sha2-nistp256@openssh.com", &[8, 65, ANY]),
    ("ssh-rsa", &[ANY, ANY]),
];

/// The fields of a key, each of which has its length in front: none when one is cut off or
/// something is left at the end.
fn fields(mut raw: &[u8]) -> Option<Vec<&[u8]>> {
    let mut found = Vec::new();
    while !raw.is_empty() {
        let (len, rest) = raw.split_first_chunk::<4>()?;
        let (field, rest) =
            rest.split_at_checked(usize::try_from(u32::from_be_bytes(*len)).ok()?)?;
        found.push(field);
        raw = rest;
    }
    Some(found)
}

/// Split a public key line into its type and base64 blob, checking that the blob is a whole key of
/// that type. `ssh-keygen` stops at a line that it cannot read, so such a key checks nothing.
fn key_parts(line: &str) -> Result<(&str, &str, Vec<u8>), Refusal> {
    let mut parts = line.split_whitespace();
    let (Some(kind), Some(blob)) = (parts.next(), parts.next()) else {
        return Err(bad_key("a key line is `<type> <base64> [comment]`"));
    };
    let raw = STANDARD
        .decode(blob)
        .map_err(|_| bad_key("the key is not valid base64"))?;
    let fields = fields(&raw).ok_or_else(|| bad_key("the key is not complete"))?;
    let Some((named, fields)) = fields.split_first() else {
        return Err(bad_key("the key is empty"));
    };
    if *named != kind.as_bytes() {
        return Err(bad_key("the key blob does not match its type"));
    }
    let Some((_, lengths)) = KINDS.iter().find(|(known, _)| *known == kind) else {
        return Err(bad_key("this kind of key is not supported"));
    };
    let fits = |(field, len): (&&[u8], &usize)| match *len {
        ANY => !field.is_empty(),
        len => field.len() == len,
    };
    if fields.len() != lengths.len() || !fields.iter().zip(*lengths).all(fits) {
        return Err(bad_key("the key is not complete"));
    }
    Ok((kind, blob, raw))
}

/// The fingerprint of a public key line, `SHA256:<base64 without padding>`: the same text as
/// `ssh-keygen -l -E sha256`.
///
/// # Errors
/// [`Refusal::IndexInvalid`] when the line is not a public key.
pub fn fingerprint(public_key_line: &str) -> Result<String, Refusal> {
    let (_, _, raw) = key_parts(public_key_line)?;
    Ok(format!(
        "SHA256:{}",
        STANDARD_NO_PAD.encode(Sha256::digest(&raw))
    ))
}

/// A temporary allowed-signers file per namespace, built from approved keys and removed on drop.
#[derive(Debug)]
pub struct AllowedSigners {
    dir: Scratch,
    keys: usize,
}

impl AllowedSigners {
    /// Write the files for `keys` (public key lines; comments are dropped).
    ///
    /// # Errors
    /// [`Refusal::IndexInvalid`] for a line that is not a public key, [`Refusal::FetchFailed`]
    /// when the files cannot be written.
    pub fn new(keys: &[String]) -> Result<Self, Refusal> {
        let mut index = String::new();
        let mut tags = String::new();
        for key in keys {
            let (kind, blob, _) = key_parts(key)?;
            index.push_str(&format!(
                "{PRINCIPAL} namespaces=\"{INDEX_NAMESPACE},{LEGACY_INDEX_NAMESPACE}\" {kind} {blob}\n"
            ));
            tags.push_str(&format!(
                "{PRINCIPAL} namespaces=\"{TAG_NAMESPACE}\" {kind} {blob}\n"
            ));
        }
        let dir = Scratch::new().map_err(|e| Refusal::FetchFailed(e.to_string()))?;
        for (name, text) in [("index", index), ("tags", tags)] {
            std::fs::write(dir.path().join(name), text)
                .map_err(|e| Refusal::FetchFailed(e.to_string()))?;
        }
        Ok(Self {
            dir,
            keys: keys.len(),
        })
    }

    /// The file for the index namespace.
    #[must_use]
    pub fn index_file(&self) -> PathBuf {
        self.dir.path().join("index")
    }

    /// The file for git's tag namespace.
    #[must_use]
    pub fn tag_file(&self) -> PathBuf {
        self.dir.path().join("tags")
    }

    /// How many keys were approved.
    #[must_use]
    pub fn len(&self) -> usize {
        self.keys
    }

    /// True when no key was approved (nothing verifies).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.keys == 0
    }
}

fn io(e: &std::io::Error) -> Refusal {
    Refusal::FetchFailed(e.to_string())
}

/// Verify the detached signature of the index with the approved keys.
///
/// # Errors
/// [`Refusal::IndexSignatureMissing`] when `sig_bytes` is `None` or empty,
/// [`Refusal::IndexSignatureInvalid`] when it does not verify (wrong key, changed index, damaged
/// signature, no approved key), [`Refusal::FetchFailed`] when `ssh-keygen` cannot run.
pub fn verify_index(
    index_bytes: &[u8],
    sig_bytes: Option<&[u8]>,
    keys: &AllowedSigners,
) -> Result<(), Refusal> {
    let sig = match sig_bytes {
        Some(s) if !s.iter().all(u8::is_ascii_whitespace) => s,
        _ => return Err(Refusal::IndexSignatureMissing),
    };
    if keys.is_empty() {
        return Err(Refusal::IndexSignatureInvalid("no approved keys".into()));
    }
    let work = Scratch::new().map_err(|e| io(&e))?;
    let sig_path = work.path().join("index.sig");
    std::fs::write(&sig_path, sig).map_err(|e| io(&e))?;
    // The Wrapt namespace first, then the one signatures made before the rename carry (ADR-0124).
    let mut last = String::new();
    for namespace in [INDEX_NAMESPACE, LEGACY_INDEX_NAMESPACE] {
        let mut cmd = std::process::Command::new("ssh-keygen");
        cmd.args(["-Y", "verify", "-f"])
            .arg(keys.index_file())
            .args(["-I", PRINCIPAL, "-n", namespace, "-s"])
            .arg(&sig_path);
        let out = run(&mut cmd, Some(index_bytes), LOCAL_TIMEOUT).map_err(Refusal::FetchFailed)?;
        if out.status.success() {
            return Ok(());
        }
        if namespace == INDEX_NAMESPACE {
            last = out.stderr_trimmed();
            if last.is_empty() {
                last = String::from_utf8_lossy(&out.stdout).trim().to_string();
            }
        }
    }
    Err(Refusal::IndexSignatureInvalid(last))
}

/// Verify that tag `tag` of the repository at `repo_dir` is an SSH-signed annotated tag made
/// with an approved key and that it peels to `expected_commit`.
///
/// # Errors
/// [`Refusal::TagMissing`], [`Refusal::TagUnsigned`] (lightweight or unsigned annotated tag),
/// [`Refusal::TagSignatureInvalid`] (wrong key, damaged signature, no approved key) and
/// [`Refusal::CommitMismatch`].
pub fn verify_tag(
    repo_dir: &Path,
    tag: &str,
    expected_commit: &str,
    keys: &AllowedSigners,
) -> Result<(), Refusal> {
    let actual = crate::git::peel(repo_dir, tag)?;
    let reference = format!("refs/tags/{tag}");
    let mut cmd = git(Some(repo_dir), false);
    cmd.args(["cat-file", "-t"]).arg(&reference);
    let kind = run(&mut cmd, None, LOCAL_TIMEOUT).map_err(Refusal::FetchFailed)?;
    if String::from_utf8_lossy(&kind.stdout).trim() != "tag" {
        return Err(Refusal::TagUnsigned(tag.to_string()));
    }
    let mut cmd = git(Some(repo_dir), false);
    cmd.args(["cat-file", "tag"]).arg(&reference);
    let object = run(&mut cmd, None, LOCAL_TIMEOUT).map_err(Refusal::FetchFailed)?;
    let text = String::from_utf8_lossy(&object.stdout);
    if !(text.contains("-----BEGIN ") && text.contains("SIGNATURE-----")) {
        return Err(Refusal::TagUnsigned(tag.to_string()));
    }
    if keys.is_empty() {
        return Err(Refusal::TagSignatureInvalid {
            tag: tag.to_string(),
            detail: "no approved keys".into(),
        });
    }
    let mut cmd = git(Some(repo_dir), false);
    cmd.args(["-c", "gpg.format=ssh", "-c"])
        .arg(format!(
            "gpg.ssh.allowedSignersFile={}",
            keys.tag_file().display()
        ))
        .arg("verify-tag")
        .arg(&reference);
    let out = run(&mut cmd, None, LOCAL_TIMEOUT).map_err(Refusal::FetchFailed)?;
    if !out.status.success() {
        return Err(Refusal::TagSignatureInvalid {
            tag: tag.to_string(),
            detail: out.stderr_trimmed(),
        });
    }
    if actual != expected_commit {
        return Err(Refusal::CommitMismatch {
            expected: expected_commit.to_string(),
            actual,
        });
    }
    Ok(())
}

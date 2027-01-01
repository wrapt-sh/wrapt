//! `xtask marketplace-check` and `xtask marketplace-pin` (ADR-0115, PL3b): the static checks of a
//! marketplace repository and the helper that computes a version's pin.
//!
//! A marketplace directory holds `wrapt-marketplace.json`. It is checked against the JSON
//! Schema and the SDK's semantic rules ([`wrapt_plugin_sdk::marketplace::parse`]); every
//! problem names the JSON pointer of the offending value. A plugin entry whose `subdir` exists
//! under the directory also has its `wrapt-plugin.json` checked (schema, SDK rules, and that
//! its id, kind and tier equal the entry's), which is how the template's sample plugin is covered.
//! `--verify` recomputes each entry's `sha256` from a git repository; it is off by default
//! because it needs the plugin's history.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command as Process;

use anyhow::{Context, Result, bail};
use wrapt_plugin_sdk::git;
use wrapt_plugin_sdk::manifest;
use wrapt_plugin_sdk::marketplace::{self, LOOKUP_SIGNATURE_FILE_NAMES, Marketplace};
use wrapt_plugin_sdk::refusal::Refusal;
use wrapt_plugin_sdk::{MARKETPLACE_SCHEMA_JSON, SCHEMA_JSON};

/// The index file name.
pub const INDEX_FILE: &str = "wrapt-marketplace.json";
/// A plugin manifest file name.
pub const MANIFEST_FILE: &str = "wrapt-plugin.json";

/// One finding: a file, a JSON pointer into it and what is wrong.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    /// The file, as printed.
    pub file: String,
    /// JSON pointer (empty for the whole document).
    pub pointer: String,
    /// What is wrong.
    pub message: String,
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}: {}", self.file, self.pointer, self.message)
    }
}

fn problem(file: &str, pointer: impl Into<String>, message: impl Into<String>) -> Problem {
    Problem {
        file: file.to_string(),
        pointer: pointer.into(),
        message: message.into(),
    }
}

/// Schema errors of a document, each with the pointer of the value it concerns.
fn schema_problems(schema_json: &str, doc: &serde_json::Value, file: &str) -> Result<Vec<Problem>> {
    let schema: serde_json::Value =
        serde_json::from_str(schema_json).context("an embedded schema is not JSON")?;
    let validator = jsonschema::validator_for(&schema)
        .map_err(|e| anyhow::anyhow!("an embedded schema is invalid: {e}"))?;
    Ok(validator
        .iter_errors(doc)
        .map(|e| problem(file, e.instance_path().to_string(), e.to_string()))
        .collect())
}

/// Check one marketplace directory: the index and the manifests of entries that exist locally.
///
/// # Errors
/// Only when an embedded schema is broken; findings are returned, not raised.
pub fn check_dir(dir: &Path) -> Result<Vec<Problem>> {
    let index_path = dir.join(INDEX_FILE);
    let file = index_path.display().to_string();
    let Ok(text) = fs::read_to_string(&index_path) else {
        return Ok(vec![problem(
            &file,
            "",
            format!("cannot read {INDEX_FILE} in {}", dir.display()),
        )]);
    };
    let doc: serde_json::Value = match serde_json::from_str(&text) {
        Ok(doc) => doc,
        Err(e) => return Ok(vec![problem(&file, "", format!("not JSON: {e}"))]),
    };
    let mut problems = schema_problems(MARKETPLACE_SCHEMA_JSON, &doc, &file)?;
    if !problems.is_empty() {
        return Ok(problems);
    }
    let index = match marketplace::parse(&text) {
        Ok(index) => index,
        Err(Refusal::IndexInvalid { pointer, message }) => {
            return Ok(vec![problem(&file, pointer, message)]);
        }
        Err(other) => return Ok(vec![problem(&file, "", other.to_string())]),
    };
    let signed = !index.marketplace.keys.is_empty()
        || LOOKUP_SIGNATURE_FILE_NAMES
            .iter()
            .any(|name| dir.join(name).exists());
    if signed && index.serial.is_none() {
        problems.push(problem(&file, "/serial", "a signed index needs a number"));
    }
    problems.extend(check_manifests(dir, &index)?);
    Ok(problems)
}

/// The manifests that sit next to the index, one per entry whose `subdir` exists under `dir`.
fn check_manifests(dir: &Path, index: &Marketplace) -> Result<Vec<Problem>> {
    let mut problems = Vec::new();
    for (i, entry) in index.plugins.iter().enumerate() {
        if entry.subdir.is_empty() {
            continue;
        }
        let path = dir.join(&entry.subdir).join(MANIFEST_FILE);
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let file = path.display().to_string();
        let doc: serde_json::Value = match serde_json::from_str(&text) {
            Ok(doc) => doc,
            Err(e) => {
                problems.push(problem(&file, "", format!("not JSON: {e}")));
                continue;
            }
        };
        let schema = schema_problems(SCHEMA_JSON, &doc, &file)?;
        if !schema.is_empty() {
            problems.extend(schema);
            continue;
        }
        let manifest = match manifest::parse(&text) {
            Ok(m) => m,
            Err(e) => {
                problems.push(problem(&file, "", e.to_string()));
                continue;
            }
        };
        let p = &manifest.plugin;
        if p.id != entry.id {
            problems.push(problem(
                &file,
                "/plugin/id",
                format!(
                    "the manifest id {:?} differs from index entry /plugins/{i}/id {:?}",
                    p.id, entry.id
                ),
            ));
        }
        if p.kind != entry.kind {
            problems.push(problem(
                &file,
                "/plugin/kind",
                format!("differs from index entry /plugins/{i}/kind"),
            ));
        }
        if p.tier != entry.tier {
            problems.push(problem(
                &file,
                "/plugin/tier",
                format!("differs from index entry /plugins/{i}/tier"),
            ));
        }
        if p.tier == manifest::Tier::Content
            && let Some(plugin_dir) = path.parent()
            && let Err(refusals) = wrapt_plugin_sdk::content::validate_tree(&manifest, plugin_dir)
        {
            for r in refusals {
                let target = plugin_dir.join(&r.path).display().to_string();
                problems.push(problem(
                    &target,
                    r.pointer,
                    format!("{}: {}", r.code, r.reason),
                ));
            }
        }
    }
    Ok(problems)
}

/// Recompute every version's `sha256` from `repo` and compare with the index. A version whose
/// commit is not in `repo` is skipped (shallow history), and the skip is printed.
///
/// # Errors
/// When the index cannot be read or parsed.
pub fn verify_pins(dir: &Path, repo: &Path) -> Result<Vec<Problem>> {
    let index_path = dir.join(INDEX_FILE);
    let file = index_path.display().to_string();
    let text = fs::read_to_string(&index_path)
        .with_context(|| format!("reading {}", index_path.display()))?;
    let index = marketplace::parse(&text).map_err(|e| anyhow::anyhow!("{e}"))?;
    let mut problems = Vec::new();
    for (i, entry) in index.plugins.iter().enumerate() {
        for (j, v) in entry.versions.iter().enumerate() {
            let at = format!("/plugins/{i}/versions/{j}");
            if !commit_exists(repo, &v.commit) {
                eprintln!(
                    "skipped {at}: commit {} is not in {}",
                    v.commit,
                    repo.display()
                );
                continue;
            }
            match git::archive_hash(repo, &v.commit, &entry.subdir) {
                Ok(hash) if hash == v.sha256 => {}
                Ok(hash) => problems.push(problem(
                    &file,
                    format!("{at}/sha256"),
                    format!("the index says {}, git archive gives {hash}", v.sha256),
                )),
                Err(e) => problems.push(problem(&file, format!("{at}/sha256"), e.to_string())),
            }
        }
    }
    Ok(problems)
}

fn commit_exists(repo: &Path, commit: &str) -> bool {
    Process::new("git")
        .current_dir(repo)
        .args(["cat-file", "-e", &format!("{commit}^{{commit}}")])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// What to pin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reference {
    /// A tag, peeled to its commit.
    Tag(String),
    /// A commit id (or any revision that names one).
    Commit(String),
}

/// A version's pin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pin {
    /// The full 40-digit commit.
    pub commit: String,
    /// SHA-256 of the `git archive` of the commit and subdir.
    pub sha256: String,
}

/// Compute the pin of `reference` in `repo` for `subdir` (empty for the whole tree).
///
/// # Errors
/// When the reference does not exist or git fails.
pub fn pin(repo: &Path, reference: &Reference, subdir: &str) -> Result<Pin> {
    let commit = match reference {
        Reference::Tag(tag) => git::peel(repo, tag).map_err(|e| anyhow::anyhow!("{e}"))?,
        Reference::Commit(rev) => {
            if rev.starts_with('-') {
                bail!("{rev:?} is not a commit");
            }
            let out = Process::new("git")
                .current_dir(repo)
                .args(["rev-parse", "--verify", "--quiet"])
                .arg(format!("{rev}^{{commit}}"))
                .output()
                .context("running git")?;
            let id = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !out.status.success() || id.len() != 40 {
                bail!("{rev:?} is not a commit of {}", repo.display());
            }
            id
        }
    };
    let sha256 = git::archive_hash(repo, &commit, subdir).map_err(|e| anyhow::anyhow!("{e}"))?;
    Ok(Pin { commit, sha256 })
}

/// `cargo xtask marketplace-check <dir>... [--verify [--repo <dir>]]`.
///
/// # Errors
/// When an embedded schema is broken or `--verify` cannot read an index.
pub fn run_check(dirs: &[PathBuf], verify: bool, repo: Option<&Path>) -> Result<i32> {
    let mut failed = 0usize;
    for dir in dirs {
        let mut problems = check_dir(dir)?;
        if verify && problems.is_empty() {
            problems.extend(verify_pins(dir, repo.unwrap_or_else(|| Path::new(".")))?);
        }
        if problems.is_empty() {
            println!("marketplace-check: {} ok", dir.display());
        }
        for p in &problems {
            eprintln!("marketplace-check: {p}");
        }
        failed += problems.len();
    }
    if failed > 0 {
        eprintln!("marketplace-check: {failed} problem(s)");
        return Ok(1);
    }
    Ok(0)
}

/// `cargo xtask marketplace-pin --repo <dir> (--tag <t> | --commit <c>) [--subdir <d>]`.
///
/// # Errors
/// When the reference does not exist or git fails.
pub fn run_pin(repo: &Path, reference: &Reference, subdir: &str) -> Result<i32> {
    let pin = pin(repo, reference, subdir)?;
    println!("commit {}", pin.commit);
    println!("sha256 {}", pin.sha256);
    Ok(0)
}

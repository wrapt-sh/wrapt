//! Immutable prompt locks shared by `build.rs` and embedded-source registration (plan D4).
//!
//! Each nonempty lock line is `<name>/v<N>.md.j2 sha256=<64 hex digits>`, with paths relative
//! to `prompts/`. Blank lines, CRLF and trailing whitespace are accepted. Hashes cover exact
//! source bytes; frontmatter and templates are interpreted only by the implementation crate.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use sha2::{Digest, Sha256};

/// One prompt embedded with `include_str!` by its owning crate.
#[derive(Debug, Clone, Copy)]
pub struct PromptSource {
    /// Path relative to `prompts/`, for example `tasks/summarize/v1.md.j2`.
    pub path: &'static str,
    /// Exact contents of the versioned source file.
    pub source: &'static str,
}

/// Embedded lock text and sources, verified again when the owning crate registers its routes.
#[derive(Debug, Clone, Copy)]
pub struct PromptSet {
    /// The owning crate's embedded `prompts.lock` text.
    pub lock: &'static str,
    /// The owning crate's complete set of embedded prompt sources.
    pub sources: &'static [PromptSource],
}

impl PromptSet {
    /// Verifies source membership and exact hashes against the embedded lock.
    /// No frontmatter or template parsing is performed.
    ///
    /// # Errors
    /// Every malformed or duplicate entry, changed version, unlocked source or missing source.
    /// An unlocked source's error is the exact lock line to add.
    pub fn verify(&self) -> Result<(), Vec<String>> {
        let mut errors = Vec::new();
        let mut sources = BTreeMap::new();
        for source in self.sources {
            if !valid_prompt_path(source.path) {
                errors.push(format!("invalid prompt path: {}", source.path));
                continue;
            }
            if sources
                .insert(source.path.to_owned(), digest(source.source.as_bytes()))
                .is_some()
            {
                errors.push(format!("duplicate prompt source: {}", source.path));
            }
        }
        check(self.lock, &sources, &mut errors);
        finish(errors)
    }
}

/// Verifies `<crate_dir>/prompts/**/v*.md.j2` against `<crate_dir>/prompts.lock`.
/// Call this from the owning crate's `build.rs`, alongside rerun directives for both paths.
///
/// ```no_run
/// use std::path::Path;
/// use wrapt_ai_api::prompts::verify_lock;
///
/// let crate_dir = std::env::var("CARGO_MANIFEST_DIR")?;
/// if let Err(errors) = verify_lock(Path::new(&crate_dir)) {
///     panic!("{}", errors.join("\n"));
/// }
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
///
/// # Errors
/// Filesystem failures and all lock violations. A changed source reports
/// `versions are immutable: add v<N+1>`; an unlocked source reports the exact line to add.
pub fn verify_lock(crate_dir: &Path) -> Result<(), Vec<String>> {
    let mut errors = Vec::new();
    let lock = match fs::read_to_string(crate_dir.join("prompts.lock")) {
        Ok(lock) => lock,
        Err(error) => {
            errors.push(format!("cannot read prompts.lock: {error}"));
            String::new()
        }
    };
    let mut sources = BTreeMap::new();
    let root = crate_dir.join("prompts");
    collect_sources(&root, &root, &mut sources, &mut errors);
    check(&lock, &sources, &mut errors);
    finish(errors)
}

fn finish(errors: Vec<String>) -> Result<(), Vec<String>> {
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn valid_prompt_path(path: &str) -> bool {
    if path.contains('\\') || path.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return false;
    }
    let Some((directories, file)) = path.rsplit_once('/') else {
        return false;
    };
    if directories
        .split('/')
        .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return false;
    }
    file.strip_prefix('v')
        .and_then(|v| v.strip_suffix(".md.j2"))
        .is_some_and(|v| {
            !v.is_empty()
                && v.bytes().all(|b| b.is_ascii_digit())
                && v.parse::<u32>().is_ok_and(|n| n > 0)
        })
}

fn parse_lock(lock: &str, errors: &mut Vec<String>) -> BTreeMap<String, String> {
    let mut hashes = BTreeMap::new();
    for (index, line) in lock.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let mut fields = line.split_whitespace();
        let parsed = fields.next().zip(fields.next()).and_then(|(path, field)| {
            let hash = field.strip_prefix("sha256=")?;
            (fields.next().is_none()
                && valid_prompt_path(path)
                && hash.len() == 64
                && hash.bytes().all(|b| b.is_ascii_hexdigit()))
            .then(|| (path.to_owned(), hash.to_ascii_lowercase()))
        });
        let Some((path, hash)) = parsed else {
            errors.push(format!(
                "prompts.lock line {}: expected <name>/v<N>.md.j2 sha256=<64 hex digits>",
                index + 1
            ));
            continue;
        };
        if hashes.insert(path.clone(), hash).is_some() {
            errors.push(format!("duplicate prompts.lock entry: {path}"));
        }
    }
    hashes
}

fn check(lock: &str, sources: &BTreeMap<String, String>, errors: &mut Vec<String>) {
    let hashes = parse_lock(lock, errors);
    for (path, actual) in sources {
        match hashes.get(path) {
            Some(expected) if expected != actual => {
                errors.push(format!("{path}: versions are immutable: add v<N+1>"));
            }
            Some(_) => {}
            None => errors.push(format!("{path} sha256={actual}")),
        }
    }
    for path in hashes.keys() {
        if !sources.contains_key(path) {
            errors.push(format!("{path}: prompts.lock names a missing file"));
        }
    }
}

fn collect_sources(
    root: &Path,
    directory: &Path,
    sources: &mut BTreeMap<String, String>,
    errors: &mut Vec<String>,
) {
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) => {
            errors.push(format!(
                "cannot read prompt directory {}: {error}",
                directory.display()
            ));
            return;
        }
    };
    let mut paths = Vec::new();
    for entry in entries {
        match entry {
            Ok(entry) => paths.push(entry.path()),
            Err(error) => errors.push(format!("cannot read prompt directory entry: {error}")),
        }
    }
    paths.sort();
    for path in paths {
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) => {
                errors.push(format!(
                    "cannot inspect prompt path {}: {error}",
                    path.display()
                ));
                continue;
            }
        };
        if metadata.is_dir() {
            collect_sources(root, &path, sources, errors);
            continue;
        }
        let Some(file) = path.file_name().and_then(|file| file.to_str()) else {
            errors.push("prompt paths must be UTF-8".into());
            continue;
        };
        if !file.starts_with('v') || !file.ends_with(".md.j2") {
            continue;
        }
        let Some(relative) = path.strip_prefix(root).ok().and_then(|path| path.to_str()) else {
            errors.push("prompt paths must be relative UTF-8 paths".into());
            continue;
        };
        if !valid_prompt_path(relative) || !metadata.is_file() {
            errors.push(format!("invalid prompt file: {relative}"));
            continue;
        }
        match fs::read(&path) {
            Ok(bytes) => {
                sources.insert(relative.to_owned(), digest(&bytes));
            }
            Err(error) => errors.push(format!("cannot read prompt {relative}: {error}")),
        }
    }
}

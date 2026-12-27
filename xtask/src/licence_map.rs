//! `xtask licence-map`: every package declares Apache-2.0, every package that is published on its
//! own ships `LICENSE` and `NOTICE`, and the REUSE files are complete (ADR-0132).

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

/// Findings of one check.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// Problems found; each names the file and the problem.
    pub errors: Vec<String>,
}

/// The one licence of everything we wrote.
const LICENCE: &str = "Apache-2.0";

/// Directories whose packages are published on their own, so each carries its licence texts.
const PUBLISHED: &[&str] = &[
    "sdks",
    "packages/api-client",
    "packages/config",
    "packages/plugin-panel-sdk",
    "packages/ui",
];

/// Directory names skipped at any depth.
const SKIP_NAMES: &[&str] = &[".git", "target", "node_modules"];
/// Directories skipped by their path from the root.
const SKIP_PATHS: &[&str] = &["xtask/tests/fixtures"];

/// Whether a package in this directory is published on its own (`rel` uses `/`, relative to the root).
fn is_published(rel: &str) -> bool {
    PUBLISHED
        .iter()
        .any(|p| rel == *p || rel.starts_with(&format!("{p}/")))
}

/// Whether `text` is the text of the Apache License, Version 2.0.
fn is_apache_text(text: &str) -> bool {
    text.contains("Apache License") && text.contains("Version 2.0")
}

fn rel_str(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

/// Every file below `root`, sorted, without the skipped directories.
fn walk(root: &Path) -> anyhow::Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            let kind = entry.file_type()?;
            if kind.is_dir() {
                let name = entry.file_name().to_string_lossy().into_owned();
                let rel = rel_str(root, &path);
                if SKIP_NAMES.contains(&name.as_str()) || SKIP_PATHS.contains(&rel.as_str()) {
                    continue;
                }
                stack.push(path);
            } else if kind.is_file() {
                files.push(path);
            }
        }
    }
    files.sort();
    Ok(files)
}

fn parent_rel(root: &Path, file: &Path) -> String {
    file.parent().map(|p| rel_str(root, p)).unwrap_or_default()
}

fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_string()
    } else {
        format!("{dir}/{name}")
    }
}

/// The `license` of a `Cargo.toml` package: `Ok(None)` when absent, an error text when unresolved.
fn cargo_license(doc: &toml::Table, workspace: Option<&str>) -> Result<Option<String>, String> {
    let Some(pkg) = doc.get("package").and_then(toml::Value::as_table) else {
        return Ok(None);
    };
    match pkg.get("license") {
        None => Err("no `license`".into()),
        Some(toml::Value::String(s)) => Ok(Some(s.clone())),
        Some(v) if v.get("workspace").and_then(toml::Value::as_bool) == Some(true) => {
            workspace.map(|w| Some(w.to_string())).ok_or_else(|| {
                "`license.workspace = true` but the root has no `[workspace.package].license`"
                    .into()
            })
        }
        Some(_) => Err("`license` is not a string".into()),
    }
}

fn reuse_ids_and_catch_all(doc: &toml::Table) -> (BTreeSet<String>, bool) {
    let mut ids = BTreeSet::new();
    let mut catch_all = false;
    let annotations = doc
        .get("annotations")
        .and_then(toml::Value::as_array)
        .into_iter()
        .flatten();
    for a in annotations {
        match a.get("path") {
            Some(toml::Value::String(s)) => catch_all |= s == "**",
            Some(toml::Value::Array(v)) => {
                catch_all |= v.iter().any(|p| p.as_str() == Some("**"));
            }
            _ => {}
        }
        match a.get("SPDX-License-Identifier") {
            Some(toml::Value::String(s)) => {
                ids.insert(s.clone());
            }
            Some(toml::Value::Array(v)) => {
                ids.extend(v.iter().filter_map(|x| x.as_str()).map(str::to_string));
            }
            _ => {}
        }
    }
    (ids, catch_all)
}

/// Check the licence metadata and files of the tree at `root`.
///
/// # Errors
/// Fails when the tree cannot be read.
pub fn check(root: &Path) -> anyhow::Result<Report> {
    let mut errors = Vec::new();
    let mut ids: BTreeSet<String> = BTreeSet::from([LICENCE.to_string()]);
    let mut published: BTreeSet<String> = BTreeSet::new();

    let workspace_licence = fs::read_to_string(root.join("Cargo.toml"))
        .ok()
        .and_then(|t| t.parse::<toml::Table>().ok())
        .and_then(|d| {
            d.get("workspace")?
                .get("package")?
                .get("license")?
                .as_str()
                .map(str::to_string)
        });

    for file in walk(root)? {
        let name = file
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let dir = parent_rel(root, &file);
        let rel = rel_str(root, &file);
        let is_plugin = name == "plugin.json" && dir.ends_with(".claude-plugin");
        let declared: Option<Result<Option<String>, String>> = match name.as_str() {
            "Cargo.toml" => Some(match fs::read_to_string(&file)?.parse::<toml::Table>() {
                Ok(doc) => cargo_license(&doc, workspace_licence.as_deref()),
                Err(e) => Err(format!("is not valid TOML: {e}")),
            }),
            "package.json" => Some(
                match serde_json::from_str::<serde_json::Value>(&fs::read_to_string(&file)?) {
                    Ok(v) => v
                        .get("license")
                        .and_then(serde_json::Value::as_str)
                        .map(|s| Some(s.to_string()))
                        .ok_or_else(|| "no `license`".to_string()),
                    Err(e) => Err(format!("is not valid JSON: {e}")),
                },
            ),
            _ if is_plugin => Some(
                match serde_json::from_str::<serde_json::Value>(&fs::read_to_string(&file)?) {
                    Ok(v) => v
                        .get("license")
                        .and_then(serde_json::Value::as_str)
                        .map(|s| Some(s.to_string()))
                        .ok_or_else(|| "no `license`".to_string()),
                    Err(e) => Err(format!("is not valid JSON: {e}")),
                },
            ),
            _ => None,
        };
        if let Some(result) = declared {
            match result {
                Err(why) => errors.push(format!("{rel}: {why}; expected `{LICENCE}`")),
                Ok(None) => continue,
                Ok(Some(got)) if got != LICENCE => {
                    errors.push(format!("{rel}: licence `{got}`; expected `{LICENCE}`"));
                }
                Ok(Some(_)) => {}
            }
        }
        let pkg_root = if is_plugin {
            Some(parent_rel(root, file.parent().unwrap_or(root)))
        } else if name == "package.json" || name == "go.mod" || name == "Cargo.toml" {
            Some(dir.clone())
        } else {
            None
        };
        if let Some(pr) = pkg_root
            && is_published(&pr)
        {
            published.insert(pr);
        }
    }

    for dir in &published {
        let lic = join(dir, "LICENSE");
        match fs::read_to_string(root.join(&lic)) {
            Err(_) => errors.push(format!(
                "{lic}: missing (a published package needs the licence text)"
            )),
            Ok(t) if !is_apache_text(&t) => {
                errors.push(format!(
                    "{lic}: is not the Apache License, Version 2.0 text"
                ));
            }
            Ok(_) => {}
        }
        let notice = join(dir, "NOTICE");
        if !root.join(&notice).is_file() {
            errors.push(format!(
                "{notice}: missing (a published package needs a NOTICE)"
            ));
        }
    }

    match fs::read_to_string(root.join("LICENSE")) {
        Err(_) => errors.push("LICENSE: missing at the repository root".into()),
        Ok(t) if !is_apache_text(&t) => {
            errors.push("LICENSE: is not the Apache License, Version 2.0 text".into());
        }
        Ok(_) => {}
    }

    match fs::read_to_string(root.join("REUSE.toml")) {
        Err(_) => errors.push("REUSE.toml: missing".into()),
        Ok(text) => match text.parse::<toml::Table>() {
            Err(e) => errors.push(format!("REUSE.toml: is not valid TOML: {e}")),
            Ok(doc) => {
                if doc.get("version").and_then(toml::Value::as_integer) != Some(1) {
                    errors.push("REUSE.toml: `version = 1` is required".into());
                }
                let (reuse_ids, catch_all) = reuse_ids_and_catch_all(&doc);
                if !catch_all {
                    errors.push("REUSE.toml: no annotation with `path = \"**\"`".into());
                }
                ids.extend(reuse_ids);
            }
        },
    }

    for id in &ids {
        let rel = format!("LICENSES/{id}.txt");
        if !root.join(&rel).is_file() {
            errors.push(format!("{rel}: missing (SPDX id `{id}` is in use)"));
        }
    }
    Ok(Report { errors })
}

/// Check the repository in the current directory.
///
/// # Errors
/// Fails when the tree cannot be read.
pub fn run() -> anyhow::Result<i32> {
    let report = check(Path::new("."))?;
    for e in &report.errors {
        eprintln!("error: licence-map {e}");
    }
    Ok(i32::from(!report.errors.is_empty()))
}

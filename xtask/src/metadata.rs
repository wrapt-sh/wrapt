//! Workspace model loaded from `cargo metadata --no-deps`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use cargo_metadata::{DependencyKind, MetadataCommand};

/// Kind of a declared dependency.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum DepKind {
    /// `[dependencies]`
    Normal,
    /// `[dev-dependencies]`
    Dev,
    /// `[build-dependencies]`
    Build,
}

/// One declared dependency of a member.
#[derive(Debug, Clone)]
pub struct Dep {
    /// Package name of the dependency.
    pub name: String,
    /// Manifest alias (`alias = { package = "name" }`); `None` when not renamed.
    /// Feature entries (`dep:x`, `x/feat`, bare `x`) refer to the alias.
    pub rename: Option<String>,
    /// Normal, dev or build.
    pub kind: DepKind,
    /// Declared `optional = true`.
    pub optional: bool,
    /// Explicit `features = [..]` requested on the dependency.
    pub features: Vec<String>,
    /// `default-features` (true unless `default-features = false`).
    pub uses_default_features: bool,
    /// The dependency is itself a workspace member (matched by name).
    pub is_member: bool,
    /// Directory of a path dependency relative to the workspace root, `/`-separated.
    pub path: Option<String>,
}

/// A workspace member crate.
#[derive(Debug, Clone, Default)]
pub struct Member {
    /// Package name.
    pub name: String,
    /// Directory relative to the workspace root, `/`-separated.
    pub dir: String,
    /// Manifest path relative to the workspace root, `/`-separated.
    pub manifest: String,
    /// Library target root relative to the workspace root, if the crate has one.
    pub lib_src: Option<String>,
    /// The build script (custom-build target) relative to the workspace root, if the crate
    /// has one; honours a `build = "other.rs"` manifest key.
    pub build_src: Option<String>,
    /// Declared dependencies (all kinds). Each declaration is kept separately (a second one
    /// for the same alias comes from a `[target.*]` table), so target-specific ones are never
    /// merged away; the feature closure relies on that.
    pub deps: Vec<Dep>,
    /// The `[features]` table as reported by Cargo.
    pub features: BTreeMap<String, Vec<String>>,
}

impl Dep {
    /// The name feature entries use for this dependency: the manifest alias when renamed,
    /// otherwise the package name.
    #[must_use]
    pub fn alias(&self) -> &str {
        self.rename.as_deref().unwrap_or(&self.name)
    }
}

impl Member {
    /// Path of the library root relative to the workspace root.
    #[must_use]
    pub fn lib_root(&self) -> String {
        self.lib_src
            .clone()
            .unwrap_or_else(|| format!("{}/src/lib.rs", self.dir))
    }
}

/// The workspace as the checks see it.
#[derive(Debug, Clone, Default)]
pub struct Workspace {
    /// Absolute workspace root.
    pub root: PathBuf,
    /// Members, sorted by name.
    pub members: Vec<Member>,
    /// `Cargo.toml` files under `crates/` that are not members (relative paths).
    pub stray_manifests: Vec<String>,
    /// Local-path `[patch]`, `[replace]` and `paths` overrides (see [`Override`]).
    pub overrides: Vec<Override>,
}

/// A source replacement that points at local code: an entry of `[patch.<registry>]` or
/// `[replace]` in the root `Cargo.toml` or of `[patch.<registry>]` or `paths` in
/// `<root>/.cargo/config.toml` (or the legacy `<root>/.cargo/config`), with a `path`.
///
/// Cargo builds the crate at that path instead of the published one, so the dependency rules
/// must see it: it has to be a workspace member. Git and registry sources are not local code
/// and are not listed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Override {
    /// Where it is declared, as messages word it (`[patch.crates-io] in Cargo.toml`).
    pub origin: String,
    /// The key of the entry (the alias, with the package when it differs), or for a `paths`
    /// entry the package name read from its manifest, or the path when that cannot be read.
    pub name: String,
    /// Directory relative to the workspace root, `/`-separated, lexically normalised.
    pub path: String,
}

impl Workspace {
    /// Build a workspace from parts (used by loaders and tests).
    #[must_use]
    pub fn new(root: PathBuf, mut members: Vec<Member>, stray_manifests: Vec<String>) -> Self {
        members.sort_by(|a, b| a.name.cmp(&b.name));
        Self {
            root,
            members,
            stray_manifests,
            overrides: Vec::new(),
        }
    }

    /// The same workspace with its local-path overrides set.
    #[must_use]
    pub fn with_overrides(mut self, overrides: Vec<Override>) -> Self {
        self.overrides = overrides;
        self
    }

    /// Member by package name.
    #[must_use]
    pub fn member(&self, name: &str) -> Option<&Member> {
        self.members.iter().find(|m| m.name == name)
    }

    /// Member by manifest path relative to the root.
    #[must_use]
    pub fn member_by_manifest(&self, manifest: &str) -> Option<&Member> {
        self.members.iter().find(|m| m.manifest == manifest)
    }
}

/// `path` relative to `root`, `/`-separated; a path outside the root stays as it is.
fn rel(root: &Path, path: &Path) -> String {
    let Ok(inside) = path.strip_prefix(root) else {
        return path.display().to_string();
    };
    inside
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

/// Load the workspace at `manifest_path` (default: the current directory's).
///
/// # Errors
/// Fails when `cargo metadata` fails or the `crates/` directory cannot be walked.
pub fn load(manifest_path: Option<&Path>) -> Result<Workspace> {
    let mut cmd = MetadataCommand::new();
    cmd.no_deps();
    if let Some(p) = manifest_path {
        cmd.manifest_path(p);
    }
    let metadata = cmd.exec().context("cargo metadata failed")?;
    let root = PathBuf::from(metadata.workspace_root.as_std_path());
    let packages = metadata.workspace_packages();
    let names: BTreeSet<String> = packages.iter().map(|p| p.name.to_string()).collect();

    let mut members = Vec::new();
    for p in packages {
        let manifest = rel(&root, p.manifest_path.as_std_path());
        let dir = manifest
            .strip_suffix("/Cargo.toml")
            .unwrap_or_default()
            .to_string();
        let lib_src = p
            .targets
            .iter()
            .find(|t| t.is_lib())
            .map(|t| rel(&root, t.src_path.as_std_path()));
        let build_src = p
            .targets
            .iter()
            .find(|t| t.is_custom_build())
            .map(|t| rel(&root, t.src_path.as_std_path()));
        let deps = p
            .dependencies
            .iter()
            .map(|d| Dep {
                name: d.name.clone(),
                rename: d.rename.clone(),
                kind: match d.kind {
                    DependencyKind::Development => DepKind::Dev,
                    DependencyKind::Build => DepKind::Build,
                    _ => DepKind::Normal,
                },
                optional: d.optional,
                features: d.features.clone(),
                uses_default_features: d.uses_default_features,
                is_member: names.contains(&d.name),
                path: d.path.as_ref().map(|p| rel(&root, p.as_std_path())),
            })
            .collect();
        members.push(Member {
            name: p.name.to_string(),
            dir,
            manifest,
            lib_src,
            build_src,
            deps,
            features: p.features.clone(),
        });
    }

    let mut stray = Vec::new();
    let known: BTreeSet<&str> = members.iter().map(|m| m.manifest.as_str()).collect();
    let mut found = Vec::new();
    let excluded = workspace_excludes(&root)?;
    find_manifests(&root.join("crates"), &excluded, &mut found)?;
    for path in found {
        let r = rel(&root, &path);
        if !known.contains(r.as_str()) {
            stray.push(r);
        }
    }
    let overrides = read_overrides(&root)?;
    Ok(Workspace::new(root, members, stray).with_overrides(overrides))
}

/// Every local-path override that applies to the workspace (decision D8): `[patch.*]` and
/// `[replace]` of the root manifest, `[patch.*]` and `paths` of `<root>/.cargo/config.toml`
/// and `<root>/.cargo/config`. Cargo configuration outside the repository and `.cargo`
/// directories below the root are not read.
fn read_overrides(root: &Path) -> Result<Vec<Override>> {
    let mut out = Vec::new();
    let read = |path: &Path| -> Result<Option<String>> {
        match std::fs::read_to_string(path) {
            Ok(text) => Ok(Some(text)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    };
    let manifest = root.join("Cargo.toml");
    if let Some(text) = read(&manifest)? {
        out.extend(overrides_in(&text, root, "Cargo.toml", false)?);
    }
    for file in [".cargo/config.toml", ".cargo/config"] {
        if let Some(text) = read(&root.join(file))? {
            out.extend(overrides_in(&text, root, file, true)?);
        }
    }
    Ok(out)
}

/// The overrides declared in `text`, the content of `file` (relative to `root`, used in the
/// origin). `config` selects the Cargo configuration shape (`paths`) over the manifest
/// shape (`[replace]`).
///
/// # Errors
/// When `text` is not valid TOML.
pub fn overrides_in(text: &str, root: &Path, file: &str, config: bool) -> Result<Vec<Override>> {
    let table: toml::Table = toml::from_str(text).with_context(|| format!("parsing {file}"))?;
    let mut out = Vec::new();
    if let Some(patch) = table.get("patch").and_then(toml::Value::as_table) {
        for (source, entries) in patch {
            let origin = format!("[patch.{}] in {file}", toml_key(source));
            for (key, entry) in entries.as_table().into_iter().flatten() {
                let Some(raw) = entry.get("path").and_then(toml::Value::as_str) else {
                    continue;
                };
                let name = match entry.get("package").and_then(toml::Value::as_str) {
                    Some(package) if package != key => format!("{key} (package {package})"),
                    _ => key.clone(),
                };
                out.push(Override {
                    origin: origin.clone(),
                    name,
                    path: normalise_path(root, raw),
                });
            }
        }
    }
    if config {
        for raw in table
            .get("paths")
            .and_then(toml::Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(toml::Value::as_str)
        {
            let path = normalise_path(root, raw);
            let name = package_name_at(root, raw).unwrap_or_else(|| path.clone());
            out.push(Override {
                origin: format!("`paths` in {file}"),
                name,
                path,
            });
        }
    } else {
        for (key, entry) in table
            .get("replace")
            .and_then(toml::Value::as_table)
            .into_iter()
            .flatten()
        {
            if let Some(raw) = entry.get("path").and_then(toml::Value::as_str) {
                out.push(Override {
                    origin: format!("[replace] in {file}"),
                    name: key.clone(),
                    path: normalise_path(root, raw),
                });
            }
        }
    }
    Ok(out)
}

/// A TOML table key as it is written in a header: bare when it can be, else quoted.
fn toml_key(key: &str) -> String {
    if !key.is_empty()
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        key.to_string()
    } else {
        format!("\"{key}\"")
    }
}

/// `[package] name` of the manifest in the directory `raw` (relative to `root`), if readable.
fn package_name_at(root: &Path, raw: &str) -> Option<String> {
    let text = std::fs::read_to_string(root.join(raw).join("Cargo.toml")).ok()?;
    let table: toml::Table = toml::from_str(&text).ok()?;
    table
        .get("package")?
        .get("name")?
        .as_str()
        .map(ToString::to_string)
}

/// An override's `raw` path (relative paths start at `root`, where `.cargo` and the root
/// manifest live) with `.` and `..` resolved lexically, as `rel` words it.
#[must_use]
pub fn normalise_path(root: &Path, raw: &str) -> String {
    let mut parts: Vec<std::path::Component<'_>> = Vec::new();
    let joined = root.join(raw);
    for c in joined.components() {
        match c {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir
                if parts
                    .last()
                    .is_some_and(|l| matches!(l, std::path::Component::Normal(_))) =>
            {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    let normalised: PathBuf = parts.iter().collect();
    rel(root, &normalised)
}

/// Absolute paths from `[workspace] exclude` in the root manifest (cargo metadata does
/// not report them).
fn workspace_excludes(root: &Path) -> Result<Vec<PathBuf>> {
    let path = root.join("Cargo.toml");
    let text =
        std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    let table: toml::Table =
        toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
    Ok(table
        .get("workspace")
        .and_then(|w| w.get("exclude"))
        .and_then(toml::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(toml::Value::as_str)
        .map(|e| root.join(e))
        .collect())
}

fn find_manifests(dir: &Path, excluded: &[PathBuf], out: &mut Vec<PathBuf>) -> Result<()> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Ok(()); // no crates/ directory
    };
    for entry in entries {
        let entry = entry.with_context(|| format!("reading {}", dir.display()))?;
        let path = entry.path();
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            if entry.file_name() != "target" && !excluded.iter().any(|e| path.starts_with(e)) {
                find_manifests(&path, excluded, out)?;
            }
        } else if file_type.is_file() && entry.file_name() == "Cargo.toml" {
            out.push(path);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    const ROOT: &str = "/ws";

    #[test]
    fn rel_of_a_path_inside_the_root_is_relative_and_slash_separated() {
        assert_eq!(
            rel(
                Path::new(ROOT),
                Path::new("/ws/crates/platform/core/Cargo.toml")
            ),
            "crates/platform/core/Cargo.toml"
        );
    }

    #[test]
    fn rel_of_a_path_outside_the_root_is_the_plain_path() {
        assert_eq!(
            rel(Path::new(ROOT), Path::new("/abs/outside/x")),
            "/abs/outside/x"
        );
    }

    #[rstest]
    #[case("wrappers/sqlxwrap", "wrappers/sqlxwrap")]
    #[case("./wrappers/sqlxwrap/", "wrappers/sqlxwrap")]
    #[case("wrappers/../wrappers/./sqlxwrap", "wrappers/sqlxwrap")]
    #[case("crates/platform/../platform/core", "crates/platform/core")]
    #[case("/ws/crates/platform/core", "crates/platform/core")]
    #[case("../elsewhere/x", "/elsewhere/x")]
    #[case("a/../..", "/")]
    fn override_paths_are_normalised_against_the_root(#[case] raw: &str, #[case] expected: &str) {
        assert_eq!(normalise_path(Path::new(ROOT), raw), expected);
    }

    fn manifest_overrides(text: &str) -> Vec<(String, String, String)> {
        overrides_in(text, Path::new(ROOT), "Cargo.toml", false)
            .expect("parses")
            .into_iter()
            .map(|o| (o.origin, o.name, o.path))
            .collect()
    }

    #[test]
    fn patch_entries_are_named_by_key_and_by_package_when_it_differs() {
        let got = manifest_overrides(
            "[patch.crates-io]\n\
             plain = { path = \"vendor/plain\" }\n\
             alias = { path = \"vendor/real\", package = \"real\" }\n\
             same = { path = \"vendor/same\", package = \"same\" }\n\
             remote = { git = \"https://git.example/remote\" }\n\
             [patch.\"https://git.example/index\"]\n\
             other = { path = \"vendor/other\" }\n",
        );
        let o = |origin: &str, name: &str, path: &str| {
            (origin.to_string(), name.to_string(), path.to_string())
        };
        assert_eq!(
            got,
            vec![
                o(
                    "[patch.crates-io] in Cargo.toml",
                    "alias (package real)",
                    "vendor/real"
                ),
                o("[patch.crates-io] in Cargo.toml", "plain", "vendor/plain"),
                o("[patch.crates-io] in Cargo.toml", "same", "vendor/same"),
                o(
                    "[patch.\"https://git.example/index\"] in Cargo.toml",
                    "other",
                    "vendor/other"
                ),
            ]
        );
    }

    #[test]
    fn replace_entries_are_named_by_their_spec() {
        assert_eq!(
            manifest_overrides(
                "[replace]\n\"foo:0.1.0\" = { path = \"vendor/foo\" }\n\
                 \"bar:1.0.0\" = { git = \"https://git.example/bar\" }\n"
            ),
            vec![(
                "[replace] in Cargo.toml".to_string(),
                "foo:0.1.0".to_string(),
                "vendor/foo".to_string()
            )]
        );
    }

    #[test]
    fn a_paths_entry_is_named_by_its_unreadable_manifest_path() {
        let got = overrides_in(
            "paths = [\"vendor/nothing-here\"]\n",
            Path::new("/definitely/not/a/workspace"),
            ".cargo/config.toml",
            true,
        )
        .expect("parses");
        assert_eq!(
            got,
            vec![Override {
                origin: "`paths` in .cargo/config.toml".to_string(),
                name: "vendor/nothing-here".to_string(),
                path: "vendor/nothing-here".to_string(),
            }]
        );
    }

    #[test]
    fn replace_and_paths_belong_to_their_own_file_kind() {
        let text = "paths = [\"a\"]\n[replace]\n\"x:1.0.0\" = { path = \"b\" }\n";
        let in_manifest = overrides_in(text, Path::new(ROOT), "Cargo.toml", false).expect("ok");
        assert_eq!(in_manifest.len(), 1);
        assert_eq!(in_manifest[0].path, "b");
        let in_config = overrides_in(text, Path::new(ROOT), ".cargo/config", true).expect("ok");
        assert_eq!(in_config.len(), 1);
        assert_eq!(in_config[0].path, "a");
    }

    #[test]
    fn invalid_toml_is_an_error_naming_the_file() {
        let err =
            overrides_in("paths = [", Path::new(ROOT), ".cargo/config", true).expect_err("invalid");
        assert!(err.to_string().contains(".cargo/config"), "{err}");
    }
}

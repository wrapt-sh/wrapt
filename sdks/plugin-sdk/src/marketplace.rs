//! The marketplace index (`wrapt-marketplace.json`, ADR-0115 section 5): types, parser,
//! version choice, permission diff and the plan digest.
//!
//! Like the manifest, the file format is touched in [`parse`] and [`read`] only. Whoever publishes
//! an index uses the strict `parse`; a server uses `read`, because the index may be newer than it.

use std::collections::{BTreeMap, BTreeSet};

use semver::Version;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::manifest::{Compat, Kind, McpToolEntry, Permissions, Tier};
use crate::refusal::Refusal;

mod reading;

pub use reading::{Head, LeftOut, Reading, read, read_head};

/// The index file at the root of a marketplace repository.
pub const FILE_NAME: &str = "wrapt-marketplace.json";
/// The detached SSH signature of the index, next to it.
pub const SIGNATURE_FILE_NAME: &str = "wrapt-marketplace.json.sig";
/// The index file name before the Wrapt rename (ADR-0124), still read for one release.
pub const LEGACY_FILE_NAME: &str = "workplace-marketplace.json"; // legacy (ADR-0124): removed in WR3
/// The detached SSH signature name before the rename.
pub const LEGACY_SIGNATURE_FILE_NAME: &str = "workplace-marketplace.json.sig"; // legacy (ADR-0124): removed in WR3
/// The index file names a reader looks up, in order: the Wrapt name, then the old one.
pub const LOOKUP_FILE_NAMES: [&str; 2] = [FILE_NAME, LEGACY_FILE_NAME];
/// The signature file names a reader looks up, in order: the Wrapt name, then the old one.
pub const LOOKUP_SIGNATURE_FILE_NAMES: [&str; 2] =
    [SIGNATURE_FILE_NAME, LEGACY_SIGNATURE_FILE_NAME];
/// The `ssh-keygen -Y` namespace of the index signature.
pub const INDEX_NAMESPACE: &str = "wrapt-marketplace";
/// The namespace of index signatures made before the rename; verified second (ADR-0124).
pub const LEGACY_INDEX_NAMESPACE: &str = "workplace-marketplace"; // legacy (ADR-0124): removed in WR3

/// Largest index accepted (D13).
pub const MAX_INDEX_BYTES: usize = 2 * 1024 * 1024;
/// Most plugins in one index (D13).
pub const MAX_PLUGINS: usize = 500;
/// Most versions of one plugin in an index (D13).
pub const MAX_VERSIONS: usize = 200;
/// The highest number of an index: the largest that every JSON reader keeps exactly.
pub const MAX_SERIAL: u64 = (1 << 53) - 1;

/// The `marketplace.owner` table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Owner {
    /// Display name.
    pub name: String,
    /// Home page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

/// The `marketplace` table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MarketplaceMeta {
    /// Lower-case `[a-z0-9-]`, not `wrapt`.
    pub id: String,
    /// Display name.
    pub name: String,
    /// One sentence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Who runs it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<Owner>,
    /// Proposed signer keys (public key lines). Only a proposal: the admin approves them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keys: Vec<String>,
}

/// One archive of a process plugin's version: the package for one platform.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArchiveEntry {
    /// One of [`PLATFORMS`](crate::process::PLATFORMS).
    pub platform: String,
    /// Where it is downloaded from: an `https` URL, or a `file` URL where local sources are
    /// allowed.
    pub url: String,
    /// SHA-256 of the archive: 64 lower-case hex.
    pub sha256: String,
}

/// One version of a plugin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VersionEntry {
    /// Semver.
    pub version: Version,
    /// The git tag, `v<version>`; absent for entries pinned by commit only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    /// The immutable pin: 40 lower-case hex.
    pub commit: String,
    /// SHA-256 of the `git archive` of the commit and subdir: 64 lower-case hex. Empty for a
    /// process plugin, whose `archives` carry their own.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub sha256: String,
    /// The packages of a process plugin, one per platform. `commit` then says which source they
    /// were built from.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub archives: Vec<ArchiveEntry>,
    /// Compatibility, the manifest's shape.
    pub compat: Compat,
    /// A yanked version stays installed but cannot be newly chosen.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub yanked: bool,
}

/// One plugin of a marketplace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginEntry {
    /// Lower-case `[a-z0-9-]`, unique in the index.
    pub id: String,
    /// The git URL of the plugin repository.
    pub repository: String,
    /// The plugin's directory in the repository (monorepo); empty for the root.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub subdir: String,
    /// One sentence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// What the plugin is.
    pub kind: Kind,
    /// How the plugin runs.
    pub tier: Tier,
    /// Entity key prefixes (native plugins).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prefixes: Vec<String>,
    /// SPDX licence expression.
    pub license: String,
    /// Who publishes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publisher: Option<String>,
    /// The versions.
    pub versions: Vec<VersionEntry>,
}

/// A parsed and validated index.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Marketplace {
    /// Optional pointer to the JSON Schema, for editors. It has no meaning.
    #[serde(rename = "$schema", default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<String>,
    /// The number of this index. Every new one has a higher number, so a server can tell an old
    /// index from a new one. A signed index must have it; in an unsigned one it has no meaning.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub serial: Option<u64>,
    /// The `marketplace` table.
    pub marketplace: MarketplaceMeta,
    /// The plugins.
    pub plugins: Vec<PluginEntry>,
}

impl VersionEntry {
    /// The archive for `platform`.
    ///
    /// # Errors
    /// [`Refusal::PlatformUnsupported`] when the version has none for it.
    pub fn archive(&self, platform: Option<&str>) -> Result<&ArchiveEntry, Refusal> {
        self.archives
            .iter()
            .find(|a| Some(a.platform.as_str()) == platform)
            .ok_or_else(|| Refusal::PlatformUnsupported {
                version: self.version.to_string(),
                platform: platform.unwrap_or("this platform").to_owned(),
            })
    }
}

impl Marketplace {
    /// The entry with this id.
    #[must_use]
    pub fn plugin(&self, id: &str) -> Option<&PluginEntry> {
        self.plugins.iter().find(|p| p.id == id)
    }
}

/// Parse and validate index text. Strict: everything that this version of the SDK does not know is
/// refused, so a mistake is found before the index is signed.
///
/// # Errors
/// [`Refusal::IndexInvalid`] with a JSON pointer.
pub fn parse(text: &str) -> Result<Marketplace, Refusal> {
    if text.len() > MAX_INDEX_BYTES {
        return Err(Refusal::invalid(
            "",
            format!("the index is larger than {MAX_INDEX_BYTES} bytes"),
        ));
    }
    let index: Marketplace =
        serde_json::from_str(text).map_err(|e| Refusal::invalid("", e.to_string()))?;
    validate(&index)?;
    Ok(index)
}

pub(crate) fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && !id.starts_with('-')
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

pub(crate) fn valid_hex(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// The rules of a `subdir`: empty, or `/`-separated plain segments, no `.` or `..`.
#[must_use]
pub fn valid_subdir(s: &str) -> bool {
    s.is_empty()
        || s.split('/').all(|seg| {
            !seg.is_empty()
                && seg != "."
                && seg != ".."
                && seg
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        })
}

fn valid_prefix(p: &str) -> bool {
    (1..=4).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_uppercase())
}

fn valid_key_shape(line: &str) -> bool {
    let mut parts = line.split_whitespace();
    let (Some(kind), Some(blob)) = (parts.next(), parts.next()) else {
        return false;
    };
    (kind.starts_with("ssh-") || kind.starts_with("ecdsa-") || kind.starts_with("sk-"))
        && kind
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'@' | b'.' | b'-'))
        && blob
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
}

/// Which platforms a package may name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Platforms {
    /// Those this SDK knows.
    Known,
    /// Any: a package for other computers says nothing about this one.
    Any,
}

fn validate_id(id: &str) -> Result<(), Refusal> {
    if !valid_id(id) {
        return Err(Refusal::invalid(
            "/marketplace/id",
            "use lower-case letters, digits and '-', starting with a letter or digit",
        ));
    }
    if id == "wrapt" || id == "workplace" {
        // "workplace" is the id before the Wrapt rename; it stays reserved (ADR-0124, WR3).
        return Err(Refusal::invalid(
            "/marketplace/id",
            "the ids \"wrapt\" and \"workplace\" are reserved",
        ));
    }
    Ok(())
}

pub(crate) fn validate_serial(serial: Option<u64>) -> Result<(), Refusal> {
    match serial {
        Some(n) if !(1..=MAX_SERIAL).contains(&n) => Err(Refusal::invalid(
            "/serial",
            format!("use a whole number from 1 to {MAX_SERIAL}"),
        )),
        _ => Ok(()),
    }
}

fn validate_meta(meta: &MarketplaceMeta) -> Result<(), Refusal> {
    validate_id(&meta.id)?;
    if meta.name.trim().is_empty() {
        return Err(Refusal::invalid("/marketplace/name", "must not be empty"));
    }
    for (i, key) in meta.keys.iter().enumerate() {
        if !valid_key_shape(key) {
            return Err(Refusal::invalid(
                format!("/marketplace/keys/{i}"),
                "not an ssh-*, ecdsa-* or sk-* public key line",
            ));
        }
    }
    Ok(())
}

fn validate(m: &Marketplace) -> Result<(), Refusal> {
    validate_serial(m.serial)?;
    validate_meta(&m.marketplace)?;
    if m.plugins.len() > MAX_PLUGINS {
        return Err(Refusal::invalid(
            "/plugins",
            format!("more than {MAX_PLUGINS} plugins"),
        ));
    }
    let mut ids = BTreeSet::new();
    let mut prefixes = BTreeMap::<&str, &str>::new();
    for (i, p) in m.plugins.iter().enumerate() {
        let at = format!("/plugins/{i}");
        if !ids.insert(p.id.as_str()) {
            return Err(Refusal::invalid(
                format!("{at}/id"),
                format!("duplicate plugin id {:?}", p.id),
            ));
        }
        validate_plugin(p, p.versions.len(), &at)?;
        for (j, prefix) in p.prefixes.iter().enumerate() {
            if let Some(other) = prefixes.insert(prefix, &p.id) {
                return Err(Refusal::invalid(
                    format!("{at}/prefixes/{j}"),
                    format!("key prefix {prefix:?} is also used by {other:?}"),
                ));
            }
        }
        let mut seen = BTreeSet::new();
        for (j, v) in p.versions.iter().enumerate() {
            let at = format!("{at}/versions/{j}");
            if !seen.insert(v.version.to_string()) {
                return Err(Refusal::invalid(
                    format!("{at}/version"),
                    format!("duplicate version {}", v.version),
                ));
            }
            validate_version(v, p.tier, Platforms::Known, &at)?;
        }
    }
    Ok(())
}

/// The rules of a plugin, without its versions and without the other plugins.
fn validate_plugin(p: &PluginEntry, versions: usize, at: &str) -> Result<(), Refusal> {
    let at = |field: &str| format!("{at}/{field}");
    if !valid_id(&p.id) {
        return Err(Refusal::invalid(
            at("id"),
            "use lower-case letters, digits and '-', starting with a letter or digit",
        ));
    }
    if p.repository.trim().is_empty() {
        return Err(Refusal::invalid(at("repository"), "must not be empty"));
    }
    if !valid_subdir(&p.subdir) {
        return Err(Refusal::invalid(
            at("subdir"),
            "use plain path segments without '..', '.' or a leading '/'",
        ));
    }
    if p.license.trim().is_empty() {
        return Err(Refusal::invalid(at("license"), "must not be empty"));
    }
    for (j, prefix) in p.prefixes.iter().enumerate() {
        if !valid_prefix(prefix) {
            return Err(Refusal::invalid(
                at(&format!("prefixes/{j}")),
                "use one to four capital letters",
            ));
        }
    }
    if versions > MAX_VERSIONS {
        return Err(Refusal::invalid(
            at("versions"),
            format!("more than {MAX_VERSIONS} versions"),
        ));
    }
    Ok(())
}

/// The rules of a version, without the other versions.
fn validate_version(
    v: &VersionEntry,
    tier: Tier,
    platforms: Platforms,
    at: &str,
) -> Result<(), Refusal> {
    let at = |field: &str| format!("{at}/{field}");
    if let Some(tag) = &v.tag
        && *tag != format!("v{}", v.version)
    {
        return Err(Refusal::invalid(
            at("tag"),
            format!("the tag must be \"v{}\"", v.version),
        ));
    }
    if !valid_hex(&v.commit, 40) {
        return Err(Refusal::invalid(
            at("commit"),
            "must be 40 lower-case hex digits",
        ));
    }
    if tier == Tier::Process {
        validate_archives(v, platforms, &at)?;
    } else if !valid_hex(&v.sha256, 64) {
        return Err(Refusal::invalid(
            at("sha256"),
            "must be 64 lower-case hex digits",
        ));
    } else if !v.archives.is_empty() {
        return Err(Refusal::invalid(
            at("archives"),
            "only a plugin of tier process has archives",
        ));
    }
    let api = &v.compat.plugin_api;
    if api.is_empty() || !api.bytes().all(|b| b.is_ascii_digit()) {
        return Err(Refusal::invalid(
            at("compat/plugin_api"),
            "use the SDK major, a whole number",
        ));
    }
    Ok(())
}

fn validate_archives(
    v: &VersionEntry,
    allowed: Platforms,
    at: &dyn Fn(&str) -> String,
) -> Result<(), Refusal> {
    if !v.sha256.is_empty() {
        return Err(Refusal::invalid(
            at("sha256"),
            "a plugin of tier process has a hash per archive",
        ));
    }
    if v.archives.is_empty() {
        return Err(Refusal::invalid(
            at("archives"),
            "a plugin of tier process needs an archive per platform",
        ));
    }
    let mut platforms = BTreeSet::new();
    for (k, a) in v.archives.iter().enumerate() {
        let field = |name: &str| at(&format!("archives/{k}/{name}"));
        if allowed == Platforms::Known && !crate::process::PLATFORMS.contains(&a.platform.as_str())
        {
            return Err(Refusal::invalid(
                field("platform"),
                format!("use one of {}", crate::process::PLATFORMS.join(", ")),
            ));
        }
        if !platforms.insert(&a.platform) {
            return Err(Refusal::invalid(
                field("platform"),
                format!("{} has two archives", a.platform),
            ));
        }
        if !a.url.starts_with("https://") && !a.url.starts_with("file:///") {
            return Err(Refusal::invalid(field("url"), "use an https URL"));
        }
        if !valid_hex(&a.sha256, 64) {
            return Err(Refusal::invalid(
                field("sha256"),
                "must be 64 lower-case hex digits",
            ));
        }
    }
    Ok(())
}

/// The version to install: the highest non-yanked version compatible with the running core and
/// plugin API, or the explicitly requested one if it is neither yanked nor incompatible (D8). A
/// test version (`1.1.0-rc.1`) is for those who name it, and is never chosen otherwise.
///
/// # Errors
/// [`Refusal::VersionNotFound`], [`Refusal::VersionYanked`], [`Refusal::OnlyTestVersions`] or
/// [`Refusal::VersionIncompatible`].
pub fn choose_version<'a>(
    entry: &'a PluginEntry,
    core_version: &Version,
    plugin_api: u64,
    requested: Option<&str>,
) -> Result<&'a VersionEntry, Refusal> {
    let compatible = |v: &VersionEntry| {
        v.compat.fits_wrapt(core_version)
            && v.compat.plugin_api.parse::<u64>().ok() == Some(plugin_api)
    };
    let refused =
        |v: &VersionEntry| does_not_fit(&entry.id, &v.version, &v.compat, core_version, plugin_api);
    if let Some(wanted) = requested {
        let wanted = wanted.strip_prefix('v').unwrap_or(wanted);
        let found = Version::parse(wanted)
            .ok()
            .and_then(|w| entry.versions.iter().find(|v| v.version == w))
            .ok_or_else(|| Refusal::VersionNotFound(wanted.to_string()))?;
        if found.yanked {
            return Err(Refusal::VersionYanked(found.version.to_string()));
        }
        if !compatible(found) {
            return Err(refused(found));
        }
        return Ok(found);
    }
    if entry.versions.is_empty() {
        return Err(Refusal::VersionNotFound(entry.id.clone()));
    }
    let mut live: Vec<&VersionEntry> = entry.versions.iter().filter(|v| !v.yanked).collect();
    live.sort_by(|a, b| b.version.cmp(&a.version));
    let Some(newest) = live.first() else {
        return Err(Refusal::VersionYanked(entry.id.clone()));
    };
    if live.iter().all(|v| !v.version.pre.is_empty()) {
        return Err(Refusal::OnlyTestVersions(entry.id.clone()));
    }
    let mut released = live.iter().filter(|v| v.version.pre.is_empty());
    let found = released.clone().find(|v| compatible(v));
    found
        .copied()
        .ok_or_else(|| refused(released.next().unwrap_or(newest)))
}

/// Why `version` of a plugin cannot be installed here, as a sentence for an administrator.
#[must_use]
pub fn does_not_fit(
    id: &str,
    version: &Version,
    compat: &Compat,
    core_version: &Version,
    plugin_api: u64,
) -> Refusal {
    Refusal::VersionIncompatible(if compat.fits_wrapt(core_version) {
        format!(
            "{id} {version} needs version {} of the plugin interface. This Wrapt has version \
             {plugin_api}.",
            compat.plugin_api
        )
    } else {
        format!(
            "{id} {version} needs Wrapt {}. This is Wrapt {core_version}.",
            compat.wrapt
        )
    })
}

/// Entries added to and removed from one permission list.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListDiff {
    /// In the new manifest only.
    pub added: Vec<String>,
    /// In the old manifest only.
    pub removed: Vec<String>,
}

/// The permission change between two versions, per list (only changed lists appear). The list
/// names are the manifest's `permissions` keys.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionDiff {
    /// Changed lists by name.
    pub lists: BTreeMap<String, ListDiff>,
    /// The service endpoint changed (PL8 amendment A6): normalized old and new values. Any
    /// change is a widening, because the admin approved that exact origin and path prefix.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<EndpointChange>,
}

/// A change of the normalized service endpoint. `from` is `None` on a first install.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EndpointChange {
    /// The installed endpoint, normalized.
    pub from: Option<String>,
    /// The new endpoint, normalized.
    pub to: Option<String>,
}

/// The endpoint reduced to what the admin approves: lower-case scheme and host, explicit port
/// (the scheme default when absent) and the path without trailing slashes, as
/// `scheme://host:port/path`. `None` when `url` is not a valid `http(s)` endpoint.
#[must_use]
pub fn normalize_endpoint(url: &str) -> Option<String> {
    let (scheme, host, port, path) = crate::manifest::split_endpoint(url)?;
    let scheme = scheme.to_ascii_lowercase();
    let port = port.unwrap_or(if scheme == "https" { 443 } else { 80 });
    let path = path.trim_end_matches('/');
    Some(format!(
        "{scheme}://{}:{port}{path}",
        host.to_ascii_lowercase()
    ))
}

impl PermissionDiff {
    /// True when any list gained an entry (a new scope, data class, toolset, egress host,
    /// secret, ...).
    #[must_use]
    pub fn widened(&self) -> bool {
        self.endpoint.is_some() || self.lists.values().any(|d| !d.added.is_empty())
    }

    /// True when nothing changed.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.lists.is_empty() && self.endpoint.is_none()
    }
}

fn lists(p: &Permissions) -> Vec<(&'static str, Vec<String>)> {
    let mut out = vec![
        ("scopes", p.scopes.clone()),
        ("data_classes", p.data_classes.clone()),
        ("events_publish", p.events_publish.clone()),
        ("events_consume", p.events_consume.clone()),
        ("link_kinds", p.link_kinds.clone()),
        ("jobs", p.jobs.clone()),
        (
            "mcp_tools",
            p.mcp_tools.iter().map(McpToolEntry::key).collect(),
        ),
        ("toolsets", p.toolsets.clone()),
        ("search_providers", p.search_providers.clone()),
        ("review_handlers", p.review_handlers.clone()),
        ("egress", p.egress.clone()),
        ("secrets", p.secrets.clone()),
        ("settings", p.settings.clone()),
    ];
    // `<collection>:<data class>`: a class change is a removal plus an addition (a widening).
    out.push((
        "data_collections",
        p.data_collections
            .iter()
            .map(|c| format!("{}:{}", c.name, c.data_class))
            .collect(),
    ));
    out
}

/// The permission diff of an install (`old` is `None`: everything is added) or an upgrade.
#[must_use]
pub fn permission_diff(old: Option<&Permissions>, new: &Permissions) -> PermissionDiff {
    permission_diff_with_endpoint(old, None, new, None)
}

/// [`permission_diff`] that also compares the service endpoints (PL8 amendment A6). The
/// endpoints are compared normalized (see [`normalize_endpoint`]); any difference, including a
/// first install with an endpoint, is recorded in [`PermissionDiff::endpoint`] and widens.
#[must_use]
pub fn permission_diff_with_endpoint(
    old: Option<&Permissions>,
    old_endpoint: Option<&str>,
    new: &Permissions,
    new_endpoint: Option<&str>,
) -> PermissionDiff {
    let empty = Permissions::default();
    let old = old.unwrap_or(&empty);
    let mut out = PermissionDiff::default();
    let norm = |e: Option<&str>| e.map(|e| normalize_endpoint(e).unwrap_or_else(|| e.to_owned()));
    let (from, to) = (norm(old_endpoint), norm(new_endpoint));
    if from != to {
        out.endpoint = Some(EndpointChange { from, to });
    }
    for ((name, before), (_, after)) in lists(old).into_iter().zip(lists(new)) {
        let before: BTreeSet<&String> = before.iter().collect();
        let after: BTreeSet<&String> = after.iter().collect();
        let added: Vec<String> = after.difference(&before).map(|s| (*s).clone()).collect();
        let removed: Vec<String> = before.difference(&after).map(|s| (*s).clone()).collect();
        if !added.is_empty() || !removed.is_empty() {
            out.lists
                .insert(name.to_string(), ListDiff { added, removed });
        }
    }
    out
}

fn canonical(value: &serde_json::Value, out: &mut String) {
    use serde_json::Value;
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            out.push('{');
            for (i, k) in keys.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&Value::String(k.clone()).to_string());
                out.push(':');
                canonical(&map[k], out);
            }
            out.push('}');
        }
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                canonical(item, out);
            }
            out.push(']');
        }
        other => out.push_str(&other.to_string()),
    }
}

/// The digest an admin approves (D7): the SHA-256, in hex, of the canonical JSON (keys sorted
/// at every level, no whitespace) of `{id, version, commit, sha256, permissions}`. Each
/// permission list is a set: it is sorted and de-duplicated first, so only a real change of
/// permissions changes the digest.
#[must_use]
pub fn plan_digest(
    id: &str,
    version: &str,
    commit: &str,
    sha256: &str,
    permissions: &Permissions,
) -> String {
    plan_digest_with_endpoint(id, version, commit, sha256, permissions, None)
}

/// [`plan_digest`] that also covers the normalized service endpoint (PL8 amendment A6). With no
/// endpoint the digest equals [`plan_digest`]'s, and `data_collections` and `link_kinds` enter the
/// digest only when present, so digests of plugins that use none of them do not change.
#[must_use]
pub fn plan_digest_with_endpoint(
    id: &str,
    version: &str,
    commit: &str,
    sha256: &str,
    permissions: &Permissions,
    endpoint: Option<&str>,
) -> String {
    let mut perms = serde_json::Map::new();
    for (name, list) in lists(permissions) {
        if matches!(name, "data_collections" | "link_kinds") && list.is_empty() {
            continue;
        }
        let set: BTreeSet<&String> = list.iter().collect();
        perms.insert(
            name.to_string(),
            serde_json::Value::Array(
                set.into_iter()
                    .map(|s| serde_json::Value::String(s.clone()))
                    .collect(),
            ),
        );
    }
    let mut doc = serde_json::json!({
        "id": id,
        "version": version,
        "commit": commit,
        "sha256": sha256,
        "permissions": serde_json::Value::Object(perms),
    });
    if let Some(e) = endpoint {
        doc["endpoint"] =
            serde_json::Value::String(normalize_endpoint(e).unwrap_or_else(|| e.to_owned()));
    }
    let mut text = String::new();
    canonical(&doc, &mut text);
    format!("{:x}", Sha256::digest(text.as_bytes()))
}

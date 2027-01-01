//! Reading an index that may be newer than this Wrapt.
//!
//! The types refuse what they do not know. Here the index is taken apart, and every plugin and
//! every version is turned into its type alone: what fails is left out and named, and the rest
//! stays usable. So a new field needs no list that somebody could forget to change.

use std::collections::BTreeSet;

use semver::Version;
use serde_json::{Map, Value};

use super::{
    MAX_PLUGINS, Marketplace, MarketplaceMeta, Owner, Platforms, PluginEntry, VersionEntry,
    validate_meta, validate_plugin, validate_serial, validate_version,
};
use crate::refusal::Refusal;

/// What says which index this is. It is looked at before any entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Head {
    /// The id of the marketplace.
    pub id: String,
    /// The number of the index.
    pub serial: Option<u64>,
    /// The keys it proposes. They mean nothing before an administrator approved them.
    pub keys: Vec<String>,
}

/// Something of an index that this Wrapt does not know.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeftOut {
    /// The plugin.
    pub plugin: String,
    /// The version; `None` when the whole plugin was left out.
    pub version: Option<String>,
}

/// What this Wrapt understands of an index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reading {
    /// The part it understands.
    pub index: Marketplace,
    /// The rest, by name.
    pub left_out: Vec<LeftOut>,
}

type Fields = Map<String, Value>;

fn object<'a>(value: Option<&'a Value>, at: &str) -> Result<&'a Fields, Refusal> {
    value
        .and_then(Value::as_object)
        .ok_or_else(|| Refusal::invalid(at, "must be an object"))
}

fn text(fields: &Fields, name: &str) -> Option<String> {
    fields.get(name).and_then(Value::as_str).map(str::to_owned)
}

fn serial(top: &Fields) -> Result<Option<u64>, Refusal> {
    match top.get("serial") {
        None | Some(Value::Null) => Ok(None),
        // What is no whole number becomes one that is refused.
        Some(n) => {
            let n = n.as_u64().unwrap_or(0);
            validate_serial(Some(n)).map(|()| Some(n))
        }
    }
}

/// Reads which index this is, and nothing else.
///
/// # Errors
/// [`Refusal::IndexInvalid`] when it has no usable id or name, a number that is none, or a key
/// that is none.
pub fn read_head(index: &Value) -> Result<Head, Refusal> {
    let top = object(Some(index), "")?;
    let meta = read_meta(top)?;
    Ok(Head {
        id: meta.id,
        serial: serial(top)?,
        keys: meta.keys,
    })
}

fn read_meta(top: &Fields) -> Result<MarketplaceMeta, Refusal> {
    let fields = object(top.get("marketplace"), "/marketplace")?;
    let owner = fields.get("owner").and_then(Value::as_object);
    let keys = match fields.get("keys") {
        None | Some(Value::Null) => Vec::new(),
        // An administrator approves the keys, so none of them may be passed over.
        Some(keys) => serde_json::from_value(keys.clone())
            .map_err(|e| Refusal::invalid("/marketplace/keys", e.to_string()))?,
    };
    let meta = MarketplaceMeta {
        id: text(fields, "id").unwrap_or_default(),
        name: text(fields, "name").unwrap_or_default(),
        description: text(fields, "description"),
        owner: owner.and_then(|o| {
            Some(Owner {
                name: text(o, "name")?,
                url: text(o, "url"),
            })
        }),
        keys,
    };
    validate_meta(&meta)?;
    Ok(meta)
}

/// Reads an index and leaves out what this Wrapt does not know.
///
/// # Errors
/// [`Refusal::IndexInvalid`] for what no Wrapt can read: no id, an entry without a name, the same
/// plugin or the same version twice, too many plugins.
pub fn read(index: &Value) -> Result<Reading, Refusal> {
    let top = object(Some(index), "")?;
    let (meta, serial) = (read_meta(top)?, serial(top)?);
    let entries = top
        .get("plugins")
        .and_then(Value::as_array)
        .ok_or_else(|| Refusal::invalid("/plugins", "must be a list"))?;
    if entries.len() > MAX_PLUGINS {
        let message = format!("more than {MAX_PLUGINS} plugins");
        return Err(Refusal::invalid("/plugins", message));
    }
    let mut out = Reading {
        index: Marketplace {
            schema: text(top, "$schema"),
            serial,
            marketplace: meta,
            plugins: Vec::new(),
        },
        left_out: Vec::new(),
    };
    let (mut ids, mut prefixes) = (BTreeSet::new(), BTreeSet::new());
    for (i, entry) in entries.iter().enumerate() {
        let at = format!("/plugins/{i}");
        let id = named(entry, &at, "id", &mut ids)?;
        let (plugin, unknown) = match read_plugin(entry, &at)? {
            Some((plugin, unknown)) if plugin.prefixes.iter().all(|p| !prefixes.contains(p)) => {
                (Some(plugin), unknown)
            }
            _ => (None, vec![None]),
        };
        out.left_out
            .extend(unknown.into_iter().map(|version| LeftOut {
                plugin: id.to_owned(),
                version,
            }));
        if let Some(plugin) = plugin {
            prefixes.extend(plugin.prefixes.iter().cloned());
            out.index.plugins.push(plugin);
        }
    }
    Ok(out)
}

/// The name of an entry, which no other entry of the list may have.
fn named<'a>(
    entry: &'a Value,
    at: &str,
    field: &str,
    seen: &mut BTreeSet<&'a str>,
) -> Result<&'a str, Refusal> {
    let at = format!("{at}/{field}");
    let Some(name) = entry.get(field).and_then(Value::as_str) else {
        return Err(Refusal::invalid(at, "must be a text"));
    };
    if !seen.insert(name) {
        return Err(Refusal::invalid(at, format!("{name:?} is there twice")));
    }
    Ok(name)
}

/// The plugin with the versions that are understood, and the names of the others. `None` when it
/// is not understood itself.
#[expect(clippy::type_complexity, reason = "one caller, next to it")]
fn read_plugin(
    entry: &Value,
    at: &str,
) -> Result<Option<(PluginEntry, Vec<Option<String>>)>, Refusal> {
    let mut fields = entry.clone();
    let Some(Value::Array(versions)) = fields.get_mut("versions").map(Value::take) else {
        return Ok(None);
    };
    fields["versions"] = Value::Array(Vec::new());
    // The names first: a version that is there twice is wrong also in an unknown plugin.
    let mut seen = BTreeSet::new();
    for (j, v) in versions.iter().enumerate() {
        named(v, &format!("{at}/versions/{j}"), "version", &mut seen)?;
    }
    let Ok(mut plugin) = serde_json::from_value::<PluginEntry>(fields) else {
        return Ok(None);
    };
    if validate_plugin(&plugin, versions.len(), at).is_err() {
        return Ok(None);
    }
    let mut unknown = Vec::new();
    for v in &versions {
        match serde_json::from_value::<VersionEntry>(v.clone()) {
            Ok(version) if validate_version(&version, plugin.tier, Platforms::Any, at).is_ok() => {
                plugin.versions.push(version);
            }
            _ => unknown.push(v["version"].as_str().map(str::to_owned)),
        }
    }
    Ok(Some((plugin, unknown)))
}

impl Reading {
    /// The plugin with this id; `None` when the index has none.
    ///
    /// # Errors
    /// [`Refusal::VersionNeedsNewerWrapt`] when the index has one that was left out.
    pub fn find(&self, id: &str) -> Result<Option<&PluginEntry>, Refusal> {
        let unknown = |l: &LeftOut| l.plugin == id && l.version.is_none();
        if self.left_out.iter().any(unknown) {
            return Err(Refusal::VersionNeedsNewerWrapt(id.to_owned()));
        }
        Ok(self.index.plugin(id))
    }

    /// [`choose_version`](super::choose_version), which also says when the version that was asked
    /// for, or the only one that would be left, needs a newer Wrapt.
    ///
    /// # Errors
    /// Those of [`choose_version`](super::choose_version), and
    /// [`Refusal::VersionNeedsNewerWrapt`].
    pub fn choose_version<'a>(
        &self,
        entry: &'a PluginEntry,
        core_version: &Version,
        plugin_api: u64,
        requested: Option<&str>,
    ) -> Result<&'a VersionEntry, Refusal> {
        let wanted = requested.map(|w| w.strip_prefix('v').unwrap_or(w));
        let unknown = self
            .left_out
            .iter()
            .filter(|l| l.plugin == entry.id)
            .filter_map(|l| l.version.as_deref())
            .find(|v| wanted.is_none_or(|w| w == *v));
        super::choose_version(entry, core_version, plugin_api, requested).map_err(|e| match unknown
        {
            Some(v) => Refusal::VersionNeedsNewerWrapt(format!("{} {v}", entry.id)),
            None => e,
        })
    }
}

//! What the manifests say about each plugin: the flags and requirements the state machine
//! enforces. The database records state; the manifests are files in the repository, so the
//! composition root builds the catalog from them and hands it to the service.

use std::collections::{BTreeMap, BTreeSet};

use wrapt_plugin_sdk::manifest::{Manifest, Tier};

/// One plugin as its manifest declares it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogEntry {
    /// The plugin id.
    pub id: String,
    /// The display name.
    pub name: String,
    /// `manifest.plugin.removable`.
    pub removable: bool,
    /// `manifest.plugin.core`.
    pub core: bool,
    /// The ids in `manifest.dependencies.requires`.
    pub requires: BTreeSet<String>,
    /// The semver ranges of `manifest.dependencies.requires`, by plugin id.
    pub ranges: BTreeMap<String, semver::VersionReq>,
    /// `manifest.native.key_prefixes`: the entity key prefixes the plugin owns.
    pub key_prefixes: BTreeSet<String>,
    /// `manifest.plugin.opt_in`: a first-party connector that is not installed by default and
    /// that an admin installs from the build (no code is fetched).
    pub opt_in: bool,
    /// The manifest as JSON, kept for an opt-in plugin only: the install records it.
    pub manifest: Option<serde_json::Value>,
    /// `manifest.plugin.foundation`: shared records other plugins build on (ADR-0126).
    pub foundation: bool,
    /// The ids in `manifest.dependencies.optional`.
    pub optional: BTreeSet<String>,
    /// Whether the plugin is `native` (it has a schema and a database role of its own).
    pub native: bool,
}

impl CatalogEntry {
    /// The entry of a parsed manifest.
    #[must_use]
    pub fn from_manifest(m: &Manifest) -> Self {
        Self {
            id: m.plugin.id.clone(),
            name: m.plugin.name.clone(),
            removable: m.plugin.removable,
            core: m.plugin.core,
            requires: m.dependencies.requires.keys().cloned().collect(),
            ranges: m.dependencies.requires.clone(),
            key_prefixes: m.key_prefixes().iter().cloned().collect(),
            opt_in: m.plugin.opt_in,
            manifest: if m.plugin.opt_in {
                serde_json::to_value(m).ok()
            } else {
                None
            },
            foundation: m.plugin.foundation,
            optional: m.dependencies.optional.keys().cloned().collect(),
            native: m.plugin.tier == Tier::Native,
        }
    }
}

/// The manifests' view of every known plugin.
#[derive(Debug, Clone, Default)]
pub struct PluginCatalog {
    entries: BTreeMap<String, CatalogEntry>,
    /// First-party plugins this build does not contain.
    absent: BTreeSet<String>,
}

impl PluginCatalog {
    /// A catalog of `entries`; a later entry replaces an earlier one with the same id.
    #[must_use]
    pub fn new(entries: impl IntoIterator<Item = CatalogEntry>) -> Self {
        Self {
            entries: entries.into_iter().map(|e| (e.id.clone(), e)).collect(),
            absent: BTreeSet::new(),
        }
    }

    /// This catalog, knowing that the first-party plugins `ids` are not in this build. Every
    /// database starts with a row for each of our plugins (the first migration records them), so
    /// a row alone does not mean that the plugin is here: the service leaves out the rows of
    /// these ids and keeps them in the database, where they hold the state for a build that has
    /// the plugin.
    #[must_use]
    pub fn with_absent(mut self, ids: impl IntoIterator<Item = String>) -> Self {
        self.absent.extend(ids);
        self
    }

    /// Whether `id` is a first-party plugin that this build does not contain.
    #[must_use]
    pub fn is_absent(&self, id: &str) -> bool {
        self.absent.contains(id)
    }

    /// Whether plugins other than the core ones are linked into this build.
    pub(crate) fn has_plugins(&self) -> bool {
        self.entries
            .values()
            .any(|e| !e.core && !self.is_absent(&e.id))
    }

    /// A catalog of parsed manifests.
    #[must_use]
    pub fn from_manifests<'a>(manifests: impl IntoIterator<Item = &'a Manifest>) -> Self {
        Self::new(manifests.into_iter().map(CatalogEntry::from_manifest))
    }

    /// A catalog of manifest texts (`wrapt-plugin.json` files embedded by the composition
    /// root), parsed as first-party manifests.
    ///
    /// # Errors
    /// The first manifest that does not parse or validate.
    pub fn from_manifest_texts<'a>(
        texts: impl IntoIterator<Item = &'a str>,
    ) -> Result<Self, wrapt_plugin_sdk::manifest::ManifestError> {
        let options = wrapt_plugin_sdk::manifest::Options { first_party: true };
        let mut entries = Vec::new();
        for text in texts {
            let m = wrapt_plugin_sdk::manifest::parse_with(text, &options)?;
            entries.push(CatalogEntry::from_manifest(&m));
        }
        Ok(Self::new(entries))
    }

    /// This catalog plus the manifests of installed non-first-party plugins (D14): `installed` are
    /// the stored manifests (`plugins.plugin_version.manifest`) of the installed versions. A
    /// first-party entry is never replaced, and a stored manifest that does not parse is left out
    /// (the plugin then reads as non-removable and requiring nothing, as an unknown id does).
    #[must_use]
    pub fn with_installed(&self, installed: &[(String, serde_json::Value)]) -> Self {
        let mut entries = self.entries.clone();
        for (id, value) in installed {
            if entries.contains_key(id) {
                continue;
            }
            match serde_json::from_value::<Manifest>(value.clone()) {
                Ok(m) if m.plugin.id == *id => {
                    // Only the built-in catalog is core and only it holds foundations: a stored
                    // manifest's flags are ignored.
                    let mut entry = CatalogEntry::from_manifest(&m);
                    entry.core = false;
                    entry.foundation = false;
                    entries.insert(id.clone(), entry);
                }
                _ => tracing::warn!(plugin = %id, "a stored plugin manifest does not parse"),
            }
        }
        Self {
            entries,
            absent: self.absent.clone(),
        }
    }

    /// The ids of every known plugin, sorted.
    #[must_use]
    pub fn ids(&self) -> Vec<String> {
        self.entries.keys().cloned().collect()
    }

    /// The entry of `id`. A plugin the catalog does not know (a database row without a manifest
    /// here) is treated as non-removable, non-core and requiring nothing.
    #[must_use]
    pub fn entry(&self, id: &str) -> CatalogEntry {
        self.entries
            .get(id)
            .cloned()
            .unwrap_or_else(|| CatalogEntry {
                id: id.to_owned(),
                name: id.to_owned(),
                removable: false,
                core: false,
                requires: BTreeSet::new(),
                ranges: BTreeMap::new(),
                key_prefixes: BTreeSet::new(),
                opt_in: false,
                manifest: None,
                foundation: false,
                optional: BTreeSet::new(),
                native: false,
            })
    }

    /// The display name of `id`: its manifest name when the catalog knows it, else the id
    /// humanized.
    #[must_use]
    pub fn display_name(&self, id: &str) -> String {
        self.entries
            .get(id)
            .map_or_else(|| humanize(id), |e| e.name.clone())
    }

    /// Every plugin `id` requires, directly or through others (not `id` itself).
    #[must_use]
    pub fn requires_closure(&self, id: &str) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        let mut stack = vec![id.to_owned()];
        while let Some(next) = stack.pop() {
            if let Some(e) = self.entries.get(&next) {
                for r in &e.requires {
                    if r != id && out.insert(r.clone()) {
                        stack.push(r.clone());
                    }
                }
            }
        }
        out
    }

    /// The plugins that directly require `id`.
    #[must_use]
    pub fn dependents(&self, id: &str) -> BTreeSet<String> {
        self.entries
            .values()
            .filter(|e| e.requires.contains(id))
            .map(|e| e.id.clone())
            .collect()
    }
}

impl PluginCatalog {
    /// Whether `id` is a foundation plugin (ADR-0126).
    #[must_use]
    pub fn is_foundation(&self, id: &str) -> bool {
        self.entries.get(id).is_some_and(|e| e.foundation)
    }

    /// Every plugin that requires `id`, directly or through others (not `id` itself): the plugins
    /// that cannot run while `id` is off.
    #[must_use]
    pub fn dependents_closure(&self, id: &str) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        let mut stack = vec![id.to_owned()];
        while let Some(next) = stack.pop() {
            for dependent in self.dependents(&next) {
                if dependent != id && out.insert(dependent.clone()) {
                    stack.push(dependent);
                }
            }
        }
        out
    }

    /// The plugins that name `id` in `dependencies.optional`: they use it when it is there and
    /// run without it.
    #[must_use]
    pub fn optional_dependents(&self, id: &str) -> BTreeSet<String> {
        self.entries
            .values()
            .filter(|e| e.optional.contains(id))
            .map(|e| e.id.clone())
            .collect()
    }

    /// `ids` ordered so that a plugin comes after everything it requires that is also in `ids`.
    #[must_use]
    pub fn in_requires_order(&self, ids: &BTreeSet<String>) -> Vec<String> {
        let mut out: Vec<String> = Vec::with_capacity(ids.len());
        let mut rest: Vec<&String> = ids.iter().collect();
        while !rest.is_empty() {
            let before = rest.len();
            let (ready, later): (Vec<&String>, Vec<&String>) = rest.into_iter().partition(|id| {
                self.entry(id)
                    .requires
                    .iter()
                    .all(|r| !ids.contains(r) || out.contains(r))
            });
            out.extend(ready.into_iter().cloned());
            rest = later;
            if rest.len() == before {
                // A cycle (the install path refuses them); keep the order stable and stop.
                out.extend(rest.into_iter().cloned());
                break;
            }
        }
        out
    }

    /// Every entry, by id.
    pub fn entries(&self) -> impl Iterator<Item = &CatalogEntry> {
        self.entries.values()
    }
}

/// An id as a name: `skin-pack` becomes `Skin Pack`.
#[must_use]
pub fn humanize(id: &str) -> String {
    id.split(['-', '_'])
        .filter(|w| !w.is_empty())
        .map(|w| {
            let mut c = w.chars();
            c.next().map_or_else(String::new, |f| {
                f.to_uppercase().chain(c).collect::<String>()
            })
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::humanize;

    #[test]
    fn an_id_is_humanized_word_by_word() {
        assert_eq!(humanize("skin-pack"), "Skin Pack");
        assert_eq!(humanize("acme_mod-2"), "Acme Mod 2");
        assert_eq!(humanize("solo"), "Solo");
    }
}

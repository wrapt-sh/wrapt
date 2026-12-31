//! The delegations of the foundation plugins (ADR-0126, section 2), built from the plugin catalog
//! and the migration plan's schemas by plugin.
//!
//! Only this file (the composition root) calls [`Delegation::issue`](wrapt_db::Delegation::issue).
//! A pair is allowed when the dependent is a native plugin and the target is a foundation that the
//! dependent `requires` or names `optional`; it is the same rule `plugin-check` applies to the
//! manifests (`foundation-delegation`) and the migrate bootstrap applies to the login roles.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, PoisonError};

use wrapt_db::{Delegation, Schema};
use wrapt_plugins::PluginCatalog;

/// Why a pair got no [`Delegation`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DelegationRefused {
    /// The catalog does not know the dependent or the target.
    UnknownPlugin,
    /// The target is not a foundation plugin.
    NotAFoundation,
    /// The dependent is not a native plugin, so it has no schema or login role to delegate from.
    DependentNotNative,
    /// The dependent neither `requires` the foundation nor names it `optional`.
    PairNotDeclared,
    /// The dependent or the foundation owns no schema in the migration plan.
    NoSchema,
}

impl std::fmt::Display for DelegationRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::UnknownPlugin => "the plugin is not in the catalog",
            Self::NotAFoundation => "the target is not a foundation plugin",
            Self::DependentNotNative => "only a native plugin can open a delegated scope",
            Self::PairNotDeclared => "the plugin does not require or name the foundation optional",
            Self::NoSchema => "the plugin owns no schema",
        })
    }
}

impl std::error::Error for DelegationRefused {}

/// Every [`Delegation`] the manifests allow: one per (native dependent, foundation) pair where the
/// dependent `requires` the foundation or names it `optional`.
#[derive(Debug, Clone)]
pub struct PluginDelegations {
    allowed: BTreeMap<(String, String), Result<Delegation, DelegationRefused>>,
    catalog: PluginCatalog,
    schemas: BTreeMap<String, Vec<Schema>>,
    /// The pairs an adapter asked for and the manifests do not allow.
    refused: Arc<Mutex<BTreeSet<(String, String)>>>,
}

impl PluginDelegations {
    /// The delegations of `catalog`, with `schemas` the plan's schemas by plugin id (from
    /// [`MigrationPlan::plugin_schemas`](wrapt_db::migrate::MigrationPlan::plugin_schemas)).
    #[must_use]
    pub fn new(catalog: &PluginCatalog, schemas: &BTreeMap<String, Vec<Schema>>) -> Self {
        let mut allowed = BTreeMap::new();
        for dependent in catalog.entries() {
            for foundation in catalog.entries().filter(|e| e.foundation) {
                let pair = (dependent.id.clone(), foundation.id.clone());
                let result = issue(catalog, schemas, &pair.0, &pair.1);
                if result != Err(DelegationRefused::PairNotDeclared)
                    && result != Err(DelegationRefused::DependentNotNative)
                {
                    allowed.insert(pair, result);
                }
            }
        }
        Self {
            allowed,
            catalog: catalog.clone(),
            schemas: schemas.clone(),
            refused: Arc::default(),
        }
    }

    /// Notes that an adapter asked for a write handle its plugin has no delegation for.
    #[cfg(feature = "bundled-plugins")]
    pub(crate) fn refuse(&self, dependent: &str, foundation: &str) {
        self.refused
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert((dependent.to_owned(), foundation.to_owned()));
    }

    /// The handles that were asked for and refused while the app was composed, each as a reason
    /// not to start: every write through such a handle would be lost.
    pub(crate) fn problems(&self) -> Vec<String> {
        self.refused
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .map(|(dependent, foundation)| {
                let why = self
                    .issue(dependent, foundation)
                    .err()
                    .map_or_else(String::new, |e| format!(": {e}"));
                format!("`{dependent}` cannot write to the foundation `{foundation}`{why}")
            })
            .collect()
    }

    /// The delegation of `foundation` to `dependent`.
    ///
    /// # Errors
    /// [`DelegationRefused`] naming the first rule the pair breaks.
    pub fn issue(
        &self,
        dependent: &str,
        foundation: &str,
    ) -> Result<Delegation, DelegationRefused> {
        issue(&self.catalog, &self.schemas, dependent, foundation)
    }

    /// The issued delegation of `foundation` to `dependent`, if the manifests allow the pair and
    /// both own a schema.
    #[must_use]
    pub fn get(&self, dependent: &str, foundation: &str) -> Option<&Delegation> {
        self.allowed
            .get(&(dependent.to_owned(), foundation.to_owned()))
            .and_then(|r| r.as_ref().ok())
    }

    /// The allowed pairs that got a delegation, as `(dependent, foundation)`, in order.
    pub fn pairs(&self) -> impl Iterator<Item = (&str, &str)> {
        self.allowed
            .iter()
            .filter(|(_, r)| r.is_ok())
            .map(|((d, f), _)| (d.as_str(), f.as_str()))
    }
}

/// Checks one pair against the catalog and issues its delegation.
fn issue(
    catalog: &PluginCatalog,
    schemas: &BTreeMap<String, Vec<Schema>>,
    dependent: &str,
    foundation: &str,
) -> Result<Delegation, DelegationRefused> {
    let known = |id: &str| catalog.entries().any(|e| e.id == id);
    if !known(dependent) || !known(foundation) {
        return Err(DelegationRefused::UnknownPlugin);
    }
    if !catalog.is_foundation(foundation) {
        return Err(DelegationRefused::NotAFoundation);
    }
    let entry = catalog.entry(dependent);
    if !entry.native {
        return Err(DelegationRefused::DependentNotNative);
    }
    if !entry.requires.contains(foundation) && !entry.optional.contains(foundation) {
        return Err(DelegationRefused::PairNotDeclared);
    }
    let callers = schemas
        .get(dependent)
        .filter(|s| !s.is_empty())
        .ok_or(DelegationRefused::NoSchema)?;
    let target = schemas
        .get(foundation)
        .and_then(|s| s.first())
        .ok_or(DelegationRefused::NoSchema)?;
    Ok(Delegation::issue(
        dependent,
        callers.iter().cloned(),
        target.clone(),
    ))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::collections::{BTreeMap, BTreeSet};

    use wrapt_db::Schema;
    use wrapt_plugins::{CatalogEntry, PluginCatalog};

    use super::{DelegationRefused, PluginDelegations};

    fn entry(id: &str, requires: &[&str], optional: &[&str], foundation: bool) -> CatalogEntry {
        CatalogEntry {
            id: id.to_owned(),
            name: id.to_owned(),
            removable: true,
            core: false,
            requires: requires.iter().map(|s| (*s).to_owned()).collect(),
            ranges: BTreeMap::new(),
            key_prefixes: BTreeSet::new(),
            opt_in: false,
            manifest: None,
            foundation,
            optional: optional.iter().map(|s| (*s).to_owned()).collect(),
            native: true,
        }
    }

    fn schemas(pairs: &[(&str, &[&str])]) -> BTreeMap<String, Vec<Schema>> {
        pairs
            .iter()
            .map(|(plugin, list)| {
                (
                    (*plugin).to_owned(),
                    list.iter().map(|s| Schema::parse(s).unwrap()).collect(),
                )
            })
            .collect()
    }

    fn fixture() -> (PluginCatalog, BTreeMap<String, Vec<Schema>>) {
        let mut service = entry("svc", &["fnd"], &[], false);
        service.native = false;
        let catalog = PluginCatalog::new([
            entry("fnd", &[], &[], true),
            entry("req", &["fnd"], &[], false),
            entry("opt", &[], &["fnd"], false),
            entry("plain", &[], &[], false),
            entry("other", &[], &[], true),
            service,
        ]);
        let schemas = schemas(&[
            ("fnd", &["fx_fnd"]),
            ("req", &["fx_req", "fx_req_more"]),
            ("opt", &["fx_opt"]),
            ("plain", &["fx_plain"]),
            ("other", &["fx_other"]),
            ("svc", &["fx_svc"]),
        ]);
        (catalog, schemas)
    }

    #[test]
    fn delegation_only_for_declared_pairs() {
        let (catalog, schemas) = fixture();
        let delegations = PluginDelegations::new(&catalog, &schemas);

        // A `requires` pair: issued for the dependent's schemas, as the foundation's scope.
        let d = delegations.issue("req", "fnd").unwrap();
        assert_eq!(d.dependent(), "req");
        assert_eq!(d.foundation().name(), "fx_fnd");
        let callers: Vec<&str> = d.callers().iter().map(Schema::name).collect();
        assert_eq!(callers, ["fx_req", "fx_req_more"]);

        // An `optional` pair is issued the same way.
        let d = delegations.issue("opt", "fnd").unwrap();
        assert_eq!(d.dependent(), "opt");
        assert_eq!(d.foundation().name(), "fx_fnd");
        assert_eq!(d.callers()[0].name(), "fx_opt");

        // A plugin the manifests do not tie to the foundation.
        assert_eq!(
            delegations.issue("plain", "fnd").unwrap_err(),
            DelegationRefused::PairNotDeclared
        );
        // A target that is not a foundation, even though `req` is a plugin like any other.
        assert_eq!(
            delegations.issue("opt", "req").unwrap_err(),
            DelegationRefused::NotAFoundation
        );
        // A foundation does not delegate to another foundation it does not name.
        assert_eq!(
            delegations.issue("other", "fnd").unwrap_err(),
            DelegationRefused::PairNotDeclared
        );
        // A dependent that is not a native plugin has no database role to delegate from.
        assert_eq!(
            delegations.issue("svc", "fnd").unwrap_err(),
            DelegationRefused::DependentNotNative
        );
        // Unknown plugins.
        assert_eq!(
            delegations.issue("ghost", "fnd").unwrap_err(),
            DelegationRefused::UnknownPlugin
        );
        assert_eq!(
            delegations.issue("req", "ghost").unwrap_err(),
            DelegationRefused::UnknownPlugin
        );

        // `all` holds exactly the two allowed pairs, and `get` finds them.
        let pairs: Vec<(&str, &str)> = delegations.pairs().collect();
        assert_eq!(pairs, [("opt", "fnd"), ("req", "fnd")]);
        assert!(delegations.get("req", "fnd").is_some());
        assert!(delegations.get("plain", "fnd").is_none());
    }

    #[test]
    fn a_plugin_without_a_schema_gets_no_delegation() {
        let (catalog, mut schemas) = fixture();
        schemas.remove("req");
        let delegations = PluginDelegations::new(&catalog, &schemas);
        assert_eq!(
            delegations.issue("req", "fnd").unwrap_err(),
            DelegationRefused::NoSchema
        );
        assert!(delegations.get("req", "fnd").is_none());
        assert!(delegations.get("opt", "fnd").is_some());
    }
}

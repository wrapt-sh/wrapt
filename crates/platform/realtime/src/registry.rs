//! The collection registry and ref ownership (KR8 plan D5).
//!
//! A *collection* is the REST collection a ref belongs to: `collection:tasks` receives the
//! changes of every entity whose key has the prefix `T`. The registry is built once at
//! composition from the collection specs and a snapshot of the graph registry, which is the
//! source of every ref's owning module (ADR-0008): the subject, a link's other endpoint and a
//! merge's winner are all resolved the same way. A ref whose prefix or namespace nobody
//! registered has no module, and [`wrapt_authz::module_readable`] refuses it for every scoped
//! principal.
//!
//! Plugins that are programs of their own come and go while the server runs: their collections
//! are set with [`RealtimeRegistry::set_plugins`].

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, PoisonError, RwLock};

use wrapt_core::refs::{Prefix, Ref};
use wrapt_graph::{GraphRegistry, ModuleGraph};

use crate::error::RegistryError;

/// The longest collection name.
const MAX_NAME: usize = 64;

/// A REST collection that clients can subscribe to as `collection:<name>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollectionSpec {
    /// The collection name (`tasks`), `[a-z][a-z0-9_-]{0,63}`.
    pub name: String,
    /// The key prefix of the entities in it (`T`). It must be registered in the graph registry;
    /// its module is the collection's module.
    pub prefix: Prefix,
    /// For a collection of child entities (`L-3/run-42` under `L`): the child kind (`run`).
    pub child_kind: Option<String>,
}

impl CollectionSpec {
    /// A collection of the entities with `prefix`.
    #[must_use]
    pub fn new(name: impl Into<String>, prefix: Prefix) -> Self {
        Self {
            name: name.into(),
            prefix,
            child_kind: None,
        }
    }

    /// A collection of the children of kind `kind` under `prefix`.
    #[must_use]
    pub fn child(name: impl Into<String>, prefix: Prefix, kind: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            prefix,
            child_kind: Some(kind.into()),
        }
    }

    fn claim(&self) -> String {
        self.child_kind.as_ref().map_or_else(
            || self.prefix.to_string(),
            |k| format!("{}/{k}", self.prefix),
        )
    }
}

/// The validated collections plus the graph registry's ref ownership.
#[derive(Debug)]
pub struct RealtimeRegistry {
    own: Tables,
    /// The same for the installed plugins.
    plugins: RwLock<Arc<Tables>>,
}

#[derive(Debug, Default)]
struct Tables {
    collections: BTreeMap<String, Collection>,
    by_claim: HashMap<(Prefix, Option<String>), Arc<str>>,
    prefix_modules: HashMap<Prefix, &'static str>,
    namespace_modules: HashMap<String, &'static str>,
}

#[derive(Debug, Clone)]
struct Collection {
    spec: CollectionSpec,
    module: &'static str,
}

impl RealtimeRegistry {
    /// Validates `specs` against `graph` and snapshots its ref ownership.
    ///
    /// # Errors
    /// [`RegistryError`] for a duplicate name or prefix, a malformed name, a prefix the graph
    /// registry does not know, or a child kind its prefix does not declare.
    pub fn new(
        graph: &GraphRegistry,
        specs: impl IntoIterator<Item = CollectionSpec>,
    ) -> Result<Self, RegistryError> {
        let mut own = Tables {
            prefix_modules: graph
                .prefixes()
                .map(|(spec, module)| (spec.prefix, module.module))
                .collect(),
            namespace_modules: graph
                .namespaces()
                .map(|(spec, module)| (spec.namespace.to_owned(), module.module))
                .collect(),
            ..Tables::default()
        };
        for spec in specs {
            own.add(graph, spec)?;
        }
        Ok(Self {
            own,
            plugins: RwLock::default(),
        })
    }

    /// Sets the collections of the installed plugins, in place of those set before. `graph`
    /// already knows the plugins ([`GraphRegistry::set_plugins`]). A collection that does not fit
    /// is left out, and the reason comes back: a plugin has no collection of records that belong to
    /// somebody else, and none with the name of another one.
    pub fn set_plugins(
        &self,
        graph: &GraphRegistry,
        specs: impl IntoIterator<Item = CollectionSpec>,
    ) -> Vec<RegistryError> {
        let modules: Vec<&'static ModuleGraph> = graph.plugins();
        let mut tables = Tables {
            prefix_modules: modules
                .iter()
                .flat_map(|m| m.prefixes.iter().map(|p| (p.prefix, m.module)))
                .collect(),
            ..Tables::default()
        };
        let mut problems = Vec::new();
        for spec in specs {
            let added = if !tables.prefix_modules.contains_key(&spec.prefix) {
                Err(RegistryError::UnknownPrefix {
                    collection: spec.name,
                    prefix: spec.prefix.to_string(),
                })
            } else if let Some(first) = self.own.collections.get(&spec.name) {
                Err(RegistryError::DuplicateName {
                    first: first.spec.claim(),
                    second: spec.claim(),
                    name: spec.name,
                })
            } else {
                tables.add(graph, spec)
            };
            problems.extend(added.err());
        }
        *self.plugins.write().unwrap_or_else(PoisonError::into_inner) = Arc::new(tables);
        problems
    }

    fn plugins(&self) -> Arc<Tables> {
        self.plugins
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The module that owns `reference`: the module that registered its prefix or namespace in
    /// the graph registry. `None` when nobody did.
    #[must_use]
    pub fn module_of(&self, reference: &Ref) -> Option<&'static str> {
        match reference {
            Ref::Key(k) => {
                let prefix = k.key.prefix();
                let own = self.own.prefix_modules.get(&prefix).copied();
                own.or_else(|| self.plugins().prefix_modules.get(&prefix).copied())
            }
            Ref::External(e) => self.own.namespace_modules.get(e.namespace()).copied(),
        }
    }

    /// The module of `reference` as a plain string for authorization: `""` when it has none,
    /// which no scoped principal can read.
    #[must_use]
    pub fn module_str(&self, reference: &Ref) -> &'static str {
        self.module_of(reference).unwrap_or("")
    }

    /// The registry's name for the module called `name` (as the graph stores it for an
    /// entity): `""` when no prefix or namespace belongs to a module of that name, which no
    /// scoped principal can read.
    #[must_use]
    pub fn module_name(&self, name: &str) -> &'static str {
        self.own
            .module_name(name)
            .or_else(|| self.plugins().module_name(name))
            .unwrap_or("")
    }

    /// The registered collection `reference` belongs to, if any: its prefix and, for a child
    /// ref, its child kind.
    #[must_use]
    pub fn collection_of(&self, reference: &Ref) -> Option<Arc<str>> {
        let Ref::Key(k) = reference else {
            return None;
        };
        let claim = (
            k.key.prefix(),
            k.child.as_ref().map(|c| c.kind().to_owned()),
        );
        let own = self.own.by_claim.get(&claim).cloned();
        own.or_else(|| self.plugins().by_claim.get(&claim).cloned())
    }

    /// Whether `name` is a registered collection.
    #[must_use]
    pub fn has_collection(&self, name: &str) -> bool {
        self.collection_module(name).is_some()
    }

    /// The module that owns the collection `name`.
    #[must_use]
    pub fn collection_module(&self, name: &str) -> Option<&'static str> {
        let own = self.own.collections.get(name).map(|c| c.module);
        own.or_else(|| self.plugins().collections.get(name).map(|c| c.module))
    }

    /// The collections of this build, by name.
    pub fn collections(&self) -> impl Iterator<Item = &CollectionSpec> {
        self.own.collections.values().map(|c| &c.spec)
    }
}

impl Tables {
    fn module_name(&self, name: &str) -> Option<&'static str> {
        self.prefix_modules
            .values()
            .chain(self.namespace_modules.values())
            .copied()
            .find(|m| *m == name)
    }

    fn add(&mut self, graph: &GraphRegistry, spec: CollectionSpec) -> Result<(), RegistryError> {
        if !valid_name(&spec.name) {
            return Err(RegistryError::BadName(spec.name));
        }
        if let Some(first) = self.collections.get(&spec.name) {
            return Err(RegistryError::DuplicateName {
                name: spec.name.clone(),
                first: first.spec.claim(),
                second: spec.claim(),
            });
        }
        let Some(prefix_spec) = graph.prefix(&spec.prefix) else {
            return Err(RegistryError::UnknownPrefix {
                collection: spec.name,
                prefix: spec.prefix.to_string(),
            });
        };
        if let Some(kind) = &spec.child_kind
            && !prefix_spec.children.iter().any(|c| c.kind == kind)
        {
            return Err(RegistryError::UnknownChildKind {
                collection: spec.name,
                prefix: spec.prefix.to_string(),
                kind: kind.clone(),
            });
        }
        let claim = (spec.prefix, spec.child_kind.clone());
        if let Some(first) = self.by_claim.get(&claim) {
            return Err(RegistryError::DuplicatePrefix {
                prefix: spec.claim(),
                first: first.to_string(),
                second: spec.name,
            });
        }
        let module = self
            .prefix_modules
            .get(&spec.prefix)
            .copied()
            .unwrap_or_default();
        self.by_claim.insert(claim, Arc::from(spec.name.as_str()));
        self.collections
            .insert(spec.name.clone(), Collection { spec, module });
        Ok(())
    }
}

fn valid_name(name: &str) -> bool {
    let b = name.as_bytes();
    !b.is_empty()
        && b.len() <= MAX_NAME
        && b[0].is_ascii_lowercase()
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'_' | b'-'))
}

#[cfg(test)]
pub(crate) mod fixtures {
    //! The fixture graph registry the realtime unit tests share: `WG` (the "widgets", with a
    //! `part` child kind), `GD` (the "gadgets") and the namespace `gx` (gadgets).
    //!
    //! Scopes can only name the modules in `wrapt_core::principal::MODULES`, so a scoped
    //! principal could never read modules called `widgets` or `gadgets`. The fixture therefore
    //! registers the widgets as module `tasks` and the gadgets as module `notes`; the
    //! collections keep the names `widgets` and `gadgets`.

    use wrapt_core::refs::Prefix;
    use wrapt_db::Schema;
    use wrapt_graph::{ChildSpec, GraphRegistry, ModuleGraph, NamespaceSpec, PrefixSpec};

    use super::{CollectionSpec, RealtimeRegistry};

    /// The module that owns `WG` (a name scopes can use).
    pub(crate) const WIDGETS: &str = "tasks";
    /// The module that owns `GD` and `gx`.
    pub(crate) const GADGETS: &str = "notes";

    const PART: ChildSpec = ChildSpec {
        kind: "part",
        route: "/widgets/{key}/parts/{number}",
    };
    const WG: PrefixSpec = PrefixSpec {
        prefix: Prefix::new("WG"),
        module: WIDGETS,
        entity_type: "widget",
        children: &[PART],
        autodetect: true,
        route: "/widgets/{key}",
        previous_owner: None,
    };
    const GD: PrefixSpec = PrefixSpec {
        prefix: Prefix::new("GD"),
        module: GADGETS,
        entity_type: "gadget",
        children: &[],
        autodetect: false,
        route: "/gadgets/{key}",
        previous_owner: None,
    };
    const GX: NamespaceSpec = NamespaceSpec {
        namespace: "gx",
        entity_type: "gadget_account",
        route: "/gadgets/accounts/{id}",
    };

    pub(crate) fn graph() -> GraphRegistry {
        GraphRegistry::builder()
            .module(ModuleGraph {
                schema: Schema::new("fx_widgets"),
                module: WIDGETS,
                prefixes: &[WG],
                namespaces: &[],
                link_kinds: &[],
            })
            .module(ModuleGraph {
                schema: Schema::new("fx_gadgets"),
                module: GADGETS,
                prefixes: &[GD],
                namespaces: &[GX],
                link_kinds: &[],
            })
            .build()
            .expect("fixture graph registry")
    }

    pub(crate) fn registry() -> RealtimeRegistry {
        RealtimeRegistry::new(
            &graph(),
            [
                CollectionSpec::new("widgets", Prefix::new("WG")),
                CollectionSpec::child("widget-parts", Prefix::new("WG"), "part"),
                CollectionSpec::new("gadgets", Prefix::new("GD")),
            ],
        )
        .expect("fixture realtime registry")
    }
}

#[cfg(test)]
mod tests {
    use std::str::FromStr;

    use super::fixtures::{GADGETS, WIDGETS, graph, registry};
    use super::*;

    fn r(s: &str) -> Ref {
        Ref::from_str(s).expect("ref")
    }

    #[test]
    fn a_module_name_resolves_to_the_registrys_or_nothing() {
        let reg = registry();
        assert_eq!(reg.module_name(GADGETS), GADGETS);
        assert_eq!(reg.module_name("no-such-module"), "");
    }

    #[test]
    fn modules_come_from_the_graph_registry() {
        let reg = registry();
        assert_eq!(reg.module_of(&r("WG-1")), Some(WIDGETS));
        assert_eq!(reg.module_of(&r("WG-1/part-2")), Some(WIDGETS));
        assert_eq!(reg.module_of(&r("GD-7")), Some(GADGETS));
        assert_eq!(reg.module_of(&r("gx:acct_1")), Some(GADGETS));
        assert_eq!(reg.module_of(&r("ZZ-1")), None, "unregistered prefix");
        assert_eq!(
            reg.module_of(&r("nope:abc")),
            None,
            "unregistered namespace"
        );
        assert_eq!(reg.module_str(&r("ZZ-1")), "");
        assert_eq!(reg.module_str(&r("WG-9")), WIDGETS);
    }

    #[test]
    fn collections_of_refs() {
        let reg = registry();
        assert_eq!(reg.collection_of(&r("WG-1")).as_deref(), Some("widgets"));
        assert_eq!(
            reg.collection_of(&r("WG-1/part-3")).as_deref(),
            Some("widget-parts")
        );
        assert_eq!(reg.collection_of(&r("GD-4")).as_deref(), Some("gadgets"));
        assert_eq!(reg.collection_of(&r("GD-4/part-1")), None);
        assert_eq!(reg.collection_of(&r("gx:acct_1")), None);
        assert_eq!(reg.collection_of(&r("ZZ-1")), None);
        assert!(reg.has_collection("widgets") && !reg.has_collection("tasks"));
        assert_eq!(reg.collection_module("gadgets"), Some(GADGETS));
        assert_eq!(reg.collection_module("tasks"), None);
        assert_eq!(reg.collections().count(), 3);
    }

    #[test]
    fn plugins_bring_collections_of_their_own_records_only() {
        const COUNTERS: ModuleGraph = ModuleGraph {
            schema: wrapt_db::Schema::new("counters"),
            module: "counters",
            prefixes: &[wrapt_graph::PrefixSpec {
                prefix: Prefix::new("CNT"),
                module: "counters",
                entity_type: "counter",
                children: &[],
                autodetect: true,
                route: "/counters/{key}",
                previous_owner: None,
            }],
            namespaces: &[],
            link_kinds: &[],
        };
        static PLUGIN: std::sync::LazyLock<ModuleGraph> = std::sync::LazyLock::new(|| COUNTERS);
        let (g, reg) = (graph(), registry());
        let cnt = Prefix::new("CNT");
        assert_eq!(reg.module_str(&r("CNT-1")), "");

        assert!(g.set_plugins(&[&PLUGIN]).is_empty());
        let problems = reg.set_plugins(
            &g,
            [
                CollectionSpec::new("counters", cnt),
                // The name of another collection, and records of another module.
                CollectionSpec::new("widgets", cnt),
                CollectionSpec::new("stolen", Prefix::new("GD")),
            ],
        );
        assert_eq!(problems.len(), 2, "{problems:?}");
        assert_eq!(reg.module_of(&r("CNT-1")), Some("counters"));
        assert_eq!(reg.module_name("counters"), "counters");
        assert_eq!(reg.collection_of(&r("CNT-1")).as_deref(), Some("counters"));
        assert_eq!(reg.collection_module("counters"), Some("counters"));
        assert_eq!(reg.collection_module("widgets"), Some(WIDGETS));
        assert!(!reg.has_collection("stolen"));

        // The plugin was purged.
        assert!(g.set_plugins(&[]).is_empty());
        assert!(reg.set_plugins(&g, []).is_empty());
        assert_eq!(reg.module_of(&r("CNT-1")), None);
        assert!(!reg.has_collection("counters"));
    }

    #[test]
    fn invalid_registrations_are_refused() {
        let g = graph();
        let wg = Prefix::new("WG");
        let build = |specs: Vec<CollectionSpec>| RealtimeRegistry::new(&g, specs).unwrap_err();
        assert!(matches!(
            build(vec![
                CollectionSpec::new("things", wg),
                CollectionSpec::new("things", Prefix::new("GD"))
            ]),
            RegistryError::DuplicateName { name, .. } if name == "things"
        ));
        let e = build(vec![
            CollectionSpec::new("a", wg),
            CollectionSpec::new("b", wg),
        ]);
        assert!(
            matches!(&e, RegistryError::DuplicatePrefix { prefix, first, second }
                if prefix == "WG" && first == "a" && second == "b"),
            "{e}"
        );
        for bad in ["", "Widgets", "1a", "a b", "a/b", &"x".repeat(65)] {
            assert!(
                matches!(
                    build(vec![CollectionSpec::new(bad, wg)]),
                    RegistryError::BadName(_)
                ),
                "{bad:?}"
            );
        }
        assert!(matches!(
            build(vec![CollectionSpec::new("zz", Prefix::new("ZZ"))]),
            RegistryError::UnknownPrefix { prefix, .. } if prefix == "ZZ"
        ));
        assert!(matches!(
            build(vec![CollectionSpec::child("parts", wg, "nope")]),
            RegistryError::UnknownChildKind { kind, .. } if kind == "nope"
        ));
        assert!(matches!(
            build(vec![CollectionSpec::child(
                "parts",
                Prefix::new("GD"),
                "part"
            )]),
            RegistryError::UnknownChildKind { .. }
        ));
    }
}

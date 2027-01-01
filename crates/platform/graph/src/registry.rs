//! The registry in code: prefixes, external namespaces and link kinds, owned per schema
//! (ADR-0008, plan D3).
//!
//! A module declares one [`ModuleGraph`]. [`GraphRegistry::builder`] starts with the platform link
//! kinds, [`RegistryBuilder::module`] adds each module and [`RegistryBuilder::build`] checks the
//! whole: duplicates, name shapes, route placeholders and allowed-prefix lists.
//! [`Graph::sync_registry`](crate::Graph::sync_registry) mirrors the result into the database.
//!
//! Plugins that are programs of their own come and go while the server runs:
//! [`GraphRegistry::set_plugins`] says which are installed, and every lookup finds them too. Their
//! rows in the database are written where they are installed, not by `sync_registry`.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{PoisonError, RwLock};

use wrapt_core::refs::Prefix;
use wrapt_db::Schema;

use crate::{RegistryError, SCHEMA};

/// A child entity kind of a prefix, such as `run` under `L`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChildSpec {
    /// The kind, `[a-z][a-z0-9]{0,31}`.
    pub kind: &'static str,
    /// The route template; must contain `{key}` and `{number}`, e.g. `/widgets/{key}/parts/{number}`.
    pub route: &'static str,
}

/// A key prefix registered by a module.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PrefixSpec {
    /// The prefix.
    pub prefix: Prefix,
    /// The owning module; must equal the [`ModuleGraph`]'s.
    pub module: &'static str,
    /// The entity type, `[a-z][a-z0-9_]*`.
    pub entity_type: &'static str,
    /// The kinds of child entities.
    pub children: &'static [ChildSpec],
    /// Whether bare tokens such as `T-205` in prose are detected as references.
    pub autodetect: bool,
    /// The route template; must contain `{key}`, e.g. `/widgets/{key}`.
    pub route: &'static str,
    /// The other member of this prefix's owner group across a two-release ownership move
    /// (ADR-0126 section 15, DR5a): the module the prefix moves to (release R1) or came from
    /// (release R2). A stored `graph.prefix` owner equal to `module` or to this name is accepted
    /// at start-up, and a `graph.entity` row of this prefix whose `module` is either member is
    /// writable by a transaction of either member's schema. `None` for every prefix that is not
    /// being handed over; nothing else is widened.
    pub previous_owner: Option<&'static str>,
}

impl PrefixSpec {
    /// Whether `module` belongs to this prefix's owner group: the owning module or its
    /// [`previous_owner`](PrefixSpec::previous_owner) (ADR-0126 section 15, DR5a).
    #[must_use]
    pub fn in_owner_group(&self, module: &str) -> bool {
        module == self.module || self.previous_owner == Some(module)
    }
}

/// An external namespace (`stripe:acme:cus_123`), registered in code only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NamespaceSpec {
    /// The namespace, `[a-z][a-z0-9_]*`.
    pub namespace: &'static str,
    /// The entity type of its entities.
    pub entity_type: &'static str,
    /// The route template; must contain `{id}` (percent-encoded when filled in).
    pub route: &'static str,
}

/// A kind of link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LinkKindSpec {
    /// The kind, `[a-z][a-z0-9_]*`.
    pub kind: &'static str,
    /// How the source reads the link (`blocks`).
    pub label: &'static str,
    /// How the target reads it (`blocked by`).
    pub inverse_label: &'static str,
    /// Stored once with `from_id < to_id` and shown from both sides.
    pub symmetric: bool,
    /// Prefixes allowed as the source; `None` allows any entity.
    pub allowed_from: Option<&'static [&'static str]>,
    /// Prefixes allowed as the target; `None` allows any entity.
    pub allowed_to: Option<&'static [&'static str]>,
}

/// Everything one module registers with the graph.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleGraph {
    /// The schema (and so the role) that owns the module's entities.
    pub schema: Schema,
    /// The module name, stored in `graph.entity.module`.
    pub module: &'static str,
    /// Its key prefixes.
    pub prefixes: &'static [PrefixSpec],
    /// Its external namespaces.
    pub namespaces: &'static [NamespaceSpec],
    /// The link kinds it owns.
    pub link_kinds: &'static [LinkKindSpec],
}

const fn platform_kind(
    kind: &'static str,
    label: &'static str,
    inverse_label: &'static str,
    symmetric: bool,
) -> LinkKindSpec {
    LinkKindSpec {
        kind,
        label,
        inverse_label,
        symmetric,
        allowed_from: None,
        allowed_to: None,
    }
}

/// The link kinds the platform owns (module `graph`); any prefix is allowed at both ends.
pub const PLATFORM_LINK_KINDS: &[LinkKindSpec] = &[
    platform_kind("mentions", "mentions", "mentioned in", false),
    platform_kind("attached", "attached to", "has attached", false),
    platform_kind("relates_to", "relates to", "relates to", true),
    platform_kind("created_from", "created from", "created", false),
    platform_kind("discussed_in", "discussed in", "discussed", false),
    platform_kind("works_on", "works on", "worked on by", false),
    platform_kind("about", "about", "subject of", false),
];

/// The module name of the platform's own entries.
pub(crate) const PLATFORM_MODULE: &str = "graph";

static PLATFORM: std::sync::LazyLock<ModuleGraph> = std::sync::LazyLock::new(|| ModuleGraph {
    schema: SCHEMA,
    module: PLATFORM_MODULE,
    prefixes: &[],
    namespaces: &[],
    link_kinds: PLATFORM_LINK_KINDS,
});

/// What [`GraphRegistry::owner_of`] looks up.
#[derive(Debug, Clone, Copy)]
pub enum Subject<'a> {
    /// A key prefix.
    Prefix(Prefix),
    /// An external namespace.
    Namespace(&'a str),
    /// A link kind.
    LinkKind(&'a str),
}

#[derive(Debug, Clone, Copy)]
struct At {
    module: usize,
    index: usize,
}

/// The validated registry of every module's prefixes, namespaces and link kinds.
#[derive(Debug)]
pub struct GraphRegistry {
    modules: Vec<ModuleGraph>,
    prefixes: BTreeMap<Prefix, At>,
    namespaces: BTreeMap<&'static str, At>,
    kinds: BTreeMap<&'static str, At>,
    /// What the installed plugins register.
    plugins: RwLock<Vec<&'static ModuleGraph>>,
    /// Prefixes of others that a bare token may have, in the program of a plugin.
    foreign: RwLock<BTreeSet<Prefix>>,
}

/// Builds a [`GraphRegistry`].
#[derive(Debug)]
pub struct RegistryBuilder {
    modules: Vec<ModuleGraph>,
}

impl GraphRegistry {
    /// A builder that already holds the platform link kinds.
    #[must_use]
    pub fn builder() -> RegistryBuilder {
        RegistryBuilder {
            modules: vec![PLATFORM.clone()],
        }
    }

    /// The modules of this build, the platform's own entry first.
    #[must_use]
    pub fn modules(&self) -> &[ModuleGraph] {
        &self.modules
    }

    /// What the installed plugins register.
    #[must_use]
    pub fn plugins(&self) -> Vec<&'static ModuleGraph> {
        self.plugins
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Sets what the installed plugins register, in place of what was set before. One that does
    /// not fit beside this build and the ones before it is left out, and the reason comes back: a
    /// plugin never takes a prefix or a kind of link that belongs to somebody else. Their kinds of
    /// link may name the prefixes of each other, whichever comes first. They bring prefixes and
    /// kinds of link; namespaces belong to this build.
    pub fn set_plugins(&self, plugins: &[&'static ModuleGraph]) -> Vec<RegistryError> {
        let mut problems = Vec::new();
        // Who has which prefix comes first, without the kinds of link.
        let mut fitting: Vec<&'static ModuleGraph> = Vec::new();
        for plugin in plugins {
            match self.beside(&fitting, &[], plugin, false) {
                Ok(()) => fitting.push(plugin),
                Err(problem) => problems.push(problem),
            }
        }
        // Then the kinds of link, among all of these. Whoever falls out here takes its prefixes
        // along, and others may have named them.
        loop {
            let mut linked: Vec<&'static ModuleGraph> = Vec::new();
            for plugin in &fitting {
                match self.beside(&fitting, &linked, plugin, true) {
                    Ok(()) => linked.push(plugin),
                    Err(problem) => problems.push(problem),
                }
            }
            if linked.len() == fitting.len() {
                break;
            }
            fitting = linked;
        }
        *self.plugins.write().unwrap_or_else(PoisonError::into_inner) = fitting;
        problems
    }

    /// Whether `plugin` fits beside this build, the prefixes of `known` and the kinds of link of
    /// `linked`. Its own kinds of link count when `links` says so.
    fn beside(
        &self,
        known: &[&'static ModuleGraph],
        linked: &[&'static ModuleGraph],
        plugin: &'static ModuleGraph,
        links: bool,
    ) -> Result<(), RegistryError> {
        let mut all = RegistryBuilder {
            modules: self.modules.clone(),
        };
        let is = |a: &ModuleGraph, b: &ModuleGraph| std::ptr::eq(a, b);
        for module in known.iter().filter(|m| !is(m, plugin)).chain([&plugin]) {
            let counts = if is(module, plugin) {
                links
            } else {
                linked.iter().any(|m| is(m, module))
            };
            let mut module = (*module).clone();
            if !counts {
                module.link_kinds = &[];
            }
            all = all.module(module);
        }
        all.build().map(drop)
    }

    /// The installed plugin that registered what `find` looks for, with it.
    fn of_plugin<T>(
        &self,
        find: impl Fn(&'static ModuleGraph) -> Option<T>,
    ) -> Option<(&'static ModuleGraph, T)> {
        self.plugins
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .find_map(|m| find(m).map(|found| (*m, found)))
    }

    /// The spec of a prefix.
    #[must_use]
    pub fn prefix(&self, prefix: &Prefix) -> Option<&PrefixSpec> {
        match self.prefixes.get(prefix) {
            Some(at) => self.modules[at.module].prefixes.get(at.index),
            None => self
                .of_plugin(|m| m.prefixes.iter().find(|p| p.prefix == *prefix))
                .map(|(_, spec)| spec),
        }
    }

    /// The spec of a namespace.
    #[must_use]
    pub fn namespace(&self, namespace: &str) -> Option<&NamespaceSpec> {
        let at = self.namespaces.get(namespace)?;
        self.modules[at.module].namespaces.get(at.index)
    }

    /// The spec of a link kind.
    #[must_use]
    pub fn link_kind(&self, kind: &str) -> Option<&LinkKindSpec> {
        match self.kinds.get(kind) {
            Some(at) => self.modules[at.module].link_kinds.get(at.index),
            None => self
                .of_plugin(|m| m.link_kinds.iter().find(|k| k.kind == kind))
                .map(|(_, spec)| spec),
        }
    }

    /// Whether a bare `PREFIX-n` token is detected as a reference; false for an unknown prefix.
    #[must_use]
    pub fn autodetect(&self, prefix: Prefix) -> bool {
        match self.prefix(&prefix) {
            Some(spec) => spec.autodetect,
            None => self
                .foreign
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .contains(&prefix),
        }
    }

    /// Sets which prefixes of others are detected in a text, in place of those set before. A
    /// plugin that is a program of its own registers only its own records, and Wrapt tells it
    /// these.
    pub fn set_foreign(&self, prefixes: BTreeSet<Prefix>) {
        *self.foreign.write().unwrap_or_else(PoisonError::into_inner) = prefixes;
    }

    /// The module that registered `subject`.
    #[must_use]
    pub fn module_of(&self, subject: Subject<'_>) -> Option<&ModuleGraph> {
        let at = match subject {
            Subject::Prefix(p) => self.prefixes.get(&p),
            Subject::Namespace(n) => self.namespaces.get(n),
            Subject::LinkKind(k) => self.kinds.get(k),
        };
        if let Some(at) = at {
            return Some(&self.modules[at.module]);
        }
        self.of_plugin(|m| match subject {
            Subject::Prefix(p) => m.prefixes.iter().any(|s| s.prefix == p).then_some(()),
            Subject::LinkKind(k) => m.link_kinds.iter().any(|s| s.kind == k).then_some(()),
            Subject::Namespace(_) => None,
        })
        .map(|(module, ())| module)
    }

    /// The schema whose role owns `subject`.
    #[must_use]
    pub fn owner_of(&self, subject: Subject<'_>) -> Option<&Schema> {
        self.module_of(subject).map(|m| &m.schema)
    }

    /// Every prefix of this build with the module that registered it, in prefix order.
    pub fn prefixes(&self) -> impl Iterator<Item = (&PrefixSpec, &ModuleGraph)> {
        self.prefixes
            .values()
            .filter_map(|at| self.entry(at, |m| m.prefixes))
    }

    /// Every namespace with its module, in name order.
    pub fn namespaces(&self) -> impl Iterator<Item = (&NamespaceSpec, &ModuleGraph)> {
        self.namespaces
            .values()
            .filter_map(|at| self.entry(at, |m| m.namespaces))
    }

    /// Every link kind of this build with its module, in name order.
    pub fn link_kinds(&self) -> impl Iterator<Item = (&LinkKindSpec, &ModuleGraph)> {
        self.kinds
            .values()
            .filter_map(|at| self.entry(at, |m| m.link_kinds))
    }

    fn entry<'a, T>(
        &'a self,
        at: &At,
        pick: impl Fn(&'a ModuleGraph) -> &'a [T],
    ) -> Option<(&'a T, &'a ModuleGraph)> {
        let module = &self.modules[at.module];
        pick(module).get(at.index).map(|t| (t, module))
    }
}

impl RegistryBuilder {
    /// Adds a module's registrations.
    #[must_use]
    pub fn module(mut self, module: ModuleGraph) -> Self {
        self.modules.push(module);
        self
    }

    /// Checks everything and builds the registry.
    ///
    /// # Errors
    /// [`RegistryError`] for a duplicate prefix, namespace, link kind or schema, a spec whose
    /// module differs from its `ModuleGraph`'s, a malformed name, a route without its
    /// placeholders, a repeated child kind, or an allowed-prefix list naming an unknown prefix.
    pub fn build(self) -> Result<GraphRegistry, RegistryError> {
        let mut schemas: BTreeMap<String, &'static str> = BTreeMap::new();
        let mut prefixes = BTreeMap::new();
        let mut namespaces = BTreeMap::new();
        let mut kinds = BTreeMap::new();
        for (mi, m) in self.modules.iter().enumerate() {
            if let Some(first) = schemas.insert(m.schema.name().to_owned(), m.module) {
                return Err(duplicate("schema", m.schema.name(), first, m.module));
            }
            for (i, p) in m.prefixes.iter().enumerate() {
                check_prefix(m, p)?;
                let at = At {
                    module: mi,
                    index: i,
                };
                if let Some(prev) = prefixes.insert(p.prefix, at) {
                    let first = self.modules[prev.module].module;
                    return Err(duplicate("prefix", p.prefix.as_str(), first, m.module));
                }
            }
            for (i, n) in m.namespaces.iter().enumerate() {
                check_namespace(m, n)?;
                let at = At {
                    module: mi,
                    index: i,
                };
                if let Some(prev) = namespaces.insert(n.namespace, at) {
                    let first = self.modules[prev.module].module;
                    return Err(duplicate("namespace", n.namespace, first, m.module));
                }
            }
            for (i, k) in m.link_kinds.iter().enumerate() {
                require_shape(
                    m,
                    "link kind",
                    k.kind,
                    is_snake(k.kind, 64),
                    "[a-z][a-z0-9_]{0,63}",
                )?;
                let at = At {
                    module: mi,
                    index: i,
                };
                if let Some(prev) = kinds.insert(k.kind, at) {
                    let first = self.modules[prev.module].module;
                    return Err(duplicate("link kind", k.kind, first, m.module));
                }
            }
        }
        for m in &self.modules {
            for k in m.link_kinds {
                for (list, names) in [
                    ("allowed_from", k.allowed_from),
                    ("allowed_to", k.allowed_to),
                ] {
                    for name in names.unwrap_or_default() {
                        let known = Prefix::try_new(name)
                            .ok()
                            .is_some_and(|p| prefixes.contains_key(&p));
                        if !known {
                            return Err(RegistryError::UnknownPrefix {
                                kind: k.kind.to_owned(),
                                module: m.module.to_owned(),
                                list,
                                prefix: (*name).to_owned(),
                            });
                        }
                    }
                }
            }
        }
        Ok(GraphRegistry {
            modules: self.modules,
            prefixes,
            namespaces,
            kinds,
            plugins: RwLock::default(),
            foreign: RwLock::default(),
        })
    }
}

fn duplicate(what: &'static str, name: &str, first: &str, second: &str) -> RegistryError {
    RegistryError::Duplicate {
        what,
        name: name.to_owned(),
        first: first.to_owned(),
        second: second.to_owned(),
    }
}

/// `[a-z][a-z0-9_]*` of at most `max` bytes.
fn is_snake(s: &str, max: usize) -> bool {
    s.len() <= max
        && s.bytes().next().is_some_and(|b| b.is_ascii_lowercase())
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// `[a-z][a-z0-9]{0,31}`.
fn is_child_kind(s: &str) -> bool {
    s.len() <= 32
        && s.bytes().next().is_some_and(|b| b.is_ascii_lowercase())
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

fn require_shape(
    m: &ModuleGraph,
    what: &'static str,
    name: &str,
    ok: bool,
    expected: &'static str,
) -> Result<(), RegistryError> {
    if ok {
        Ok(())
    } else {
        Err(RegistryError::BadName {
            module: m.module.to_owned(),
            what,
            name: name.to_owned(),
            expected,
        })
    }
}

fn require_route(
    m: &ModuleGraph,
    what: String,
    route: &str,
    placeholders: &'static [&'static str],
    described: &'static str,
) -> Result<(), RegistryError> {
    if placeholders.iter().all(|p| route.contains(p)) {
        Ok(())
    } else {
        Err(RegistryError::BadRoute {
            module: m.module.to_owned(),
            what,
            route: route.to_owned(),
            placeholders: described,
        })
    }
}

fn check_prefix(m: &ModuleGraph, p: &PrefixSpec) -> Result<(), RegistryError> {
    if p.module != m.module {
        return Err(RegistryError::ModuleMismatch {
            prefix: p.prefix.to_string(),
            spec: p.module.to_owned(),
            module: m.module.to_owned(),
        });
    }
    require_shape(
        m,
        "entity type",
        p.entity_type,
        is_snake(p.entity_type, 64),
        "[a-z][a-z0-9_]{0,63}",
    )?;
    require_route(
        m,
        format!("prefix {}", p.prefix),
        p.route,
        &["{key}"],
        "{key}",
    )?;
    for (i, c) in p.children.iter().enumerate() {
        require_shape(
            m,
            "child kind",
            c.kind,
            is_child_kind(c.kind),
            "[a-z][a-z0-9]{0,31}",
        )?;
        require_route(
            m,
            format!("child kind {} of prefix {}", c.kind, p.prefix),
            c.route,
            &["{key}", "{number}"],
            "{key} and {number}",
        )?;
        if p.children[..i].iter().any(|d| d.kind == c.kind) {
            return Err(RegistryError::DuplicateChild {
                module: m.module.to_owned(),
                prefix: p.prefix.to_string(),
                kind: c.kind.to_owned(),
            });
        }
    }
    Ok(())
}

fn check_namespace(m: &ModuleGraph, n: &NamespaceSpec) -> Result<(), RegistryError> {
    require_shape(
        m,
        "namespace",
        n.namespace,
        is_snake(n.namespace, 32),
        "[a-z][a-z0-9_]{0,31}",
    )?;
    require_shape(
        m,
        "entity type",
        n.entity_type,
        is_snake(n.entity_type, 64),
        "[a-z][a-z0-9_]{0,63}",
    )?;
    require_route(
        m,
        format!("namespace {}", n.namespace),
        n.route,
        &["{id}"],
        "{id}",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const PART: ChildSpec = ChildSpec {
        kind: "part",
        route: "/widgets/{key}/parts/{number}",
    };
    const WG: PrefixSpec = PrefixSpec {
        prefix: Prefix::new("WG"),
        module: "widgets",
        entity_type: "widget",
        children: &[PART],
        autodetect: true,
        route: "/widgets/{key}",
        previous_owner: None,
    };
    const GD: PrefixSpec = PrefixSpec {
        prefix: Prefix::new("GD"),
        module: "gadgets",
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
    const BLOCKS: LinkKindSpec = LinkKindSpec {
        kind: "fx_blocks",
        label: "blocks",
        inverse_label: "blocked by",
        symmetric: false,
        allowed_from: Some(&["WG"]),
        allowed_to: Some(&["WG", "GD"]),
    };

    fn widgets() -> ModuleGraph {
        ModuleGraph {
            schema: Schema::new("fx_widgets"),
            module: "widgets",
            prefixes: &[WG],
            namespaces: &[],
            link_kinds: &[BLOCKS],
        }
    }

    fn gadgets() -> ModuleGraph {
        ModuleGraph {
            schema: Schema::new("fx_gadgets"),
            module: "gadgets",
            prefixes: &[GD],
            namespaces: &[GX],
            link_kinds: &[],
        }
    }

    fn two() -> RegistryBuilder {
        GraphRegistry::builder().module(widgets()).module(gadgets())
    }

    #[test]
    fn a_valid_registry_has_the_platform_kinds_and_every_module() {
        let r = two().build().unwrap();
        for k in [
            "mentions",
            "attached",
            "relates_to",
            "created_from",
            "discussed_in",
            "works_on",
            "about",
        ] {
            let spec = r.link_kind(k).unwrap_or_else(|| panic!("{k}"));
            assert!(spec.allowed_from.is_none() && spec.allowed_to.is_none());
            assert_eq!(r.owner_of(Subject::LinkKind(k)), Some(&SCHEMA));
        }
        assert!(r.link_kind("relates_to").unwrap().symmetric);
        assert!(!r.link_kind("mentions").unwrap().symmetric);
        assert_eq!(r.prefix(&Prefix::new("WG")), Some(&WG));
        assert_eq!(r.namespace("gx"), Some(&GX));
        assert_eq!(r.link_kind("fx_blocks"), Some(&BLOCKS));
        assert!(r.prefix(&Prefix::new("ZZ")).is_none());
        assert_eq!(r.modules().len(), 3);
        assert_eq!(r.prefixes().count(), 2);
        assert_eq!(r.namespaces().count(), 1);
        assert_eq!(r.link_kinds().count(), PLATFORM_LINK_KINDS.len() + 1);
    }

    #[test]
    fn duplicates_name_both_modules() {
        let mut other = gadgets();
        const WG_AS_GADGETS: PrefixSpec = PrefixSpec {
            prefix: Prefix::new("WG"),
            module: "gadgets",
            ..GD
        };
        other.prefixes = &[WG_AS_GADGETS];
        let e = GraphRegistry::builder()
            .module(widgets())
            .module(other)
            .build()
            .unwrap_err();
        assert_eq!(e, duplicate("prefix", "WG", "widgets", "gadgets"));
        assert!(e.to_string().contains("widgets") && e.to_string().contains("gadgets"));

        let mut other = gadgets();
        other.namespaces = &[GX];
        let mut first = widgets();
        first.namespaces = &[GX];
        let e = GraphRegistry::builder()
            .module(first)
            .module(other)
            .build()
            .unwrap_err();
        assert_eq!(e, duplicate("namespace", "gx", "widgets", "gadgets"));

        let mut other = gadgets();
        other.link_kinds = &[BLOCKS];
        let e = two_with(widgets(), other).unwrap_err();
        assert_eq!(e, duplicate("link kind", "fx_blocks", "widgets", "gadgets"));

        let mut other = gadgets();
        other.schema = Schema::new("fx_widgets");
        let e = two_with(widgets(), other).unwrap_err();
        assert_eq!(e, duplicate("schema", "fx_widgets", "widgets", "gadgets"));

        // a module cannot re-register a platform kind
        let mut other = gadgets();
        other.link_kinds = &PLATFORM_LINK_KINDS[..1];
        let e = two_with(widgets(), other).unwrap_err();
        assert_eq!(e, duplicate("link kind", "mentions", "graph", "gadgets"));

        // nor take the graph schema
        let mut other = gadgets();
        other.schema = SCHEMA;
        let e = two_with(widgets(), other).unwrap_err();
        assert_eq!(e, duplicate("schema", "graph", "graph", "gadgets"));
    }

    fn two_with(a: ModuleGraph, b: ModuleGraph) -> Result<GraphRegistry, RegistryError> {
        GraphRegistry::builder().module(a).module(b).build()
    }

    #[test]
    fn a_spec_must_name_its_modules_module() {
        let mut m = widgets();
        m.module = "gizmos";
        let e = GraphRegistry::builder().module(m).build().unwrap_err();
        assert!(matches!(e, RegistryError::ModuleMismatch { .. }), "{e}");
        assert!(e.to_string().contains("widgets") && e.to_string().contains("gizmos"));
    }

    #[test]
    fn bad_names_are_rejected() {
        const BAD_CHILD: PrefixSpec = PrefixSpec {
            children: &[ChildSpec {
                kind: "Part",
                route: "/w/{key}/{number}",
            }],
            ..WG
        };
        const LONG_CHILD: PrefixSpec = PrefixSpec {
            children: &[ChildSpec {
                kind: "abcdefghijklmnopqrstuvwxyzabcdefg",
                route: "/w/{key}/{number}",
            }],
            ..WG
        };
        const UNDERSCORE_CHILD: PrefixSpec = PrefixSpec {
            children: &[ChildSpec {
                kind: "a_b",
                route: "/w/{key}/{number}",
            }],
            ..WG
        };
        for bad in [BAD_CHILD, LONG_CHILD, UNDERSCORE_CHILD] {
            let mut m = widgets();
            let prefixes: &'static [PrefixSpec] = Box::leak(Box::new([bad]));
            m.prefixes = prefixes;
            let e = GraphRegistry::builder().module(m).build().unwrap_err();
            assert!(
                matches!(
                    e,
                    RegistryError::BadName {
                        what: "child kind",
                        ..
                    }
                ),
                "{e}"
            );
        }
        let mut m = gadgets();
        m.namespaces = &[NamespaceSpec {
            namespace: "G-X",
            ..GX
        }];
        assert!(matches!(
            GraphRegistry::builder().module(m).build().unwrap_err(),
            RegistryError::BadName {
                what: "namespace",
                ..
            }
        ));
        let mut m = widgets();
        m.link_kinds = &[LinkKindSpec {
            kind: "Fx-Blocks",
            allowed_from: None,
            allowed_to: None,
            ..BLOCKS
        }];
        assert!(matches!(
            GraphRegistry::builder().module(m).build().unwrap_err(),
            RegistryError::BadName {
                what: "link kind",
                ..
            }
        ));
    }

    #[test]
    fn a_repeated_child_kind_is_rejected() {
        const TWICE: PrefixSpec = PrefixSpec {
            children: &[PART, PART],
            ..WG
        };
        let mut m = widgets();
        m.prefixes = &[TWICE];
        let e = GraphRegistry::builder().module(m).build().unwrap_err();
        assert!(matches!(e, RegistryError::DuplicateChild { .. }), "{e}");
    }

    #[test]
    fn unknown_prefixes_in_allowed_lists_are_rejected() {
        for (from, to) in [
            (Some(&["ZZ"][..]), None),
            (None, Some(&["WG", "ZZ"][..])),
            (Some(&["wg"][..]), None),
        ] {
            let mut m = widgets();
            m.link_kinds = Box::leak(Box::new([LinkKindSpec {
                allowed_from: from,
                allowed_to: to,
                ..BLOCKS
            }]));
            let e = GraphRegistry::builder().module(m).build().unwrap_err();
            assert!(matches!(e, RegistryError::UnknownPrefix { .. }), "{e}");
        }
        // a list may name another module's prefix
        assert!(two().build().is_ok());
        let mut m = widgets();
        m.link_kinds = &[BLOCKS];
        assert!(matches!(
            GraphRegistry::builder().module(m).build().unwrap_err(),
            RegistryError::UnknownPrefix { prefix, .. } if prefix == "GD"
        ));
    }

    #[test]
    fn routes_need_their_placeholders() {
        const NO_KEY: PrefixSpec = PrefixSpec {
            route: "/widgets",
            ..WG
        };
        const CHILD_NO_NUMBER: PrefixSpec = PrefixSpec {
            children: &[ChildSpec {
                kind: "part",
                route: "/widgets/{key}/parts",
            }],
            ..WG
        };
        const CHILD_NO_KEY: PrefixSpec = PrefixSpec {
            children: &[ChildSpec {
                kind: "part",
                route: "/parts/{number}",
            }],
            ..WG
        };
        for bad in [NO_KEY, CHILD_NO_NUMBER, CHILD_NO_KEY] {
            let mut m = widgets();
            m.prefixes = Box::leak(Box::new([bad]));
            m.link_kinds = &[];
            let e = GraphRegistry::builder().module(m).build().unwrap_err();
            assert!(matches!(e, RegistryError::BadRoute { .. }), "{e}");
        }
        let mut m = gadgets();
        m.namespaces = &[NamespaceSpec {
            route: "/accounts",
            ..GX
        }];
        let e = GraphRegistry::builder().module(m).build().unwrap_err();
        assert!(matches!(e, RegistryError::BadRoute { .. }), "{e}");
    }

    #[test]
    fn autodetect_reflects_the_specs() {
        let r = two().build().unwrap();
        assert!(r.autodetect(Prefix::new("WG")));
        assert!(!r.autodetect(Prefix::new("GD")));
        assert!(!r.autodetect(Prefix::new("ZZ")));

        let others = [Prefix::new("ZZ"), Prefix::new("GD")];
        r.set_foreign(others.into_iter().collect());
        assert!(r.autodetect(Prefix::new("ZZ")));
        assert!(!r.autodetect(Prefix::new("GD")), "its own rule counts");
        r.set_foreign(BTreeSet::new());
        assert!(!r.autodetect(Prefix::new("ZZ")));
    }

    #[test]
    fn plugins_come_and_go_and_take_nothing_that_belongs_to_others() {
        const CNT: PrefixSpec = PrefixSpec {
            prefix: Prefix::new("CNT"),
            module: "counters",
            entity_type: "counter",
            children: &[],
            autodetect: true,
            route: "/counters/{key}",
            previous_owner: None,
        };
        const NEXT: LinkKindSpec = LinkKindSpec {
            kind: "counters_next",
            label: "next",
            inverse_label: "previous",
            symmetric: false,
            allowed_from: None,
            allowed_to: None,
        };
        fn plugin(
            name: &'static str,
            prefixes: &'static [PrefixSpec],
            link_kinds: &'static [LinkKindSpec],
        ) -> &'static ModuleGraph {
            Box::leak(Box::new(ModuleGraph {
                schema: Schema::new(name),
                module: name,
                prefixes,
                namespaces: &[],
                link_kinds,
            }))
        }
        const STOLEN: PrefixSpec = PrefixSpec {
            module: "thief",
            ..WG
        };
        const STOLEN_KIND: LinkKindSpec = LinkKindSpec {
            kind: "fx_blocks",
            ..NEXT
        };
        let r = two().build().unwrap();
        let counters = plugin("counters", &[CNT], &[NEXT]);
        let problems = r.set_plugins(&[
            plugin("thief", &[STOLEN], &[]),
            counters,
            plugin("robber", &[], &[STOLEN_KIND]),
            // The schema of a module of this build, and what the plugin before has already.
            plugin("fx_widgets", &[], &[]),
            plugin("copycat", &[], &[NEXT]),
        ]);
        assert_eq!(problems.len(), 4, "{problems:?}");
        assert_eq!(r.plugins(), [counters]);
        assert_eq!(r.prefix(&CNT.prefix), Some(&CNT));
        assert!(r.autodetect(CNT.prefix));
        assert_eq!(r.link_kind("counters_next"), Some(&NEXT));
        assert_eq!(
            r.owner_of(Subject::Prefix(CNT.prefix)),
            Some(&Schema::new("counters"))
        );
        assert_eq!(
            r.owner_of(Subject::Prefix(WG.prefix)),
            Some(&Schema::new("fx_widgets"))
        );
        // What the server writes into the database at its start stays its own.
        assert!(r.prefixes().all(|(p, _)| p.prefix != CNT.prefix));

        assert!(r.set_plugins(&[]).is_empty());
        assert_eq!(r.prefix(&CNT.prefix), None);
        assert_eq!(r.owner_of(Subject::LinkKind("counters_next")), None);
    }

    #[test]
    fn plugins_link_to_each_others_records_in_any_order() {
        fn plugin(
            name: &'static str,
            prefix: &'static str,
            kind: &'static str,
            to: &'static [&'static str],
        ) -> &'static ModuleGraph {
            Box::leak(Box::new(ModuleGraph {
                schema: Schema::new(name),
                module: name,
                prefixes: Box::leak(Box::new([PrefixSpec {
                    prefix: Prefix::new(prefix),
                    module: name,
                    entity_type: "thing",
                    children: &[],
                    autodetect: true,
                    route: "/things/{key}",
                    previous_owner: None,
                }])),
                namespaces: &[],
                link_kinds: Box::leak(Box::new([LinkKindSpec {
                    kind,
                    label: "next",
                    inverse_label: "previous",
                    symmetric: false,
                    allowed_from: None,
                    allowed_to: Some(to),
                }])),
            }))
        }
        let alpha = plugin("alpha", "AL", "alpha_next", &["ZE"]);
        let zeta = plugin("zeta", "ZE", "zeta_next", &["AL", "WG"]);
        let r = two().build().unwrap();
        for both in [[alpha, zeta], [zeta, alpha]] {
            assert!(r.set_plugins(&both).is_empty());
            assert_eq!(r.plugins(), both);
            assert!(r.link_kind("alpha_next").is_some() && r.link_kind("zeta_next").is_some());
        }
        // One that names a prefix nobody has falls out, and with it the one that names its prefix.
        let lost = plugin("lost", "LO", "lost_next", &["QQ"]);
        let with = plugin("with", "WI", "with_next", &["LO"]);
        for all in [[alpha, lost, with, zeta], [with, zeta, lost, alpha]] {
            assert_eq!(r.set_plugins(&all).len(), 2);
            let mut names: Vec<&str> = r.plugins().iter().map(|m| m.module).collect();
            names.sort_unstable();
            assert_eq!(names, ["alpha", "zeta"]);
        }
    }

    #[test]
    fn owner_of_returns_the_schema() {
        let r = two().build().unwrap();
        assert_eq!(
            r.owner_of(Subject::Prefix(Prefix::new("WG"))),
            Some(&Schema::new("fx_widgets"))
        );
        assert_eq!(
            r.owner_of(Subject::Prefix(Prefix::new("GD"))),
            Some(&Schema::new("fx_gadgets"))
        );
        assert_eq!(
            r.owner_of(Subject::Namespace("gx")),
            Some(&Schema::new("fx_gadgets"))
        );
        assert_eq!(
            r.owner_of(Subject::LinkKind("fx_blocks")),
            Some(&Schema::new("fx_widgets"))
        );
        assert_eq!(r.owner_of(Subject::Namespace("nope")), None);
        assert_eq!(r.owner_of(Subject::Prefix(Prefix::new("ZZ"))), None);
    }
}

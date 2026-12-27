//! The set of search providers (plan D7): which module indexes which prefix, kind and event.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::{Arc, OnceLock};

use wrapt_core::refs::Ref;
use wrapt_db::Db;
use wrapt_graph::Graph;
use wrapt_search_api::SearchProvider;

use crate::indexer::{IndexGate, Indexer};

/// Two providers claim the same prefix or kind.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("modules `{first}` and `{second}` both register search {what} `{value}`")]
pub struct ProvidersError {
    /// `prefix` or `kind`.
    pub what: &'static str,
    /// The contested value.
    pub value: String,
    /// The module that registered it first.
    pub first: &'static str,
    /// The module that registered it second.
    pub second: &'static str,
}

#[derive(Default)]
struct Inner {
    providers: Vec<Arc<dyn SearchProvider>>,
    by_prefix: BTreeMap<&'static str, usize>,
    by_kind: BTreeMap<&'static str, usize>,
    triggers: BTreeMap<&'static str, Vec<usize>>,
    gate: Arc<IndexGate>,
}

/// A cheap-to-clone set of providers, validated at build time.
#[derive(Clone, Default)]
pub struct Providers {
    inner: Arc<Inner>,
    graph: Arc<OnceLock<Graph>>,
}

impl fmt::Debug for Providers {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Providers")
            .field(
                "modules",
                &self
                    .inner
                    .providers
                    .iter()
                    .map(|p| p.module())
                    .collect::<Vec<_>>(),
            )
            .field("kinds", &self.inner.by_kind.keys().collect::<Vec<_>>())
            .finish()
    }
}

impl Providers {
    /// Builds the set.
    ///
    /// # Errors
    /// [`ProvidersError`] naming both modules when two providers claim one prefix or kind.
    pub fn new(providers: Vec<Arc<dyn SearchProvider>>) -> Result<Self, ProvidersError> {
        let mut inner = Inner::default();
        for (index, provider) in providers.iter().enumerate() {
            for prefix in provider.prefixes() {
                claim(
                    &mut inner.by_prefix,
                    &providers,
                    "prefix",
                    prefix,
                    index,
                    provider.as_ref(),
                )?;
            }
            for kind in provider.kinds() {
                claim(
                    &mut inner.by_kind,
                    &providers,
                    "kind",
                    kind,
                    index,
                    provider.as_ref(),
                )?;
            }
            for trigger in provider.triggers() {
                let owners = inner.triggers.entry(trigger).or_default();
                if !owners.contains(&index) {
                    owners.push(index);
                }
            }
        }
        inner.providers = providers;
        Ok(Self {
            inner: Arc::new(inner),
            graph: Arc::default(),
        })
    }

    /// Lets the indexers this set builds (in every clone) copy each entity's project from the
    /// graph into its documents (`search.document.project_id`, ADR-0112). The graph is built
    /// after the consumers that hold this set, so it is attached late; without it documents keep
    /// a null project. The first call wins.
    pub fn attach_graph(&self, graph: Graph) {
        let _ = self.graph.set(graph);
    }

    /// The indexer the consumer, the backfill job and the erasure phase share: bounded by the
    /// [`index_gate`](Self::index_gate) and, when the set has a graph, copying projects.
    #[must_use]
    pub fn indexer(&self, db: &Db) -> Indexer {
        let indexer = Indexer::new(db.clone()).with_gate(self.index_gate(db));
        match self.graph.get() {
            Some(graph) => indexer.with_graph(graph.clone()),
            None => indexer,
        }
    }

    /// The gate that bounds how many entities are indexed at once on `db`'s pool; the consumer
    /// and the backfill job share it through this set. See [`IndexGate`].
    #[must_use]
    pub fn index_gate(&self, _db: &Db) -> Arc<IndexGate> {
        self.inner.gate.clone()
    }

    /// No providers.
    #[must_use]
    pub fn empty() -> Self {
        Self::default()
    }

    /// Whether no provider is registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.inner.providers.is_empty()
    }

    /// The providers, in registration order.
    pub fn iter(&self) -> impl Iterator<Item = &Arc<dyn SearchProvider>> {
        self.inner.providers.iter()
    }

    /// The provider that owns reference prefix `prefix` (`WG`).
    #[must_use]
    pub fn by_prefix(&self, prefix: &str) -> Option<&Arc<dyn SearchProvider>> {
        self.inner
            .by_prefix
            .get(prefix)
            .map(|i| &self.inner.providers[*i])
    }

    /// The provider that owns entity type `kind`.
    #[must_use]
    pub fn by_kind(&self, kind: &str) -> Option<&Arc<dyn SearchProvider>> {
        self.inner
            .by_kind
            .get(kind)
            .map(|i| &self.inner.providers[*i])
    }

    /// The provider for the prefix of `reference` (none for external references).
    #[must_use]
    pub fn for_ref(&self, reference: &Ref) -> Option<&Arc<dyn SearchProvider>> {
        match reference {
            Ref::Key(key) => self.by_prefix(key.key.prefix().as_str()),
            Ref::External(_) => None,
        }
    }

    /// Every kind any provider indexes, sorted.
    #[must_use]
    pub fn kinds(&self) -> Vec<&'static str> {
        self.inner.by_kind.keys().copied().collect()
    }

    /// Every event type any provider declared as a trigger, sorted.
    #[must_use]
    pub fn trigger_types(&self) -> Vec<&'static str> {
        self.inner.triggers.keys().copied().collect()
    }

    /// The providers that declared `event_type` as a trigger.
    #[must_use]
    pub fn triggered_by(&self, event_type: &str) -> Vec<&Arc<dyn SearchProvider>> {
        self.inner
            .triggers
            .get(event_type)
            .map(|owners| owners.iter().map(|i| &self.inner.providers[*i]).collect())
            .unwrap_or_default()
    }
}

fn claim(
    map: &mut BTreeMap<&'static str, usize>,
    providers: &[Arc<dyn SearchProvider>],
    what: &'static str,
    value: &'static str,
    index: usize,
    provider: &dyn SearchProvider,
) -> Result<(), ProvidersError> {
    match map.get(value) {
        Some(first) if *first != index => Err(ProvidersError {
            what,
            value: value.to_owned(),
            first: providers[*first].module(),
            second: provider.module(),
        }),
        _ => {
            map.insert(value, index);
            Ok(())
        }
    }
}

/// Sorted, deduplicated union of event types.
pub(crate) fn union(types: impl IntoIterator<Item = &'static str>) -> Vec<&'static str> {
    types
        .into_iter()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

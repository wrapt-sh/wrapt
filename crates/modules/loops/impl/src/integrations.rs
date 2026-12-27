//! The integrations a loop can declare (`reads.integrations`, template `requires.integrations`).
//!
//! `github` is a core integration; every other provider is registered by whoever offers it (the
//! composition root registers the connector providers and those of installed plugins, row
//! P11), so no vendor is named here. Registration is idempotent and keyed by owner.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{PoisonError, RwLock};

/// The core integrations, known without registration.
const CORE: &[&str] = &["github"];

static REGISTERED: RwLock<BTreeMap<String, Vec<String>>> = RwLock::new(BTreeMap::new());

/// Registers the providers `owner` offers, replacing its earlier list (an empty list removes it).
pub(crate) fn register(owner: &str, providers: &[String]) {
    let mut map = REGISTERED.write().unwrap_or_else(PoisonError::into_inner);
    if providers.is_empty() {
        map.remove(owner);
    } else {
        map.insert(owner.to_owned(), providers.to_vec());
    }
}

/// Drops the providers `owner` registered.
pub(crate) fn unregister(owner: &str) {
    REGISTERED
        .write()
        .unwrap_or_else(PoisonError::into_inner)
        .remove(owner);
}

fn registered() -> BTreeSet<String> {
    REGISTERED
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .values()
        .flatten()
        .cloned()
        .collect()
}

/// Whether `name` is an integration a loop may declare.
pub(crate) fn is_known(name: &str) -> bool {
    CORE.contains(&name) || registered().contains(name)
}

/// The known integrations for a message: the registered ones, then the core ones.
pub(crate) fn listing() -> String {
    let mut all: Vec<String> = registered()
        .into_iter()
        .filter(|p| !CORE.contains(&p.as_str()))
        .collect();
    all.extend(CORE.iter().map(|c| (*c).to_owned()));
    all.join(", ")
}

/// A provider id as a name in a sentence (`acme` -> `Acme`).
pub(crate) fn display(provider: &str) -> String {
    let mut chars = provider.chars();
    chars
        .next()
        .map(|c| c.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

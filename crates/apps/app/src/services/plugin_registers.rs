//! What installed plugins add to the registers of the server: their records and links, the lists
//! that browsers watch, their kinds of proposal and their types of Inbox item.
//!
//! Every process of the server sets them from the offers it reads, so one that did not install
//! the plugin knows them too. A plugin that is off or removed keeps its entries: its records are
//! still there, and a text that names one still leads to it. They go with the purge.

use std::sync::{Mutex, PoisonError};

use wrapt_core::refs::Prefix;
use wrapt_db::Schema;
use wrapt_graph::{ChildSpec, Graph, GraphRegistry, LinkKindSpec, ModuleGraph, PrefixSpec};
use wrapt_plugin_link::wire::{Describe, LinkKind, Record};
use wrapt_plugins::{Offer, Programs, ShellParts, lasting};
use wrapt_realtime::{CollectionSpec, RealtimeRegistry};
use wrapt_shell::ShellRegistry;

/// What is wrong, without the names the plugin gives its things: they are its own words, and the
/// server's log can leave the server. The installation has checked them, so this is rare.
fn what(problem: &impl std::fmt::Debug) -> String {
    let text = format!("{problem:?}");
    text.chars().take_while(char::is_ascii_alphabetic).collect()
}

/// Sets the records and kinds of link of the installed plugins.
pub(super) fn set_records(registry: &GraphRegistry, offers: &[Offer]) {
    let mut graphs = Vec::with_capacity(offers.len());
    for offer in offers {
        match graph_of(offer) {
            Ok(graph) => graphs.push(graph),
            Err(_) => tracing::error!(plugin = offer.id, "its records are left out"),
        }
    }
    for problem in registry.set_plugins(&graphs) {
        tracing::error!(
            problem = what(&problem),
            "the records of a plugin are left out"
        );
    }
}

/// Sets the lists of the installed plugins that browsers watch.
pub(crate) fn set_collections(registry: &RealtimeRegistry, graph: &Graph, offers: &[Offer]) {
    let specs = offers.iter().flat_map(|offer| &offer.describe.live);
    let specs = specs.filter_map(|live| {
        let prefix = Prefix::try_new(&live.prefix).ok()?;
        Some(CollectionSpec {
            name: live.name.clone(),
            prefix,
            child_kind: live.child.clone(),
        })
    });
    for problem in registry.set_plugins(graph.registry(), specs) {
        tracing::error!(
            problem = what(&problem),
            "a live collection of a plugin is left out"
        );
    }
}

/// Sets the kinds of proposal, the types of Inbox item and the rules for comments of the installed
/// plugins.
pub(super) fn set_shell(registry: &ShellRegistry, programs: &Programs, offers: &[Offer]) {
    let mut plugins = Vec::with_capacity(offers.len());
    for offer in offers {
        match ShellParts::of(programs, offer) {
            Ok(parts) => {
                let mut builder = ShellRegistry::builder();
                for spec in parts.inbox_types {
                    builder = builder.inbox_type(spec);
                }
                for (kind, check) in parts.conditions {
                    builder = builder.condition(kind, check);
                }
                for handler in parts.handlers {
                    builder = builder.apply_handler(handler);
                }
                for (prefix, rule) in parts.comments {
                    builder = builder.comment_policy(prefix, rule);
                }
                plugins.push((parts.module, builder));
            }
            Err(_) => tracing::error!(plugin = offer.id, "its Inbox and review are left out"),
        }
    }
    for problem in registry.set_plugins(plugins) {
        tracing::error!(
            problem = what(&problem),
            "the Inbox and review of a plugin are left out"
        );
    }
}

/// The plugin's part of the graph, as a compiled-in module would register it. The register asks for
/// values that live as long as the server, so each is made once: only an update that changes the
/// records adds another.
fn graph_of(offer: &Offer) -> Result<&'static ModuleGraph, String> {
    static KEPT: Mutex<Vec<Kept>> = Mutex::new(Vec::new());
    let mut kept = KEPT.lock().unwrap_or_else(PoisonError::into_inner);
    let (name, d) = (offer.manifest.namespace(), &offer.describe);
    if let Some(known) = kept
        .iter()
        .find(|k| k.module == name && k.records == d.records && k.link_kinds == d.link_kinds)
    {
        return Ok(known.graph);
    }
    let graph: &'static ModuleGraph = Box::leak(Box::new(new_graph(&name, d)?));
    kept.push(Kept {
        module: name,
        records: d.records.clone(),
        link_kinds: d.link_kinds.clone(),
        graph,
    });
    Ok(graph)
}

/// A graph with what it was made from.
struct Kept {
    module: String,
    records: Vec<Record>,
    link_kinds: Vec<LinkKind>,
    graph: &'static ModuleGraph,
}

fn new_graph(name: &str, describe: &Describe) -> Result<ModuleGraph, String> {
    let schema = Schema::parse(name).map_err(|e| e.to_string())?;
    let module = lasting(name);
    let mut prefixes = Vec::new();
    for record in &describe.records {
        let parts = record.children.iter();
        let children: Vec<ChildSpec> = parts
            .map(|part| ChildSpec {
                kind: lasting(&part.kind),
                route: lasting(&part.route),
            })
            .collect();
        prefixes.push(PrefixSpec {
            prefix: Prefix::try_new(&record.prefix).map_err(|e| e.to_string())?,
            module,
            entity_type: lasting(&record.entity_type),
            children: children.leak(),
            autodetect: record.autodetect,
            route: lasting(&record.route),
            previous_owner: None,
        });
    }
    let links = describe.link_kinds.iter();
    let link_kinds: Vec<LinkKindSpec> = links
        .map(|link| LinkKindSpec {
            kind: lasting(&link.kind),
            label: lasting(&link.label),
            inverse_label: lasting(&link.inverse_label),
            symmetric: link.symmetric,
            allowed_from: link.allowed_from.as_deref().map(prefix_list),
            allowed_to: link.allowed_to.as_deref().map(prefix_list),
        })
        .collect();
    Ok(ModuleGraph {
        schema,
        module,
        prefixes: prefixes.leak(),
        namespaces: &[],
        link_kinds: link_kinds.leak(),
    })
}

fn prefix_list(names: &[String]) -> &'static [&'static str] {
    let names: Vec<&'static str> = names.iter().map(|n| lasting(n)).collect();
    names.leak()
}

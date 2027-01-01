//! Our own plugins that are not in this build ([`crate::plugins_gen`], `ABSENT`): the server is
//! built without the feature `bundled-plugins` and is the core alone.
//!
//! Such a plugin is treated like one that is there and not enabled: the plugin gate answers that
//! its module is off, so Threads, Loops and the shell leave it out, and its REST paths and agent
//! tools say `plugin_unavailable`. A package of the plugin from a marketplace may take its place;
//! from then on the plugin is one like every other. In the build with every plugin the table is
//! empty and nothing here does anything.

use axum::Router;
use axum::extract::Request;
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use wrapt_core::ErrorCode;
use wrapt_events::EventFilter;
use wrapt_http::ApiError;

use crate::plugin_gate::{PluginGate, UNAVAILABLE, public_flags};
use crate::plugins_gen::ABSENT;

/// A plugin that is not in this build.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Absent {
    /// The plugin id.
    pub(crate) id: &'static str,
    /// The name people know it by.
    pub(crate) name: &'static str,
    /// Its module namespace: the first part of its agent tools' names.
    pub(crate) module: &'static str,
    /// The REST paths it owns, each with everything under it and its `:action`s.
    pub(crate) rest: &'static [&'static str],
}

impl Absent {
    /// What a person or an agent that asks for it reads.
    fn message(&self) -> String {
        format!("The plugin {} is not installed on this server", self.name)
    }
}

/// `(module namespace, plugin id)` of the absent plugins.
pub(crate) fn owners() -> impl Iterator<Item = (String, String)> {
    ABSENT
        .iter()
        .map(|plugin| (plugin.module.to_owned(), plugin.id.to_owned()))
}

/// Whether `name` (an event type, a tool) is in the namespace of `plugin`.
fn owned(plugin: &Absent, name: &str) -> bool {
    name.strip_prefix(plugin.module)
        .is_some_and(|rest| rest.starts_with(['.', '_']))
}

/// Takes the absent plugins' event types out of a consumer's filter: nobody emits them here, and
/// the event registry refuses a type that nobody registered. `false` when nothing is left to
/// listen to.
pub(crate) fn without_their_events(filter: &mut EventFilter) -> bool {
    let EventFilter::Types(types) = filter else {
        return true;
    };
    let had = types.len();
    types.retain(|event| !ABSENT.iter().any(|plugin| owned(plugin, event)));
    types.len() == had || !types.is_empty()
}

/// Whether the module `name` belongs to an absent plugin.
pub(crate) fn is_module(name: &str) -> bool {
    ABSENT.iter().any(|plugin| plugin.module == name)
}

/// The ids of the absent plugins.
pub(crate) fn ids() -> impl Iterator<Item = String> {
    ABSENT.iter().map(|plugin| plugin.id.to_owned())
}

/// The module namespaces of the absent plugins without the ones whose package is installed.
pub(crate) fn modules_without(installed: &[&str]) -> Vec<String> {
    ABSENT
        .iter()
        .filter(|plugin| !installed.contains(&plugin.id))
        .map(|plugin| plugin.module.to_owned())
        .collect()
}

/// The REST paths of the absent plugins, each with the plugin's id.
pub(crate) fn paths() -> impl Iterator<Item = (&'static str, &'static str)> {
    ABSENT
        .iter()
        .flat_map(|plugin| plugin.rest.iter().map(|path| (plugin.id, *path)))
}

/// Why the agent tool `name` (`tasks.create`, or its wire form `tasks_create`) cannot be called:
/// the plugin it belongs to is not on this server. `None` for every other name.
pub(crate) fn tool(name: &str, gate: &PluginGate) -> Option<String> {
    ABSENT
        .iter()
        .find(|plugin| owned(plugin, name))
        .filter(|plugin| !gate.is_installed(plugin.id))
        .map(Absent::message)
}

/// The routes of the absent plugins' paths. A plugin that is installed as a program answers
/// itself; for the others: 404 `plugin_unavailable`, with the plugin's name,
/// instead of the 404 of a path nobody knows. They are not in the OpenAPI document.
pub(crate) fn router(plugins: &wrapt_plugins::Plugins) -> Router {
    ABSENT.iter().fold(Router::new(), |router, plugin| {
        plugin.rest.iter().fold(router, |router, path| {
            let plugins = plugins.clone();
            let answer = any(move |request: Request| async move {
                let path = request.uri().path().to_owned();
                match crate::http::plugins::forward(&plugins, request).await {
                    Some(response) => response,
                    None => unavailable(plugin, &path),
                }
            });
            router
                .route(path, answer.clone())
                .route(&format!("{path}:{{action}}"), answer.clone())
                .route(&format!("{path}/{{*rest}}"), answer)
        })
    })
}

fn unavailable(plugin: &Absent, path: &str) -> Response {
    let mut response = ApiError::from_code(ErrorCode::NotFound)
        .with_detail(plugin.message())
        .with_extension("module_code", UNAVAILABLE)
        .into_response();
    public_flags(path, &mut response);
    response
}

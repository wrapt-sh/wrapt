//! What the composed application registers, as plain names, for the first-party plugin
//! manifests (ADR-0115 section 4). Read-only: it reports what the registrations say and changes
//! nothing.

use wrapt_events::EventFilter;

use crate::BuildError;
use crate::wiring::App;

/// The `events_consume` entry for a consumer of every event.
pub const ALL_EVENTS: &str = "*";

/// Everything the composed app registered that a manifest lists, with its registering module
/// where the registry records one.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AppRegistrations {
    /// MCP tools: `(name, toolset id)`.
    pub tools: Vec<(String, String)>,
    /// Scopes each MCP tool requires: `(name, scopes)`.
    pub tool_scopes: Vec<(String, Vec<String>)>,
    /// Data classes each MCP tool may return or requires through a `dc:` scope: `(name, classes)`.
    pub tool_data_classes: Vec<(String, Vec<String>)>,
    /// What each MCP tool tells an agent about itself: `(name, its description and schemas)`.
    pub tool_texts: Vec<(String, String)>,
    /// Event types: `(type, module)`.
    pub events: Vec<(String, String)>,
    /// Consumers: `(name, event types received)`; a module filter is expanded to the module's
    /// registered types, and a consumer of every event lists [`ALL_EVENTS`],
    /// which its manifest must declare.
    pub consumers: Vec<(String, Vec<String>)>,
    /// Runtime setting keys.
    pub settings: Vec<String>,
    /// Job kinds.
    pub jobs: Vec<String>,
    /// Proposal kinds with an apply handler.
    pub review_kinds: Vec<String>,
    /// Search provider modules.
    pub search_modules: Vec<String>,
    /// Entity key prefixes: `(prefix, graph module)`.
    pub key_prefixes: Vec<(String, String)>,
}

impl App {
    fn tool_lists<I: Iterator<Item = String>>(
        &self,
        f: impl Fn(&wrapt_mcp::RegisteredTool) -> I,
    ) -> Vec<(String, Vec<String>)> {
        self.mcp_registry
            .as_ref()
            .map(|r| {
                r.tools()
                    .iter()
                    .map(|t| (t.spec().name.to_owned(), f(t).collect()))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// What this app registered, for the plugin manifest checks.
    #[must_use]
    pub fn registrations(&self) -> AppRegistrations {
        let catalog = self.platform.events.catalog();
        let tools = self
            .mcp_registry
            .as_ref()
            .map(|r| {
                r.tools()
                    .iter()
                    .map(|t| (t.spec().name.to_owned(), t.spec().toolset.id().to_owned()))
                    .collect()
            })
            .unwrap_or_default();
        let tool_scopes = self.tool_lists(|t| t.spec().scopes.iter().map(|s| (*s).to_owned()));
        // A tool's classes are the ones it names and the ones its `dc:` scopes require (the
        // registry treats both the same).
        let tool_data_classes = self.tool_lists(|t| {
            t.spec().data_classes.iter().map(ToString::to_string).chain(
                t.spec()
                    .scopes
                    .iter()
                    .filter_map(|s| s.strip_prefix("dc:").map(str::to_owned)),
            )
        });
        let tool_texts = self
            .tool_lists(|t| {
                [
                    t.spec().description.to_owned(),
                    serde_json::Value::Object(t.input_schema().clone()).to_string(),
                    serde_json::Value::Object(t.output_schema().clone()).to_string(),
                ]
                .into_iter()
            })
            .into_iter()
            .map(|(name, texts)| (name, texts.join("\n")))
            .collect();
        let consumers = self
            .consumer_filters
            .iter()
            .map(|(name, filter)| {
                let types = match filter {
                    EventFilter::All => vec![ALL_EVENTS.to_owned()],
                    EventFilter::Types(types) => types.iter().map(|t| (*t).to_owned()).collect(),
                    EventFilter::Modules(modules) => catalog
                        .iter()
                        .filter(|i| modules.contains(&i.module))
                        .map(|i| i.event_type.to_string())
                        .collect(),
                };
                ((*name).to_owned(), types)
            })
            .collect();
        AppRegistrations {
            tools,
            tool_scopes,
            tool_data_classes,
            tool_texts,
            events: catalog
                .iter()
                .map(|i| (i.event_type.to_string(), i.module.to_owned()))
                .collect(),
            consumers,
            settings: self
                .platform
                .settings
                .registry()
                .iter()
                .map(|s| s.key().to_owned())
                .collect(),
            jobs: self
                .jobs
                .kinds()
                .iter()
                .map(|k| k.kind.to_owned())
                .collect(),
            review_kinds: self.review_kinds.iter().map(|k| (*k).to_owned()).collect(),
            search_modules: self
                .platform
                .search_providers
                .iter()
                .map(|p| p.module().to_owned())
                .collect(),
            key_prefixes: self
                .platform
                .graph
                .registry()
                .prefixes()
                .map(|(p, m)| (p.prefix.to_string(), m.module.to_owned()))
                .collect(),
        }
    }
}

/// The registrations of an app composed from code alone, like
/// [`static_catalog`](crate::events::static_catalog): no database, environment or network.
///
/// # Errors
/// [`BuildError`] when the app cannot be composed.
pub async fn static_registrations() -> Result<AppRegistrations, BuildError> {
    Ok(crate::wiring::static_app().await?.registrations())
}

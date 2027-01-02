//! What a plugin registers.

use std::sync::Arc;

use axum::body::Bytes;
use wrapt_core::remote::Unserved;
use wrapt_core::time::Clock;
use wrapt_db::{Db, Schema};
use wrapt_events::{ConsumerSpec, Events, ModuleEvents};
use wrapt_files_api::AttachmentPolicy;
use wrapt_graph::{Graph, ModuleGraph, RegistrySource};
use wrapt_http::ApiRouter;
use wrapt_jobs::{JobHandler, JobSpec, LateJobs, QueueSpec, StaticSchedule};
use wrapt_mcp_api::ToolSpec;
use wrapt_plugin_link::wire::Purged;
use wrapt_privacy_api::PrivacyEntry;
use wrapt_realtime::CollectionSpec;
use wrapt_search_api::SearchProvider;
use wrapt_settings::{SettingSpec, Settings};
use wrapt_shell_api::{ApplyHandler, CommentPolicy, ConditionCheck, InboxDescriber, InboxTypeSpec};

use crate::core::Core;
use crate::inbox::Describers;
use crate::websocket::{SignIn, WebSockets};

/// What a plugin's code gets to work with, like the platform handles of a module in the server.
#[derive(Clone)]
pub struct Host {
    /// The database, with the plugin's own login.
    pub db: Db,
    /// The plugin's schema.
    pub schema: Schema,
    /// The clock.
    pub clock: Arc<dyn Clock>,
    /// The plugin's event types: publish with [`Events::emit`] in the transaction of the change.
    pub events: Events,
    /// The records and links all of Wrapt shares: a record gets its key here.
    pub graph: Graph,
    /// The job queue: enqueue in the transaction of the change. Bound once every kind is
    /// registered, so keep the handle and call `get` when the work happens.
    pub jobs: LateJobs,
    /// The settings: the plugin's own and those of others that its manifest lists. Wrapt delivers
    /// the values before the plugin begins its work and whenever one changes. Reading a key that
    /// was not registered ends the request.
    pub settings: Settings,
    /// What Wrapt answers.
    pub core: Core,
    /// Who is at the other end of an open WebSocket.
    pub sign_in: SignIn,
    /// The address people open, such as `https://wrapt.example`.
    pub origin: String,
}

impl std::fmt::Debug for Host {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Host")
            .field("schema", &self.schema)
            .field("origin", &self.origin)
            .finish_non_exhaustive()
    }
}

/// What a purge does besides deleting the plugin's schema, which Wrapt does itself. Each call does
/// one part within a few seconds; Wrapt calls again while the answer is [`Purged::More`].
pub type PurgeHandler = Arc<
    dyn Fn(wrapt_core::Ctx) -> futures_util::future::BoxFuture<'static, Result<Purged, String>>
        + Send
        + Sync,
>;

/// What a plugin restores when it begins to work: see [`PluginBuilder::on_enable_with`].
pub type EnableStep = Arc<
    dyn Fn(wrapt_core::Ctx) -> futures_util::future::BoxFuture<'static, Result<(), String>>
        + Send
        + Sync,
>;

/// Answers the calls of a contract: the caller, the method and its arguments as they came. The
/// function that `#[wrapt_core::contract(remote = "…")]` writes does the work, `serve_<trait>`.
pub type ContractHandler = Arc<
    dyn Fn(
            wrapt_core::Ctx,
            String,
            Bytes,
        ) -> futures_util::future::BoxFuture<'static, Result<Vec<u8>, Unserved>>
        + Send
        + Sync,
>;

/// A contract the plugin answers.
#[derive(Debug, Clone, Copy)]
pub struct Provided {
    /// Its name.
    pub name: &'static str,
    /// Its major version.
    pub version: u32,
    /// The methods others may call and that change nothing.
    pub reads: &'static [&'static str],
    /// The methods others may call and that write.
    pub writes: &'static [&'static str],
}

/// The check of a type of Inbox item with a condition.
type Condition = (&'static str, Arc<dyn ConditionCheck>);

pub(crate) type Factory<T> = Box<dyn FnOnce(&Host) -> T>;

/// The key prefixes of the records, and the rule for them.
type CommentRule = (&'static [&'static str], Factory<Arc<dyn CommentPolicy>>);

/// Collects what a plugin registers. The calls are the ones a module of the server has.
#[derive(Default)]
pub struct PluginBuilder {
    pub(crate) routes: Vec<Factory<ApiRouter>>,
    pub(crate) websocket: Option<(&'static str, Factory<WebSockets>)>,
    pub(crate) tools: Vec<Factory<ToolSpec>>,
    pub(crate) reviewed_tools: Vec<Factory<ToolSpec>>,
    pub(crate) apply_handlers: Vec<Factory<Vec<Arc<dyn ApplyHandler>>>>,
    pub(crate) inbox_types: Vec<InboxTypeSpec>,
    pub(crate) inbox_describers: Describers,
    pub(crate) conditions: Vec<Factory<Vec<Condition>>>,
    pub(crate) comments: Option<CommentRule>,
    pub(crate) enable: Option<Factory<EnableStep>>,
    pub(crate) contracts: Vec<(Provided, Factory<ContractHandler>)>,
    pub(crate) search: Option<Factory<Arc<dyn SearchProvider>>>,
    pub(crate) files: Option<Factory<Arc<dyn AttachmentPolicy>>>,
    pub(crate) records: Option<Factory<Arc<dyn RegistrySource>>>,
    pub(crate) queues: Vec<QueueSpec>,
    pub(crate) jobs: Vec<Factory<(JobSpec, Arc<dyn JobHandler>)>>,
    pub(crate) schedules: Vec<StaticSchedule>,
    pub(crate) events: Vec<ModuleEvents>,
    pub(crate) reads: Vec<(&'static str, u16)>,
    pub(crate) graph: Vec<ModuleGraph>,
    pub(crate) consumers: Vec<Factory<ConsumerSpec>>,
    pub(crate) privacy: Option<Factory<PrivacyEntry>>,
    pub(crate) purge: Option<Factory<PurgeHandler>>,
    pub(crate) settings: Vec<SettingSpec>,
    pub(crate) uses_settings: Vec<SettingSpec>,
    pub(crate) collections: Vec<CollectionSpec>,
}

impl std::fmt::Debug for PluginBuilder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PluginBuilder").finish_non_exhaustive()
    }
}

impl PluginBuilder {
    /// Registers public routes. Their paths carry the `/api/v1` prefix and lie below the paths in
    /// the manifest (`process.paths`).
    pub fn routes_with(&mut self, factory: impl FnOnce(&Host) -> ApiRouter + 'static) -> &mut Self {
        self.routes.push(Box::new(factory));
        self
    }

    /// Registers the WebSocket at `path`, which the manifest lists (`process.websockets`). Wrapt lets
    /// people in who are signed in and come from one of its own pages, and passes everything on
    /// unread. What a person may see and do there is the plugin's to decide, and to decide again:
    /// [`Host::sign_in`] says who is there now. The plugin also limits the size of a message and
    /// pings the browser at least every minute; Wrapt ends a connection that is silent for two.
    ///
    /// The sockets close when the plugin is paused or switched off, so a browser connects again by
    /// itself, and whatever it was told is saved must be saved.
    pub fn websocket_with(
        &mut self,
        path: &'static str,
        factory: impl FnOnce(&Host) -> WebSockets + 'static,
    ) -> &mut Self {
        self.websocket = Some((path, Box::new(factory)));
        self
    }

    /// Registers an agent tool. Its name is listed in the manifest (`permissions.mcp_tools`),
    /// which also says whether it writes.
    pub fn mcp_tool_with(
        &mut self,
        factory: impl FnOnce(&Host) -> ToolSpec + 'static,
    ) -> &mut Self {
        self.tools.push(Box::new(factory));
        self
    }

    /// Registers an agent tool that writes and files a proposal by itself when the changes of the
    /// agent need a review. Wrapt refuses such an agent every other tool that writes. The manifest
    /// also lists the kinds of proposal (`permissions.review_handlers`).
    pub fn reviewed_tool_with(
        &mut self,
        factory: impl FnOnce(&Host) -> ToolSpec + 'static,
    ) -> &mut Self {
        self.reviewed_tools.push(Box::new(factory));
        self
    }

    /// Registers the handlers of the plugin's kinds of proposal. Their names are in the manifest
    /// (`permissions.review_handlers`). Wrapt keeps the proposals and asks a person or a policy;
    /// the handler makes the change.
    pub fn apply_handlers_with(
        &mut self,
        factory: impl FnOnce(&Host) -> Vec<Arc<dyn ApplyHandler>> + 'static,
    ) -> &mut Self {
        self.apply_handlers.push(Box::new(factory));
        self
    }

    /// Registers a type of Inbox item. The plugin raises items of its own types only.
    pub fn inbox_type(&mut self, spec: InboxTypeSpec) -> &mut Self {
        self.inbox_types.push(spec);
        self
    }

    /// Registers who says what an event means for people's Inboxes. The plugin reads the event with
    /// a cursor of its own and hands the items to Wrapt; an event of others is also in the manifest
    /// (`permissions.events_consume`). Wrapt leaves out whoever may not see the record. Items also
    /// end by an event: see `resolve_on` of the type.
    pub fn inbox_describer(
        &mut self,
        event_type: &'static str,
        describer: Arc<dyn InboxDescriber>,
    ) -> &mut Self {
        self.inbox_describers.push((event_type, describer));
        self
    }

    /// Registers the checks of the types with a condition, one for each. Wrapt asks when a
    /// person's snooze of an item ends.
    pub fn conditions_with(
        &mut self,
        factory: impl FnOnce(&Host) -> Vec<(&'static str, Arc<dyn ConditionCheck>)> + 'static,
    ) -> &mut Self {
        self.conditions.push(Box::new(factory));
        self
    }

    /// Registers who may comment on records with the key prefixes `prefixes`, and who should hear of
    /// a new comment: the event `comments.comment.created` names them in `subject_recipient_ids`,
    /// and an [`inbox_describer`](Self::inbox_describer) makes the items. Wrapt asks after its own
    /// check, whether the person may read the record, and waits two seconds; without an answer
    /// nobody can comment. Without this rule everybody can who reads the record.
    pub fn comment_policy_with(
        &mut self,
        prefixes: &'static [&'static str],
        factory: impl FnOnce(&Host) -> Arc<dyn CommentPolicy> + 'static,
    ) -> &mut Self {
        self.comments = Some((prefixes, Box::new(factory)));
        self
    }

    /// Registers what the plugin restores when it is switched on, such as records it always has.
    /// It runs before the first request, job and event of every start that is not for care only, so
    /// it must be quick and change nothing when nothing is missing. When it fails the plugin works
    /// all the same.
    pub fn on_enable_with(
        &mut self,
        factory: impl FnOnce(&Host) -> EnableStep + 'static,
    ) -> &mut Self {
        self.enable = Some(Box::new(factory));
        self
    }

    /// Registers a contract that Wrapt and, through it, other plugins call. It is in the manifest
    /// with its version (`provides.contracts`), under the plugin's own name. Only the methods in
    /// `provided` can be called. The caller is whoever Wrapt says: a method that is for Wrapt
    /// alone checks that itself.
    pub fn contract_with(
        &mut self,
        provided: Provided,
        factory: impl FnOnce(&Host) -> ContractHandler + 'static,
    ) -> &mut Self {
        self.contracts.push((provided, Box::new(factory)));
        self
    }

    /// Registers what the search finds: the documents of the plugin's records. Wrapt keeps the
    /// index and filters by who may see what. The events the provider names as triggers are read
    /// here and put the changed records into the queue of the index; types of others must be in
    /// the manifest (`permissions.events_consume`).
    pub fn search_provider_with(
        &mut self,
        factory: impl FnOnce(&Host) -> Arc<dyn SearchProvider> + 'static,
    ) -> &mut Self {
        self.search = Some(Box::new(factory));
        self
    }

    /// Registers who may use the files of the plugin's records, after Wrapt's own check. Without
    /// it the records take no files. Wrapt waits two seconds for an answer and holds off a purge
    /// meanwhile, so the policy only reads the plugin's own tables and takes no locks.
    pub fn attachment_policy_with(
        &mut self,
        factory: impl FnOnce(&Host) -> Arc<dyn AttachmentPolicy> + 'static,
    ) -> &mut Self {
        self.files = Some(Box::new(factory));
        self
    }

    /// Registers the list of the plugin's records, which Wrapt compares every night with what it
    /// was told about them.
    pub fn registry_source_with(
        &mut self,
        factory: impl FnOnce(&Host) -> Arc<dyn RegistrySource> + 'static,
    ) -> &mut Self {
        self.records = Some(Box::new(factory));
        self
    }

    /// Registers a setting of the plugin. Its key is in the manifest (`permissions.settings`);
    /// administrators change it where they change Wrapt's own. Wrapt checks a value against the
    /// JSON Schema of its type, so say there what is allowed.
    pub fn setting(&mut self, spec: SettingSpec) -> &mut Self {
        self.settings.push(spec);
        self
    }

    /// Registers a setting of Wrapt or of another plugin that this one reads. Its key is in the
    /// manifest (`uses.settings`).
    pub fn uses_setting(&mut self, spec: SettingSpec) -> &mut Self {
        self.uses_settings.push(spec);
        self
    }

    /// Registers a collection that browsers can watch, `collection:<name>`.
    pub fn collection(&mut self, spec: CollectionSpec) -> &mut Self {
        self.collections.push(spec);
        self
    }

    /// Registers a queue of the plugin.
    pub fn queue(&mut self, queue: QueueSpec) -> &mut Self {
        self.queues.push(queue);
        self
    }

    /// Registers a job kind with its handler.
    pub fn job_kind(&mut self, spec: JobSpec, handler: Arc<dyn JobHandler>) -> &mut Self {
        self.job_kind_with(move |_| (spec, handler))
    }

    /// Registers a job kind whose handler needs the [`Host`].
    pub fn job_kind_with(
        &mut self,
        factory: impl FnOnce(&Host) -> (JobSpec, Arc<dyn JobHandler>) + 'static,
    ) -> &mut Self {
        self.jobs.push(Box::new(factory));
        self
    }

    /// Registers a schedule. Wrapt fires it; the job runs here.
    pub fn schedule(&mut self, schedule: StaticSchedule) -> &mut Self {
        self.schedules.push(schedule);
        self
    }

    /// Registers the event types the plugin publishes. With a `describer`, the types marked
    /// `activity` get their lines in the history of the record.
    pub fn events(&mut self, events: ModuleEvents) -> &mut Self {
        self.events.push(events);
        self
    }

    /// Registers the plugin's key prefixes (they are in the manifest too, `database.key_prefixes`)
    /// and its own kinds of link.
    pub fn graph(&mut self, graph: ModuleGraph) -> &mut Self {
        self.graph.push(graph);
        self
    }

    /// Names an event of Wrapt or of another plugin that consumers, describers or the search here
    /// read, and the version of it they understand. It comes as it was written; in any other
    /// version it is not `known` to them. The type is in the manifest too
    /// (`permissions.events_consume`).
    pub fn reads_event(&mut self, event_type: &'static str, version: u16) -> &mut Self {
        self.reads.push((event_type, version));
        self
    }

    /// Registers an event consumer. The types of others it reads are named with
    /// [`reads_event`](Self::reads_event).
    pub fn consumer(&mut self, consumer: ConsumerSpec) -> &mut Self {
        self.consumer_with(move |_| consumer)
    }

    /// Registers an event consumer whose handler needs the [`Host`].
    pub fn consumer_with(
        &mut self,
        factory: impl FnOnce(&Host) -> ConsumerSpec + 'static,
    ) -> &mut Self {
        self.consumers.push(Box::new(factory));
        self
    }

    /// Registers what the plugin holds about people and the handler that finds, exports, erases
    /// and expires it. Its `maintenance_jobs` also run while the plugin is off or removed.
    pub fn privacy_with(
        &mut self,
        factory: impl FnOnce(&Host) -> PrivacyEntry + 'static,
    ) -> &mut Self {
        self.privacy = Some(Box::new(factory));
        self
    }

    /// Registers what a purge must do outside the database, such as telling another service.
    /// Wrapt deletes the schema and everything in the shared tables itself. The handler does one
    /// part for each call, and may run again after a failure or a restart.
    pub fn purge_with(
        &mut self,
        factory: impl FnOnce(&Host) -> PurgeHandler + 'static,
    ) -> &mut Self {
        self.purge = Some(Box::new(factory));
        self
    }
}

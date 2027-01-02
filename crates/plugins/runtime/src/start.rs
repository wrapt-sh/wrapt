//! From the start values to a running plugin.

use std::collections::{BTreeMap, BTreeSet};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, BufReader};
use tokio_util::sync::CancellationToken;
use wrapt_config::Secret;
use wrapt_core::auth::{AuthError, AuthFuture, Authenticator, Credentials};
use wrapt_core::time::{Clock, SystemClock};
use wrapt_core::wire;
use wrapt_db::{Db, DbConfig, ProcessKind, Schema};
use wrapt_events::{BatchHold, EventFilter, Events, history_consumer};
use wrapt_graph::{Graph, GraphRegistry, LinkKindSpec, PrefixSpec};
use wrapt_http::{ApiRouter, HttpConfig, HttpContext, layers, openapi};
use wrapt_jobs::{Jobs, LateJobs};
use wrapt_plugin_link::wire::{Category, Consumer, Describe, EventType, Job, PROTOCOL, Privacy};
use wrapt_plugin_link::wire::{LinkKind, Live, Part, Period, Queue, Record, Retention, Route};
use wrapt_plugin_link::wire::{Schedule, Setting, Tool};
use wrapt_plugin_link::{Guard, Link, Mode, Side, Start, socket};
use wrapt_plugin_sdk::manifest::Manifest;
use wrapt_privacy_api::PrivacyEntry;
use wrapt_settings::{SettingKind, SettingSpec, Settings, SettingsConfig, SettingsRegistry};

use crate::builder::{Host, PluginBuilder};
use crate::core::Core;
use crate::data::Data;
use crate::gate::{Gate, Work};
use crate::keys::Named;
use crate::replies::Replies;
use crate::serve::{self, Served};
use crate::shell::Shell;
use crate::websocket::{self, SignIn, WebSockets};
use crate::work::{self, Gated};
use crate::{asks, contracts, inbox};

/// The connections a plugin may hold. Every plugin of an instance shares one Postgres with the
/// server, so the number is small.
const MAX_CONNECTIONS: u32 = 8;

/// How long what runs may take to finish when the plugin stops.
const STOP_PATIENCE: Duration = Duration::from_secs(4);

type Failure = Box<dyn std::error::Error + Send + Sync>;

/// Runs a plugin until Wrapt stops it. Call it from `main`; `register` says what the plugin
/// offers. The log goes to standard error, which Wrapt writes to the plugin's log file.
pub fn run(register: impl FnOnce(&mut PluginBuilder)) -> ExitCode {
    run_at(Arc::new(SystemClock), register)
}

/// As [`run`], with the time from `clock`: for tests, whose server has a clock of its own.
#[doc(hidden)]
pub fn run_at(clock: Arc<dyn Clock>, register: impl FnOnce(&mut PluginBuilder)) -> ExitCode {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .with_max_level(tracing::Level::INFO)
        .init();
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            tracing::error!(%error, "the plugin cannot start");
            return ExitCode::FAILURE;
        }
    };
    let code = match runtime.block_on(serve_until_stopped(clock, register)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            tracing::error!(%error, "the plugin stopped");
            ExitCode::FAILURE
        }
    };
    // The standard input stays open while Wrapt runs, and a read from it cannot be given up:
    // waiting for it here would keep a stopped plugin alive.
    runtime.shutdown_background();
    code
}

/// Every request that reaches the plugin has its caller already, so nobody signs in here.
struct NobodySignsIn;

impl Authenticator for NobodySignsIn {
    fn authenticate<'a>(&'a self, _: &'a Credentials) -> AuthFuture<'a> {
        Box::pin(async { Err(AuthError::Unauthenticated) })
    }
}

async fn serve_until_stopped(
    clock: Arc<dyn Clock>,
    register: impl FnOnce(&mut PluginBuilder),
) -> Result<(), Failure> {
    let mut stdin = BufReader::new(tokio::io::stdin());
    let mut line = String::new();
    stdin.read_line(&mut line).await?;
    let start: Start = wire::from_slice(line.as_bytes()).map_err(|_| {
        "this program is a plugin of Wrapt and gets its start values from it; install it with \
         `wrapt plugin install`"
    })?;
    if start.protocol != PROTOCOL {
        return Err(format!(
            "Wrapt speaks version {} of the plugin contract, this plugin version {PROTOCOL}",
            start.protocol
        )
        .into());
    }
    let manifest: Manifest =
        serde_json::from_slice(&std::fs::read(start.package.join("wrapt-plugin.json"))?)?;
    if manifest.plugin.id != start.plugin {
        return Err("the package belongs to another plugin".into());
    }

    let mut plugin = PluginBuilder::default();
    register(&mut plugin);
    let mut database = DbConfig::new(Secret::new(start.database_url.clone()));
    database.max_connections = Some(MAX_CONNECTIONS);
    let schema = Schema::parse(&manifest.namespace())?;
    // `describe` needs neither the database nor the server, so nothing connects yet.
    let db = Db::connect_lazily(&database, ProcessKind::Worker)?.only_as(schema.clone());

    // Twice: what the plugin's code gets, and the one below with the consumers it registers.
    let mut events = Events::builder().without_platform_consumers();
    let mut consuming = Events::builder().without_platform_consumers();
    for (event_type, version) in plugin.reads.drain(..) {
        consuming = consuming.event_of_others(event_type, version);
    }
    let mut described_events = Vec::new();
    // The owner of an event writes its lines in the history, with a cursor of its own.
    let mut history = Vec::new();
    for module in plugin.events.drain(..) {
        if module.describer.is_some() {
            let name = format!("{}.activity", module.module).leak();
            history.push(history_consumer(name, vec![module.module]));
        }
        consuming = consuming.module(module.clone());
        described_events.extend(module.events.iter().map(|e| EventType {
            event_type: e.event_type.to_string(),
            versions: e.versions.iter().map(|v| v.schema.clone().into()).collect(),
            activity: e.activity,
        }));
        events = events.module(module);
    }
    let mut graph = GraphRegistry::builder();
    let mut records = Vec::new();
    let mut link_kinds = Vec::new();
    for module in plugin.graph.drain(..) {
        records.extend(module.prefixes.iter().map(described_record));
        link_kinds.extend(module.link_kinds.iter().map(described_link));
        graph = graph.module(module);
    }
    let link = Link::new(
        start.core_socket.clone(),
        start.key.clone(),
        Side::Plugin,
        clock.clone(),
    );
    let mut registry = Vec::new();
    for spec in plugin.settings.iter().chain(&plugin.uses_settings) {
        let origin = match spec.owner() {
            "system" => "platform",
            owner => owner,
        };
        registry.push((origin.to_owned(), spec.clone()));
    }
    let registry = SettingsRegistry::build(registry).map_err(|e| e.join("; "))?;
    let core = Core::new(link, start.plugin.clone());
    let host = Host {
        settings: Settings::new(
            db.clone(),
            clock.clone(),
            registry,
            SettingsConfig {
                strict: true,
                change: Some(asks::change_setting(&core)),
                ..SettingsConfig::default()
            },
        ),
        db: db.clone(),
        schema: schema.clone(),
        clock: clock.clone(),
        events: events.build()?,
        graph: Graph::of_plugin(graph.build()?, asks::records_for_the_graph(&core)),
        jobs: LateJobs::new(),
        sign_in: SignIn::new(core.clone(), &start.plugin, &start.origin),
        core,
        origin: start.origin.clone(),
    };

    let mut api = ApiRouter::new();
    for routes in plugin.routes.drain(..) {
        api = api.merge(routes(&host));
    }
    let api = api.split()?;
    // As the server describes its own routes: each of them can also answer with a problem.
    let described_api = openapi::finish(api.openapi);
    let paths = serde_json::to_value(&described_api.paths)?;
    let http = HttpContext::new(
        HttpConfig {
            body_limit_bytes: wrapt_plugin_link::MAX_BODY,
            ..HttpConfig::new(start.origin.clone())
        },
        Arc::new(NobodySignsIn),
        clock.clone(),
    );
    let public = layers::apply_behind_server(api.router, &api.routes, Arc::new(http));

    let (websocket, behind) = match plugin.websocket.take() {
        Some((path, sockets)) => {
            let WebSockets { routes, run } = sockets(&host);
            (Some((path, routes)), Some(run))
        }
        None => (None, None),
    };

    let mut tools = BTreeMap::new();
    let mut asks_review = BTreeSet::new();
    for tool in plugin.tools.drain(..).map(|t| t(&host)) {
        tools.insert(tool.name.to_owned(), tool);
    }
    for tool in plugin.reviewed_tools.drain(..).map(|t| t(&host)) {
        asks_review.insert(tool.name);
        tools.insert(tool.name.to_owned(), tool);
    }
    let shell = Shell::of(&mut plugin, &host)?;
    let contracts = contracts::of(std::mem::take(&mut plugin.contracts), &host)?;
    let data = Data::of(&mut plugin, &host, &records)?;
    let enable = plugin.enable.take().map(|e| e(&host));
    let jobs: Vec<_> = plugin.jobs.drain(..).map(|j| j(&host)).collect();
    let mut consumers: Vec<_> = plugin.consumers.drain(..).map(|c| c(&host)).collect();
    let describers = std::mem::take(&mut plugin.inbox_describers);
    let items = inbox::consumers(schema.name(), &plugin.inbox_types, describers, host.inbox());
    consumers.extend(items);
    consumers.extend(history);
    let privacy = plugin.privacy.take().map(|p| p(&host));
    let maintenance = privacy
        .as_ref()
        .map(|p| p.maintenance_jobs.clone())
        .unwrap_or_default();

    let describe = Describe {
        plugin: start.plugin.clone(),
        version: manifest.plugin.version.to_string(),
        protocol: PROTOCOL,
        routes: routes(&paths),
        tools: tools
            .values()
            .map(|t| Tool {
                name: t.name.to_owned(),
                title: t.title.to_owned(),
                description: t.description.to_owned(),
                input_schema: object((t.input)()),
                asks_review: asks_review.contains(t.name),
                output_schema: object((t.output)()),
                external_channel: t.external_channel,
                untrusted_output: t.untrusted_output,
            })
            .collect(),
        jobs: jobs
            .iter()
            .map(|(spec, _)| Job {
                kind: spec.kind.to_owned(),
                queue: spec.queue.to_owned(),
                max_attempts: spec.max_attempts,
                timeout_seconds: spec.timeout.as_secs(),
                maintenance: maintenance.contains(&spec.kind),
            })
            .collect(),
        queues: plugin
            .queues
            .iter()
            .map(|q| Queue {
                name: q.name.to_owned(),
                max_concurrency: q.max_concurrency,
            })
            .collect(),
        schedules: plugin
            .schedules
            .iter()
            .map(|s| Schedule {
                name: s.name.to_owned(),
                cron: s.cron.to_owned(),
                timezone: s.timezone.to_owned(),
                kind: s.kind.to_owned(),
                args: s.args.clone(),
                queue: s.queue.map(str::to_owned),
                misfire: s.misfire.as_str().to_owned(),
                overlap: s.overlap.as_str().to_owned(),
            })
            .collect(),
        consumers: consumers
            .iter()
            .map(|c| Consumer {
                name: c.name.to_owned(),
                types: match &c.filter {
                    EventFilter::Types(types) => types.iter().map(|t| (*t).to_owned()).collect(),
                    // The plugin's own events.
                    EventFilter::Modules(modules) if modules[..] == [schema.name()] => {
                        described_events
                            .iter()
                            .map(|e| e.event_type.clone())
                            .collect()
                    }
                    // Everything or whole modules: not something a manifest can approve.
                    _ => vec!["*".to_owned()],
                },
            })
            .collect(),
        events: described_events,
        records,
        link_kinds,
        privacy: privacy.as_ref().map(described_privacy),
        settings: plugin.settings.iter().map(described_setting).collect(),
        uses_settings: plugin
            .uses_settings
            .iter()
            .map(|s| s.key().to_owned())
            .collect(),
        live: plugin
            .collections
            .iter()
            .map(|c| Live {
                name: c.name.clone(),
                prefix: c.prefix.to_string(),
                child: c.child_kind.clone(),
            })
            .collect(),
        websockets: websocket
            .iter()
            .map(|(path, _)| (*path).to_owned())
            .collect(),
        review_kinds: shell.review_kinds.clone(),
        inbox_types: shell.inbox_types.clone(),
        contracts: contracts::described(&contracts),
        search: data.searched(),
        comments: shell.commented.clone(),
        openapi: serde_json::json!({
            "paths": paths,
            "components": serde_json::to_value(&described_api.components)?,
        }),
    };

    let gate = Gate::new(start.mode);
    let kinds = gate.clone();
    let care = maintenance.clone();
    let mut queue =
        Jobs::builder(clock.clone()).kind_gate(Arc::new(move |kind| match kinds.mode() {
            Mode::Normal => true,
            Mode::Maintenance => care.contains(&kind),
            Mode::Paused => false,
        }));
    for own in plugin.queues.drain(..) {
        queue = queue.queue(own);
    }
    for (spec, inner) in jobs {
        let work = if maintenance.contains(&spec.kind) {
            Work::Care
        } else {
            Work::Write
        };
        let gated = Gated {
            gate: gate.clone(),
            core: host.core.clone(),
            work,
            inner,
        };
        queue = queue.job_kind(spec, Arc::new(gated));
    }
    let queue = queue.build()?;
    host.jobs.bind(&queue);
    let (delivers, batches) = (gate.clone(), gate.clone());
    consuming = consuming
        .consumer_gate(Arc::new(move |_| delivers.mode() == Mode::Normal))
        .batch_gate(Arc::new(move |_| {
            let busy = batches.enter(Work::Write).ok()?;
            Some(Box::new(busy) as BatchHold)
        }));
    for mut consumer in consumers {
        consumer.handler = Arc::new(Named {
            consumer: consumer.name,
            inner: consumer.handler,
        });
        consuming = consuming.consumer(consumer);
    }
    let consuming = consuming.build()?;
    let replies = Replies::new(db.clone(), schema);
    let purge = plugin.purge.take().map(|p| p(&host));
    let served = Arc::new(Served {
        host,
        gate: gate.clone(),
        describe,
        tools,
        privacy: privacy.and_then(|p| p.handler),
        purge,
        shell,
        contracts,
        data,
        enable,
        public,
        websocket,
        replies,
        consuming: consuming.clone(),
    });
    let guard = Guard::of_plugin(start.key.clone(), &start.plugin, clock);
    // Only now is there something to answer: Wrapt waits for the socket.
    let listener = socket::listen(&start.plugin_socket)?;
    tracing::info!(version = %manifest.plugin.version, mode = start.mode.as_str(), "started");
    let stop = CancellationToken::new();
    let working = tokio::spawn({
        let (served, gate, stop) = (served.clone(), gate.clone(), stop.clone());
        async move {
            let replies = served.replies.clone();
            let sockets = async {
                if let Some(run) = behind {
                    websocket::keep(run, gate.clone(), stop.clone()).await;
                }
            };
            let work = work::run(
                &served.host,
                queue,
                consuming,
                gate.clone(),
                replies,
                stop.clone(),
            );
            tokio::join!(work, sockets);
        }
    });
    let router = serve::router(served, guard);
    tokio::select! {
        ended = async { axum::serve(listener, router).await } => ended?,
        () = stopped(stdin) => {
            // What runs may finish; nothing new begins.
            gate.set(Mode::Paused, STOP_PATIENCE).await;
            stop.cancel();
            let _ = tokio::time::timeout(STOP_PATIENCE, working).await;
            tracing::info!("stopped");
        }
    }
    Ok(())
}

/// Ends when Wrapt closes the input (it is gone or wants the plugin to stop) or sends a signal.
async fn stopped(mut stdin: BufReader<tokio::io::Stdin>) {
    let ended = async {
        let mut rest = [0; 64];
        while matches!(stdin.read(&mut rest).await, Ok(n) if n > 0) {}
    };
    let signal = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(_) => std::future::pending().await,
        }
    };
    tokio::select! {
        () = ended => {}
        () = signal => {}
    }
}

/// Every operation of an OpenAPI `paths` object.
fn routes(paths: &serde_json::Value) -> Vec<Route> {
    let mut routes: Vec<Route> = paths
        .as_object()
        .into_iter()
        .flatten()
        .flat_map(|(path, item)| {
            item.as_object()
                .into_iter()
                .flatten()
                .filter(|(method, _)| {
                    matches!(method.as_str(), "get" | "post" | "put" | "patch" | "delete")
                })
                .map(|(method, _)| Route {
                    method: method.to_ascii_uppercase(),
                    path: path.clone(),
                })
        })
        .collect();
    routes.sort();
    routes
}

/// A schema as the JSON object that it is.
fn object(schema: impl Into<serde_json::Value>) -> serde_json::Map<String, serde_json::Value> {
    let schema: serde_json::Value = schema.into();
    schema.as_object().cloned().unwrap_or_default()
}

fn described_setting(spec: &SettingSpec) -> Setting {
    Setting {
        key: spec.key().to_owned(),
        description: spec.description().to_owned(),
        gate: spec.kind() == SettingKind::Gate,
        admin_only: spec.admin_only(),
        default: spec.default_json().clone(),
        schema: spec.schema().clone(),
    }
}

fn described_record(prefix: &PrefixSpec) -> Record {
    Record {
        prefix: prefix.prefix.to_string(),
        entity_type: prefix.entity_type.to_owned(),
        children: prefix
            .children
            .iter()
            .map(|c| Part {
                kind: c.kind.to_owned(),
                route: c.route.to_owned(),
            })
            .collect(),
        autodetect: prefix.autodetect,
        route: prefix.route.to_owned(),
    }
}

fn described_link(link: &LinkKindSpec) -> LinkKind {
    let all = |names: Option<&[&str]>| names.map(|n| n.iter().map(|p| (*p).to_owned()).collect());
    LinkKind {
        kind: link.kind.to_owned(),
        label: link.label.to_owned(),
        inverse_label: link.inverse_label.to_owned(),
        symmetric: link.symmetric,
        allowed_from: all(link.allowed_from),
        allowed_to: all(link.allowed_to),
    }
}

fn described_privacy(entry: &PrivacyEntry) -> Privacy {
    let owned = |names: &[&'static str]| names.iter().map(|n| (*n).to_owned()).collect();
    Privacy {
        categories: entry
            .categories
            .iter()
            .map(|c| Category {
                category: c.category.as_str().to_owned(),
                purpose: c.purpose.to_owned(),
                legal_basis: c.legal_basis.as_str().to_owned(),
                stores: owned(&c.stores),
            })
            .collect(),
        not_personal: owned(&entry.not_personal),
        retention: entry
            .retention
            .iter()
            .map(|r| Retention {
                rule: r.key.to_owned(),
                category: r.category.as_str().to_owned(),
                covers: r.data.to_owned(),
                hold_exempt: r.hold_exempt_reason.map(str::to_owned),
                after: match r.default {
                    _ if r.enforcement != wrapt_privacy_api::Enforcement::Sweeper => None,
                    wrapt_privacy_api::Retention::Hours(n) => Some(Period::Hours(n)),
                    wrapt_privacy_api::Retention::Days(n) => Some(Period::Days(n)),
                    wrapt_privacy_api::Retention::Months(n) => Some(Period::Months(n)),
                    wrapt_privacy_api::Retention::Years(n) => Some(Period::Years(n)),
                    wrapt_privacy_api::Retention::Indefinite
                    | wrapt_privacy_api::Retention::Described(_) => None,
                },
            })
            .collect(),
    }
}

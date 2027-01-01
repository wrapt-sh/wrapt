//! The event registry (plan D5): what each module may emit, the consumers, and the build-time
//! validation that makes a bad registration a startup failure.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use schemars::JsonSchema;
use serde_json::Value;
use wrapt_db::Schema;

use crate::activity::{ActivityDescriber, ActivityNotifier, NoopActivityNotifier};
use crate::consumer::{ConsumerSpec, EventFilter};
use crate::error::RegistryError;
use crate::metrics::Metrics;

/// Upgrades a payload from the previous version to this one (plan D6).
pub type Upcast = fn(Value) -> Result<Value, UpcastError>;

/// A payload could not be upgraded to the next version. Messages must not contain payload values.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct UpcastError(String);

impl UpcastError {
    /// An error with `message`.
    #[must_use]
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

/// One version of an event type's payload.
#[derive(Clone)]
pub struct VersionSpec {
    /// The version, counting from 1.
    pub version: u16,
    /// The JSON Schema of the payload (from the payload struct's `JsonSchema`).
    pub schema: schemars::Schema,
    /// The upgrade from `version - 1`; required for every version above 1.
    pub upcast: Option<Upcast>,
}

impl std::fmt::Debug for VersionSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VersionSpec")
            .field("version", &self.version)
            .field("upcast", &self.upcast.is_some())
            .finish_non_exhaustive()
    }
}

/// An event type a module registers.
///
/// ```
/// use wrapt_events::EventSpec;
/// # #[derive(schemars::JsonSchema)] struct V1 {}
/// # #[derive(schemars::JsonSchema)] struct V2 {}
/// let spec = EventSpec::new("tasks.task.updated")
///     .version::<V1>(1)
///     .version_upcast::<V2>(2, |payload| Ok(payload))
///     .activity();
/// assert_eq!(spec.versions.len(), 2);
/// ```
#[derive(Debug, Clone)]
pub struct EventSpec {
    /// `module.entity.verb`.
    pub event_type: Cow<'static, str>,
    /// The payload versions, `1..=n` in order.
    pub versions: Vec<VersionSpec>,
    /// Whether the activity consumer describes this type.
    pub activity: bool,
    /// Whether the type may be offered to outgoing webhooks.
    pub webhook_public: bool,
}

impl EventSpec {
    /// A spec with no versions yet, not activity and not webhook-public. The type is a constant
    /// of the module, or an owned text when a plugin describes its events to the server.
    #[must_use]
    pub fn new(event_type: impl Into<Cow<'static, str>>) -> Self {
        Self {
            event_type: event_type.into(),
            versions: Vec::new(),
            activity: false,
            webhook_public: false,
        }
    }

    /// Adds version `version` with the schema of `P` and no upcaster (version 1).
    #[must_use]
    pub fn version<P: JsonSchema>(mut self, version: u16) -> Self {
        self.versions.push(VersionSpec {
            version,
            schema: schemars::schema_for!(P),
            upcast: None,
        });
        self
    }

    /// Adds version `version` with the schema of `P` and the upgrade from the previous version.
    #[must_use]
    pub fn version_upcast<P: JsonSchema>(mut self, version: u16, upcast: Upcast) -> Self {
        self.versions.push(VersionSpec {
            version,
            schema: schemars::schema_for!(P),
            upcast: Some(upcast),
        });
        self
    }

    /// Marks the type as described by the module's [`ActivityDescriber`].
    #[must_use]
    pub const fn activity(mut self) -> Self {
        self.activity = true;
        self
    }

    /// Marks the type as offered to outgoing webhooks.
    #[must_use]
    pub const fn webhook_public(mut self) -> Self {
        self.webhook_public = true;
        self
    }
}

/// Who emits a module's events.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Emitter {
    /// The module itself, with `emit`, in a transaction of its own schema.
    Module,
    /// A platform crate (graph, identity), with `emit_platform`, inside the calling module's
    /// transaction.
    Platform,
}

/// The events one module registers.
#[derive(Clone)]
pub struct ModuleEvents {
    /// The module's schema. For [`Emitter::Module`] only a transaction of this schema may emit.
    pub schema: Schema,
    /// The module name: the first segment of every type.
    pub module: &'static str,
    /// Who emits these types.
    pub emitter: Emitter,
    /// The types.
    pub events: Vec<EventSpec>,
    /// Describes the types marked `activity`.
    pub describer: Option<Arc<dyn ActivityDescriber>>,
}

impl std::fmt::Debug for ModuleEvents {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ModuleEvents")
            .field("schema", &self.schema)
            .field("module", &self.module)
            .field("emitter", &self.emitter)
            .field("events", &self.events)
            .field("describer", &self.describer.is_some())
            .finish()
    }
}

/// One version in the [`Events::catalog`].
#[derive(Debug, Clone)]
pub struct VersionInfo {
    /// The version.
    pub version: u16,
    /// Its JSON Schema.
    pub schema: schemars::Schema,
}

/// One registered type in the [`Events::catalog`] (for the loop trigger picker and webhooks).
#[derive(Debug, Clone)]
pub struct EventTypeInfo {
    /// The type.
    pub event_type: Cow<'static, str>,
    /// The owning module.
    pub module: &'static str,
    /// Who emits it.
    pub emitter: Emitter,
    /// The newest version.
    pub newest_version: u16,
    /// Every version with its schema.
    pub versions: Vec<VersionInfo>,
    /// Whether it appears in the activity feed.
    pub activity: bool,
    /// Whether it may be offered to outgoing webhooks.
    pub webhook_public: bool,
}

#[derive(Debug)]
pub(crate) struct TypeEntry {
    pub(crate) module: &'static str,
    pub(crate) schema: Schema,
    pub(crate) emitter: Emitter,
    pub(crate) spec: EventSpec,
}

impl TypeEntry {
    pub(crate) fn newest(&self) -> u16 {
        self.spec.versions.last().map_or(1, |v| v.version)
    }
}

pub(crate) struct Registry {
    pub(crate) types: HashMap<Cow<'static, str>, TypeEntry>,
    /// The events of other programs, each with the version that is read here.
    pub(crate) others: HashMap<Cow<'static, str>, u16>,
    pub(crate) modules: Vec<ModuleEvents>,
    pub(crate) consumers: Vec<ConsumerSpec>,
    pub(crate) notifier: Arc<dyn ActivityNotifier>,
    /// Whether a consumer is delivered to (the plugin runtime gate); `None` delivers to all.
    pub(crate) consumer_gate: Option<ConsumerGate>,
    /// Admits one batch of a consumer and holds it (the move's admission barrier, OV4f D2 step 5).
    pub(crate) batch_gate: Option<BatchGate>,
}

impl Registry {
    /// Whether the module of `event_type` is registered here. A type of a registered module that is
    /// itself unknown comes from a newer server; one of another module comes from a plugin that is
    /// a program of its own, or was installed before.
    pub(crate) fn has_module_of(&self, event_type: &str) -> bool {
        let module = event_type.split('.').next().unwrap_or_default();
        self.modules.iter().any(|m| m.module == module)
    }
}

/// Decides per consumer name whether it is delivered to: `false` leaves its cursor where it is,
/// and it catches up when the gate opens.
pub type ConsumerGate = Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// What an admitted batch holds until it has committed (dropped when the batch ends).
pub type BatchHold = Box<dyn std::any::Any + Send + Sync>;

/// Admits one batch of the named consumer: `Some(hold)` to run it (the hold is kept until the
/// batch's transaction has committed), `None` to hold the consumer back for now. Unlike a
/// [`ConsumerGate`], a refusal does not release the outbox retention the consumer holds: the
/// consumer is only paused.
pub type BatchGate = Arc<dyn Fn(&str) -> Option<BatchHold> + Send + Sync>;

/// The events handle modules clone at composition: the registry of types and consumers. Cloning
/// is cheap.
#[derive(Clone)]
pub struct Events {
    pub(crate) registry: Arc<Registry>,
    pub(crate) metrics: Arc<Metrics>,
}

impl std::fmt::Debug for Events {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Events")
            .field("modules", &self.registry.modules)
            .field("consumers", &self.registry.consumers)
            .finish_non_exhaustive()
    }
}

impl Events {
    /// The in-process metrics of this handle and its clones (plan D12).
    #[must_use]
    pub fn metrics(&self) -> &Metrics {
        &self.metrics
    }

    /// Starts a registry.
    #[must_use]
    pub fn builder() -> EventsBuilder {
        EventsBuilder::default()
    }

    /// The registered types with their versions and schemas, sorted by type.
    #[must_use]
    pub fn catalog(&self) -> Vec<EventTypeInfo> {
        let mut out: Vec<EventTypeInfo> = self
            .registry
            .types
            .values()
            .map(|t| EventTypeInfo {
                event_type: t.spec.event_type.clone(),
                module: t.module,
                emitter: t.emitter,
                newest_version: t.newest(),
                versions: t
                    .spec
                    .versions
                    .iter()
                    .map(|v| VersionInfo {
                        version: v.version,
                        schema: v.schema.clone(),
                    })
                    .collect(),
                activity: t.spec.activity,
                webhook_public: t.spec.webhook_public,
            })
            .collect();
        out.sort_by(|a, b| a.event_type.cmp(&b.event_type));
        out
    }

    /// The consumer names in registration order.
    #[must_use]
    pub fn consumer_names(&self) -> Vec<&str> {
        self.registry.consumers.iter().map(|c| c.name).collect()
    }

    /// The registered consumers split by their gate right now, as `(open, closed)`, each in
    /// registration order. The gate of every consumer is evaluated exactly once, so a gate that
    /// opens or closes while this runs cannot leave a consumer out of both lists. Only the open
    /// ones hold back outbox retention (ADR-0006 "Retention"): a consumer of a plugin that is not
    /// enabled does not, and replays from the oldest retained event when it is enabled again.
    #[must_use]
    pub fn consumer_partition(&self) -> (Vec<String>, Vec<String>) {
        let mut open = Vec::new();
        let mut closed = Vec::new();
        for c in &self.registry.consumers {
            let is_open = self
                .registry
                .consumer_gate
                .as_ref()
                .is_none_or(|gate| gate(c.name));
            if is_open { &mut open } else { &mut closed }.push(c.name.to_owned());
        }
        (open, closed)
    }

    /// The registered consumers whose gate is open right now ([`consumer_partition`](Self::consumer_partition)).
    #[must_use]
    pub fn retaining_consumer_names(&self) -> Vec<String> {
        self.consumer_partition().0
    }

    /// The registered consumers whose gate is closed right now.
    #[must_use]
    pub fn gated_consumer_names(&self) -> Vec<String> {
        self.consumer_partition().1
    }
}

/// Collects modules and consumers, then validates them together.
#[derive(Default)]
pub struct EventsBuilder {
    modules: Vec<ModuleEvents>,
    consumers: Vec<ConsumerSpec>,
    notifier: Option<Arc<dyn ActivityNotifier>>,
    without_platform_consumers: bool,
    consumer_gate: Option<ConsumerGate>,
    batch_gate: Option<BatchGate>,
    others: HashMap<Cow<'static, str>, u16>,
}

impl EventsBuilder {
    /// Registers a module's events.
    #[must_use]
    pub fn module(mut self, module: ModuleEvents) -> Self {
        self.modules.push(module);
        self
    }

    /// Sets the gate that decides per consumer whether events are delivered to it.
    #[must_use]
    pub fn consumer_gate(mut self, gate: ConsumerGate) -> Self {
        self.consumer_gate = Some(gate);
        self
    }

    /// Names an event of a plugin that is another program, and the version of it that the
    /// consumers here read. They get it as it was written; in any other version it is not
    /// [`known`](crate::Event::known) to them. A module that registers the type itself has the
    /// last word.
    #[must_use]
    pub fn event_of_others(
        mut self,
        event_type: impl Into<Cow<'static, str>>,
        version: u16,
    ) -> Self {
        self.others.insert(event_type.into(), version);
        self
    }

    /// Sets the gate every batch passes (see [`BatchGate`]).
    #[must_use]
    pub fn batch_gate(mut self, gate: BatchGate) -> Self {
        self.batch_gate = Some(gate);
        self
    }

    /// Registers a consumer.
    #[must_use]
    pub fn consumer(mut self, consumer: ConsumerSpec) -> Self {
        self.consumers.push(consumer);
        self
    }

    /// Sets the hook the activity consumer calls after committing entries.
    #[must_use]
    pub fn activity_notifier(mut self, notifier: Arc<dyn ActivityNotifier>) -> Self {
        self.notifier = Some(notifier);
        self
    }

    /// Leaves out the platform consumers `activity` and `audit.domain_writes`, which `build`
    /// otherwise registers first. For tests that need isolation and for compositions that run
    /// those two elsewhere; a normal composition keeps them.
    #[must_use]
    pub fn without_platform_consumers(mut self) -> Self {
        self.without_platform_consumers = true;
        self
    }

    /// Validates everything and builds the handle. Unless
    /// [`without_platform_consumers`](Self::without_platform_consumers) was called, the consumers
    /// `activity` and `audit.domain_writes` (both `All`, `Park`) come before the modules' own.
    ///
    /// # Errors
    /// The first [`RegistryError`] found; each names the type, module or consumer.
    pub fn build(mut self) -> Result<Events, RegistryError> {
        if !self.without_platform_consumers {
            let platform = [
                ConsumerSpec::new(
                    crate::activity::CONSUMER,
                    EventFilter::All,
                    Arc::new(crate::activity::ActivityConsumer),
                ),
                ConsumerSpec::new(
                    crate::audit::DOMAIN_WRITES,
                    EventFilter::All,
                    Arc::new(crate::audit::DomainWrites),
                )
                .envelope_only(),
            ];
            self.consumers.splice(0..0, platform);
        }
        let mut types: HashMap<Cow<'static, str>, TypeEntry> = HashMap::new();
        let mut module_names: HashSet<&'static str> = HashSet::new();
        for m in &self.modules {
            if !is_segment(m.module) {
                return Err(RegistryError::BadModuleName(m.module.to_owned()));
            }
            if !module_names.insert(m.module) {
                return Err(RegistryError::DuplicateModule(m.module.to_owned()));
            }
            for spec in &m.events {
                check_type(m, spec)?;
                let entry = TypeEntry {
                    module: m.module,
                    schema: m.schema.clone(),
                    emitter: m.emitter,
                    spec: spec.clone(),
                };
                if let Some(first) = types.insert(spec.event_type.clone(), entry) {
                    return Err(RegistryError::DuplicateType {
                        event_type: spec.event_type.to_string(),
                        first: first.module.to_owned(),
                        second: m.module.to_owned(),
                    });
                }
            }
        }
        let mut names: HashSet<&'static str> = HashSet::new();
        for c in &self.consumers {
            if !is_consumer_name(c.name) {
                return Err(RegistryError::BadConsumerName(c.name.to_owned()));
            }
            if !names.insert(c.name) {
                return Err(RegistryError::DuplicateConsumer(c.name.to_owned()));
            }
            match &c.filter {
                EventFilter::All => {}
                EventFilter::Types(list) => {
                    let known = |t: &str| types.contains_key(t) || self.others.contains_key(t);
                    if let Some(t) = list.iter().find(|t| !known(t)) {
                        return Err(RegistryError::UnknownFilterType {
                            consumer: c.name.to_owned(),
                            event_type: (*t).to_owned(),
                        });
                    }
                }
                EventFilter::Modules(list) => {
                    if let Some(m) = list.iter().find(|m| !module_names.contains(**m)) {
                        return Err(RegistryError::UnknownFilterModule {
                            consumer: c.name.to_owned(),
                            module: (*m).to_owned(),
                        });
                    }
                }
            }
        }
        Ok(Events {
            metrics: Arc::new(Metrics::default()),
            registry: Arc::new(Registry {
                types,
                others: self.others,
                modules: self.modules,
                consumers: self.consumers,
                notifier: self
                    .notifier
                    .unwrap_or_else(|| Arc::new(NoopActivityNotifier)),
                consumer_gate: self.consumer_gate,
                batch_gate: self.batch_gate,
            }),
        })
    }
}

fn check_type(m: &ModuleEvents, spec: &EventSpec) -> Result<(), RegistryError> {
    let t = spec.event_type.as_ref();
    let parts: Vec<&str> = t.split('.').collect();
    if parts.len() != 3 || !parts.iter().all(|p| is_segment(p)) {
        return Err(RegistryError::BadTypeName {
            module: m.module.to_owned(),
            event_type: t.to_owned(),
        });
    }
    if parts[0] != m.module {
        return Err(RegistryError::WrongModulePrefix {
            module: m.module.to_owned(),
            event_type: t.to_owned(),
        });
    }
    if spec.versions.is_empty() {
        return Err(RegistryError::NoVersions(t.to_owned()));
    }
    for (i, v) in spec.versions.iter().enumerate() {
        let expected = u16::try_from(i + 1).unwrap_or(u16::MAX);
        if v.version != expected {
            return Err(RegistryError::VersionOrder {
                event_type: t.to_owned(),
                position: i + 1,
                expected,
                found: v.version,
            });
        }
        if v.version > 1 && v.upcast.is_none() {
            return Err(RegistryError::MissingUpcaster {
                event_type: t.to_owned(),
                version: v.version,
            });
        }
    }
    if spec.activity && m.describer.is_none() {
        return Err(RegistryError::MissingDescriber {
            event_type: t.to_owned(),
            module: m.module.to_owned(),
        });
    }
    Ok(())
}

/// `[a-z][a-z0-9_]*`.
fn is_segment(s: &str) -> bool {
    let mut bytes = s.bytes();
    bytes.next().is_some_and(|b| b.is_ascii_lowercase())
        && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// `[a-z][a-z0-9_]*(\.[a-z][a-z0-9_]*)*`, at most 63 bytes.
fn is_consumer_name(s: &str) -> bool {
    s.len() <= 63 && s.split('.').all(is_segment)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::activity::ActivityDraft;
    use crate::consumer::{EventHandler, HandlerCtx, HandlerError};
    use crate::envelope::Event;
    use futures_core::future::BoxFuture;
    use serde_json::json;

    #[derive(JsonSchema)]
    #[allow(dead_code)]
    struct P1 {
        title: String,
    }
    #[derive(JsonSchema)]
    #[allow(dead_code)]
    struct P2 {
        name: String,
    }

    struct Nop;
    impl EventHandler for Nop {
        fn handle<'a>(
            &'a self,
            _cx: &'a HandlerCtx,
            _event: &'a Event,
        ) -> BoxFuture<'a, Result<(), HandlerError>> {
            Box::pin(async { Ok(()) })
        }
    }
    struct Desc;
    impl ActivityDescriber for Desc {
        fn describe(&self, _event: &Event) -> Vec<ActivityDraft> {
            Vec::new()
        }
    }

    fn module(name: &'static str, schema: &'static str, events: Vec<EventSpec>) -> ModuleEvents {
        ModuleEvents {
            schema: Schema::parse(schema).unwrap_or_else(|_| unreachable!()),
            module: name,
            emitter: Emitter::Module,
            events,
            describer: None,
        }
    }

    fn consumer(name: &'static str, filter: EventFilter) -> ConsumerSpec {
        ConsumerSpec::new(name, filter, Arc::new(Nop))
    }

    fn build(m: ModuleEvents) -> Result<Events, RegistryError> {
        Events::builder().module(m).build()
    }

    fn err(r: Result<Events, RegistryError>) -> RegistryError {
        r.err().unwrap_or_else(|| panic!("expected a build error"))
    }

    fn v1(t: &'static str) -> EventSpec {
        EventSpec::new(t).version::<P1>(1)
    }

    fn up(v: Value) -> Result<Value, UpcastError> {
        Ok(v)
    }

    #[test]
    fn a_valid_registration_builds() {
        let events = Events::builder()
            .module(module(
                "widgets",
                "widgets",
                vec![v1("widgets.widget.created")],
            ))
            .consumer(consumer("widgets.tally", EventFilter::All))
            .build()
            .unwrap();
        assert_eq!(
            events.consumer_names(),
            ["activity", "audit.domain_writes", "widgets.tally"]
        );
    }

    #[test]
    fn a_type_may_be_an_owned_text_from_a_description() {
        let named = |text: &str| EventSpec::new(text.to_owned()).version::<P1>(1);
        let events = build(module(
            "widgets",
            "widgets",
            vec![named("widgets.widget.created")],
        ))
        .unwrap();
        assert!(events.knows("widgets.widget.created", 1));
        let e = err(build(module("widgets", "widgets", vec![named("created")])));
        assert!(matches!(e, RegistryError::BadTypeName { .. }));
    }

    #[test]
    fn bad_type_names_name_the_type() {
        for bad in [
            "widgets.created",
            "widgets.widget.created.x",
            "Widgets.widget.created",
            "widgets..created",
            "widgets.widget.1created",
            "widgets.widget.created-now",
        ] {
            let e = err(build(module("widgets", "widgets", vec![v1(bad)])));
            assert!(
                matches!(&e, RegistryError::BadTypeName { event_type, .. } if event_type == bad),
                "{bad}: {e}"
            );
            assert!(e.to_string().contains(bad));
        }
    }

    #[test]
    fn the_first_segment_must_be_the_module() {
        let e = err(build(module(
            "widgets",
            "widgets",
            vec![v1("gadgets.gadget.created")],
        )));
        assert!(matches!(e, RegistryError::WrongModulePrefix { .. }));
        assert!(e.to_string().contains("gadgets.gadget.created"));
        assert!(e.to_string().contains("widgets"));
    }

    #[test]
    fn duplicate_types_and_modules_are_refused() {
        let e = err(build(module(
            "widgets",
            "widgets",
            vec![v1("widgets.widget.created"), v1("widgets.widget.created")],
        )));
        assert!(
            matches!(&e, RegistryError::DuplicateType { event_type, .. } if event_type == "widgets.widget.created")
        );

        let e = err(Events::builder()
            .module(module("widgets", "widgets", vec![]))
            .module(module("widgets", "other", vec![]))
            .build());
        assert_eq!(e, RegistryError::DuplicateModule("widgets".into()));
        assert!(e.to_string().contains("widgets"));
    }

    #[test]
    fn modules_may_share_one_schema() {
        let events = Events::builder()
            .module(module("inbox", "shell", vec![v1("inbox.item.created")]))
            .module(module(
                "comments",
                "shell",
                vec![v1("comments.comment.created")],
            ))
            .build()
            .expect("two modules on one schema build");
        let catalog = events.catalog();
        assert_eq!(catalog.len(), 2);
        assert!(catalog.iter().any(|t| t.module == "inbox"));
        assert!(catalog.iter().any(|t| t.module == "comments"));
    }

    #[test]
    fn versions_must_run_from_one_in_order() {
        let t = "widgets.widget.updated";
        let e = err(build(module("widgets", "widgets", vec![EventSpec::new(t)])));
        assert_eq!(e, RegistryError::NoVersions(t.into()));

        let e = err(build(module(
            "widgets",
            "widgets",
            vec![EventSpec::new(t).version::<P1>(2)],
        )));
        assert!(
            matches!(
                e,
                RegistryError::VersionOrder {
                    expected: 1,
                    found: 2,
                    ..
                }
            ),
            "{e}"
        );

        let e = err(build(module(
            "widgets",
            "widgets",
            vec![
                EventSpec::new(t)
                    .version::<P1>(1)
                    .version_upcast::<P2>(3, up),
            ],
        )));
        assert!(
            matches!(
                e,
                RegistryError::VersionOrder {
                    expected: 2,
                    found: 3,
                    ..
                }
            ),
            "{e}"
        );
        assert!(e.to_string().contains(t));
    }

    #[test]
    fn a_version_above_one_needs_an_upcaster() {
        let t = "widgets.widget.updated";
        let e = err(build(module(
            "widgets",
            "widgets",
            vec![EventSpec::new(t).version::<P1>(1).version::<P2>(2)],
        )));
        assert_eq!(
            e,
            RegistryError::MissingUpcaster {
                event_type: t.into(),
                version: 2
            }
        );
        assert!(e.to_string().contains(t));
    }

    #[test]
    fn activity_needs_a_describer() {
        let t = "widgets.widget.created";
        let e = err(build(module("widgets", "widgets", vec![v1(t).activity()])));
        assert!(
            matches!(&e, RegistryError::MissingDescriber { event_type, module } if event_type == t && module == "widgets")
        );

        let mut m = module("widgets", "widgets", vec![v1(t).activity()]);
        m.describer = Some(Arc::new(Desc));
        assert!(build(m).is_ok());
    }

    #[test]
    fn consumer_names_are_validated() {
        let m = || module("widgets", "widgets", vec![v1("widgets.widget.created")]);
        let long: &'static str = Box::leak("a".repeat(64).into_boxed_str());
        for bad in ["", "Bad", "a..b", "a.", ".a", "a-b", "1a", long] {
            let e = err(Events::builder()
                .module(m())
                .consumer(consumer(bad, EventFilter::All))
                .build());
            assert!(
                matches!(&e, RegistryError::BadConsumerName(n) if n == bad),
                "{bad}: {e}"
            );
        }
        let ok63: &'static str = Box::leak("a".repeat(63).into_boxed_str());
        assert!(
            Events::builder()
                .module(m())
                .consumer(consumer(ok63, EventFilter::All))
                .consumer(consumer("tasks.inbox", EventFilter::All))
                .build()
                .is_ok()
        );
        let e = err(Events::builder()
            .module(m())
            .consumer(consumer("tally", EventFilter::All))
            .consumer(consumer("tally", EventFilter::All))
            .build());
        assert_eq!(e, RegistryError::DuplicateConsumer("tally".into()));
        // The platform consumers hold their names; a module cannot register them again.
        let e = err(Events::builder()
            .module(m())
            .consumer(consumer("activity", EventFilter::All))
            .build());
        assert_eq!(e, RegistryError::DuplicateConsumer("activity".into()));
        let events = Events::builder()
            .without_platform_consumers()
            .module(m())
            .consumer(consumer("activity", EventFilter::All))
            .build()
            .unwrap();
        assert_eq!(events.consumer_names(), ["activity"]);
    }

    #[test]
    fn filters_must_name_registered_types_and_modules() {
        let m = || module("widgets", "widgets", vec![v1("widgets.widget.created")]);
        let e = err(Events::builder()
            .module(m())
            .consumer(consumer(
                "tally",
                EventFilter::Types(vec!["widgets.widget.gone"]),
            ))
            .build());
        assert!(
            matches!(&e, RegistryError::UnknownFilterType { consumer, event_type } if consumer == "tally" && event_type == "widgets.widget.gone")
        );
        assert!(e.to_string().contains("tally"));

        let e = err(Events::builder()
            .module(m())
            .consumer(consumer("tally", EventFilter::Modules(vec!["nope"])))
            .build());
        assert!(matches!(e, RegistryError::UnknownFilterModule { .. }));

        assert!(
            Events::builder()
                .module(m())
                .consumer(consumer(
                    "a",
                    EventFilter::Types(vec!["widgets.widget.created"])
                ))
                .consumer(consumer("b", EventFilter::Modules(vec!["widgets"])))
                .build()
                .is_ok()
        );
    }

    #[test]
    fn the_catalog_lists_types_with_versions_and_schemas() {
        let mut widgets = module(
            "widgets",
            "widgets",
            vec![v1("widgets.widget.created").activity()],
        );
        widgets.describer = Some(Arc::new(Desc));
        let events = Events::builder()
            .module(widgets)
            .module(module(
                "gadgets",
                "gadgets",
                vec![
                    EventSpec::new("gadgets.gadget.updated")
                        .version::<P1>(1)
                        .version_upcast::<P2>(2, up)
                        .webhook_public(),
                ],
            ))
            .build()
            .unwrap();
        let catalog = events.catalog();
        let types: Vec<_> = catalog.iter().map(|t| &*t.event_type).collect();
        assert_eq!(types, ["gadgets.gadget.updated", "widgets.widget.created"]);
        let g = &catalog[0];
        assert_eq!(
            (g.module, g.newest_version, g.webhook_public, g.activity),
            ("gadgets", 2, true, false)
        );
        assert_eq!(g.versions.len(), 2);
        let schema = serde_json::to_value(&g.versions[1].schema).unwrap();
        assert!(schema["properties"].get("name").is_some(), "{schema}");
        let schema1 = serde_json::to_value(&g.versions[0].schema).unwrap();
        assert!(schema1["properties"].get("title").is_some());
        assert!(catalog[1].activity);
    }

    #[test]
    fn upcast_error_messages_are_plain() {
        assert_eq!(UpcastError::new("no title").to_string(), "no title");
        let _ = json!({});
    }
}

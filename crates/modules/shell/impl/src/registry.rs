//! The shell registry: Inbox types, describers and condition checks (SV8a D4), and proposal
//! apply handlers (SV8b D3).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, OnceLock, PoisonError, RwLock};

use wrapt_core::principal::MODULES;
use wrapt_core::refs::Prefix;
use wrapt_shell_api::{
    ApplyHandler, CommentPolicy, ConditionCheck, InboxDescriber, InboxTypeSpec, Lifecycle,
};

/// Why a registry could not be built.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RegistryError {
    /// The id is not `<module>.<type>` in lower case snake case.
    #[error("inbox type id `{0}` is not `<module>.<type>`")]
    BadTypeId(String),
    /// The module part of the id is not one of the known module names.
    #[error("inbox type `{id}` names the unknown module `{module}`")]
    UnknownModule {
        /// The type id.
        id: String,
        /// Its module part.
        module: String,
    },
    /// Two specs share an id.
    #[error("inbox type `{0}` is registered twice")]
    DuplicateType(String),
    /// A condition type has no [`ConditionCheck`].
    #[error("condition type `{0}` has no condition check")]
    MissingCondition(String),
    /// A condition check names a type that is not a registered condition type.
    #[error("condition check for `{0}`, which is not a registered condition type")]
    OrphanCondition(String),
    /// A rate limit of 0 would drop every item.
    #[error("inbox type `{0}` has a rate limit of 0")]
    ZeroRateLimit(String),
    /// An event type (of a describer or a `resolve_on`) is not `module.entity.verb`.
    #[error("`{0}` is not an event type (`module.entity.verb`)")]
    BadEventType(String),
    /// A proposal kind does not match `<module>.<name>`.
    #[error("proposal kind `{0}` is not `<module>.<name>`")]
    BadProposalKind(String),
    /// A proposal kind names a module outside the fixed module list.
    #[error("proposal kind `{kind}` names unknown module `{module}`")]
    UnknownProposalModule {
        /// Registered kind.
        kind: String,
        /// Unknown module segment.
        module: String,
    },
    /// Two handlers have the same kind.
    #[error("proposal kind `{0}` is registered twice")]
    DuplicateProposalKind(String),
    /// The review service cannot propose its own writes.
    #[error("proposal kind `{0}` belongs to review")]
    ReviewHandler(String),
    /// Two comment policies for one prefix.
    #[error("a comment policy for prefix `{0}` is registered twice")]
    DuplicateCommentPolicy(String),
}

fn snake(s: &str) -> bool {
    let mut chars = s.chars();
    chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

fn is_event_type(s: &str) -> bool {
    let parts: Vec<&str> = s.split('.').collect();
    parts.len() == 3 && parts.iter().all(|p| snake(p))
}

/// A describer with the module that owns it (checked against the availability gate).
type OwnedDescriber = (&'static str, Arc<dyn InboxDescriber>);

/// A describer as registered: an explicit owner, or `None` for the event type's namespace.
type PendingDescriber = (Option<&'static str>, &'static str, Arc<dyn InboxDescriber>);

/// What the installed plugins add while the server runs.
#[derive(Default)]
struct Installed {
    types: BTreeMap<&'static str, InboxTypeSpec>,
    conditions: BTreeMap<&'static str, Arc<dyn ConditionCheck>>,
    apply_handlers: BTreeMap<&'static str, Arc<dyn ApplyHandler>>,
    comment_policies: BTreeMap<Prefix, Arc<dyn CommentPolicy>>,
}

/// Registered Inbox types, describers, condition checks and proposal handlers. Built once,
/// read by the consumers, services, jobs and HTTP layer. Only what installed plugins add changes
/// ([`set_plugins`](Self::set_plugins)).
#[derive(Clone)]
pub struct ShellRegistry {
    plugins: Arc<RwLock<Arc<Installed>>>,
    review_db: Arc<OnceLock<wrapt_db::Db>>,
    types: BTreeMap<&'static str, InboxTypeSpec>,
    describers: BTreeMap<&'static str, Vec<OwnedDescriber>>,
    conditions: BTreeMap<&'static str, Arc<dyn ConditionCheck>>,
    apply_handlers: BTreeMap<&'static str, Arc<dyn ApplyHandler>>,
    comment_policies: BTreeMap<Prefix, Arc<dyn CommentPolicy>>,
    kind_gate: Arc<OnceLock<KindGate>>,
    prefix_gate: Arc<OnceLock<PrefixGate>>,
    unavailable_policy: Arc<dyn CommentPolicy>,
}

/// Decides per entity prefix whether the module that owns it is enabled (the plugin runtime
/// gate for comment policies).
pub type PrefixGate = Arc<dyn Fn(Prefix) -> bool + Send + Sync>;

/// The comment policy of a module that is not enabled: it cannot decide, so nothing is asked of
/// the module and the comment is refused as unavailable.
struct UnavailablePolicy;

#[async_trait::async_trait]
impl CommentPolicy for UnavailablePolicy {
    async fn may_comment(
        &self,
        _cx: &wrapt_core::Ctx,
        _subject: &wrapt_shell_api::Target,
    ) -> Result<bool, wrapt_shell_api::ShellError> {
        Err(wrapt_shell_api::ShellError::Unavailable(
            "the module that owns this subject is not enabled".to_owned(),
        ))
    }
}

/// Decides per proposal kind whether it is creatable and applied (the plugin runtime gate).
pub type KindGate = Arc<dyn Fn(&str) -> bool + Send + Sync>;

impl std::fmt::Debug for ShellRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShellRegistry")
            .field("types", &self.types.keys().collect::<Vec<_>>())
            .field("describers", &self.describers.keys().collect::<Vec<_>>())
            .field("conditions", &self.conditions.keys().collect::<Vec<_>>())
            .field(
                "apply_handlers",
                &self.apply_handlers.keys().collect::<Vec<_>>(),
            )
            .finish()
    }
}

impl ShellRegistry {
    /// Installs the gate that withholds the handlers of kinds whose plugin is not enabled.
    pub fn set_kind_gate(&self, gate: KindGate) {
        let _ = self.kind_gate.set(gate);
    }

    pub(crate) fn bind_review_db(&self, db: &wrapt_db::Db) {
        let _ = self.review_db.set(db.clone());
    }

    fn installed(&self) -> Arc<Installed> {
        self.plugins
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Replaces what the installed plugins add: for each its module and its Inbox types, condition
    /// checks, proposal handlers and comment policies. The checks are those of
    /// [`ShellRegistryBuilder::build`], and all names must be the module's own; whose the prefix of
    /// a policy is, the caller has checked. A plugin that breaks a rule is left out as a whole, and
    /// the answer says why. Describers of a plugin run in its own program; here they count for
    /// nothing.
    pub fn set_plugins(
        &self,
        plugins: impl IntoIterator<Item = (&'static str, ShellRegistryBuilder)>,
    ) -> Vec<RegistryError> {
        let mut all = Installed::default();
        let mut problems = Vec::new();
        for (module, builder) in plugins {
            let parts = match builder.check(&|name| name == module) {
                Ok(parts) => parts,
                Err(problem) => {
                    problems.push(problem);
                    continue;
                }
            };
            // The names begin with the module, so only one that this server contains, or a second
            // plugin with the same module, can have them already.
            let taken = parts
                .types
                .keys()
                .find(|id| self.types.contains_key(*id) || all.types.contains_key(*id))
                .map(|id| RegistryError::DuplicateType((*id).to_owned()))
                .or_else(|| {
                    let mut kinds = parts.apply_handlers.keys();
                    kinds
                        .find(|kind| {
                            self.apply_handlers.contains_key(*kind)
                                || all.apply_handlers.contains_key(*kind)
                        })
                        .map(|kind| RegistryError::DuplicateProposalKind((*kind).to_owned()))
                })
                .or_else(|| {
                    let mut prefixes = parts.comment_policies.keys();
                    prefixes
                        .find(|prefix| {
                            self.comment_policies.contains_key(prefix)
                                || all.comment_policies.contains_key(prefix)
                        })
                        .map(|p| RegistryError::DuplicateCommentPolicy(p.as_str().to_owned()))
                });
            if let Some(problem) = taken {
                problems.push(problem);
                continue;
            }
            all.types.extend(parts.types);
            all.conditions.extend(parts.conditions);
            all.apply_handlers.extend(parts.apply_handlers);
            all.comment_policies.extend(parts.comment_policies);
        }
        *self.plugins.write().unwrap_or_else(PoisonError::into_inner) = Arc::new(all);
        problems
    }

    /// The comment policy registered for subjects with `prefix`, if any.
    #[must_use]
    pub fn comment_policy(&self, prefix: Prefix) -> Option<Arc<dyn CommentPolicy>> {
        let Some(policy) = self.comment_policies.get(&prefix) else {
            // The policy of an installed plugin says itself when the plugin is off.
            return self.installed().comment_policies.get(&prefix).cloned();
        };
        // A subject of a module that is not enabled is retained data: the module is not asked.
        if self.prefix_gate.get().is_some_and(|gate| !gate(prefix)) {
            return Some(self.unavailable_policy.clone());
        }
        Some(policy.clone())
    }

    /// Installs the gate that withholds the comment policies of modules that are not enabled.
    pub fn set_prefix_gate(&self, gate: PrefixGate) {
        let _ = self.prefix_gate.set(gate);
    }

    /// Whether the module that owns name `name` (`module.rest`) is enabled; true with no gate.
    fn name_available(&self, name: &str) -> bool {
        self.kind_gate.get().is_none_or(|gate| gate(name))
    }

    /// Whether the condition type `type_id` is registered but its module is not enabled, so its
    /// check must not run.
    #[must_use]
    pub fn condition_gated(&self, type_id: &str) -> bool {
        (self.conditions.contains_key(type_id) || self.installed().conditions.contains_key(type_id))
            && !self.name_available(type_id)
    }

    /// A builder with nothing registered.
    #[must_use]
    pub fn builder() -> ShellRegistryBuilder {
        ShellRegistryBuilder::default()
    }

    /// The spec of a registered type.
    #[must_use]
    pub fn spec(&self, type_id: &str) -> Option<InboxTypeSpec> {
        let own = self.types.get(type_id).copied();
        own.or_else(|| self.installed().types.get(type_id).copied())
    }

    /// The spec of a type that belongs to `module`. A plugin that is a program of its own may raise
    /// items of these types and of no other.
    #[must_use]
    pub fn spec_of(&self, module: &str, type_id: &str) -> Option<InboxTypeSpec> {
        self.spec(type_id)
            .filter(|_| type_id.split('.').next() == Some(module))
    }

    /// Every registered type: the server's own by id, then those of installed plugins.
    pub fn specs(&self) -> impl Iterator<Item = InboxTypeSpec> {
        let mut all: Vec<InboxTypeSpec> = self.types.values().copied().collect();
        all.extend(self.installed().types.values());
        all.into_iter()
    }

    /// The describers registered for `event_type`, in registration order.
    pub fn describers_for(
        &self,
        event_type: &str,
    ) -> impl Iterator<Item = &Arc<dyn InboxDescriber>> {
        // A describer of a module that is not enabled describes nothing, even for an event type
        // another module owns (`graph.user.mentioned`, `comments.comment.created`).
        self.describers
            .get(event_type)
            .into_iter()
            .flatten()
            .filter(|(owner, _)| self.name_available(owner))
            .map(|(_, describer)| describer)
    }

    /// The condition check of a condition type.
    #[must_use]
    pub fn condition(&self, type_id: &str) -> Option<Arc<dyn ConditionCheck>> {
        if !self.name_available(type_id) {
            return None;
        }
        let own = self.conditions.get(type_id).cloned();
        own.or_else(|| self.installed().conditions.get(type_id).cloned())
    }

    /// The handler of a registered proposal kind.
    #[must_use]
    pub fn apply_handler(&self, kind: &str) -> Option<Arc<dyn ApplyHandler>> {
        // A kind of a plugin that is not enabled has no handler: it cannot be proposed or applied.
        if self.kind_gate.get().is_some_and(|gate| !gate(kind)) {
            return None;
        }
        let own = self.apply_handlers.get(kind).cloned();
        own.or_else(|| self.installed().apply_handlers.get(kind).cloned())
    }

    /// The kinds of the server's own proposal handlers, sorted.
    #[must_use]
    pub fn apply_handler_kinds(&self) -> Vec<&'static str> {
        self.apply_handlers.keys().copied().collect()
    }

    /// Every event type some describer or `resolve_on` listens for, without duplicates.
    #[must_use]
    pub fn event_types(&self) -> Vec<&'static str> {
        let mut all: BTreeSet<&'static str> = self.describers.keys().copied().collect();
        for spec in self.types.values() {
            all.extend(spec.resolve_on.iter().copied());
        }
        all.into_iter().collect()
    }

    /// The server's own types whose `resolve_on` names `event_type`. The program of a plugin reads
    /// the events for its types itself.
    pub fn resolved_by<'a>(
        &'a self,
        event_type: &'a str,
    ) -> impl Iterator<Item = &'a InboxTypeSpec> {
        self.types
            .values()
            .filter(move |s| s.resolve_on.contains(&event_type))
    }
}

/// Registrations that passed the checks.
struct Checked {
    types: BTreeMap<&'static str, InboxTypeSpec>,
    describers: BTreeMap<&'static str, Vec<OwnedDescriber>>,
    conditions: BTreeMap<&'static str, Arc<dyn ConditionCheck>>,
    apply_handlers: BTreeMap<&'static str, Arc<dyn ApplyHandler>>,
    comment_policies: BTreeMap<Prefix, Arc<dyn CommentPolicy>>,
}

/// Collects registrations; [`build`](Self::build) checks them.
#[derive(Default)]
pub struct ShellRegistryBuilder {
    pub(crate) review_db: Arc<OnceLock<wrapt_db::Db>>,
    types: Vec<InboxTypeSpec>,
    describers: Vec<PendingDescriber>,
    conditions: Vec<(&'static str, Arc<dyn ConditionCheck>)>,
    apply_handlers: Vec<Arc<dyn ApplyHandler>>,
    comment_policies: Vec<(Prefix, Arc<dyn CommentPolicy>)>,
}

impl ShellRegistryBuilder {
    /// Registers the comment policy for subjects with `prefix`; [`build`](Self::build) refuses a
    /// second policy for one prefix.
    #[must_use]
    pub fn comment_policy(mut self, prefix: Prefix, policy: Arc<dyn CommentPolicy>) -> Self {
        self.comment_policies.push((prefix, policy));
        self
    }

    /// Registers a proposal handler; [`build`](Self::build) validates its kind and module.
    #[must_use]
    pub fn apply_handler(mut self, handler: Arc<dyn ApplyHandler>) -> Self {
        self.apply_handlers.push(handler);
        self
    }

    /// Registers an Inbox type.
    #[must_use]
    pub fn inbox_type(mut self, spec: InboxTypeSpec) -> Self {
        self.types.push(spec);
        self
    }

    /// Registers a describer for events of `event_type`, owned by the module that owns the event
    /// type's namespace. A describer of a shared event type uses [`describer_of`](Self::describer_of).
    #[must_use]
    pub fn describer(
        mut self,
        event_type: &'static str,
        describer: Arc<dyn InboxDescriber>,
    ) -> Self {
        self.describers.push((None, event_type, describer));
        self
    }

    /// Registers a describer for events of `event_type` that belongs to module `owner`: it runs
    /// only while `owner` is enabled, whichever module's namespace the event type is in.
    #[must_use]
    pub fn describer_of(
        mut self,
        owner: &'static str,
        event_type: &'static str,
        describer: Arc<dyn InboxDescriber>,
    ) -> Self {
        self.describers.push((Some(owner), event_type, describer));
        self
    }

    /// Registers the condition check of a condition type.
    #[must_use]
    pub fn condition(mut self, type_id: &'static str, check: Arc<dyn ConditionCheck>) -> Self {
        self.conditions.push((type_id, check));
        self
    }

    /// Checks every registration and builds the registry.
    ///
    /// # Errors
    /// The first [`RegistryError`] found: a bad or duplicate id, an unknown module, a
    /// condition type without a check (or a check without a condition type), a rate limit of 0
    /// or an event type that is not `module.entity.verb`. Proposal handlers must have unique
    /// kinds matching `^[a-z][a-z0-9]*\.[a-z][a-z0-9_]*$`, in a known module (built-in or a registered plugin module) other than `review`.
    pub fn build(self) -> Result<ShellRegistry, RegistryError> {
        let review_db = self.review_db.clone();
        let parts = self.check(&|module| {
            // A registered plugin module (`plugins` owns the forward of a service plugin's write
            // tool call, PL8 A2) is as good as a built-in one.
            MODULES.contains(&module)
                || wrapt_core::principal::registered_plugin_modules().contains(&module)
        })?;
        Ok(ShellRegistry {
            plugins: Arc::default(),
            review_db,
            kind_gate: Arc::new(OnceLock::new()),
            prefix_gate: Arc::new(OnceLock::new()),
            unavailable_policy: Arc::new(UnavailablePolicy),
            comment_policies: parts.comment_policies,
            types: parts.types,
            describers: parts.describers,
            conditions: parts.conditions,
            apply_handlers: parts.apply_handlers,
        })
    }

    /// Checks the registrations. `known` says which modules their names may begin with.
    fn check(self, known: &dyn Fn(&str) -> bool) -> Result<Checked, RegistryError> {
        let mut apply_handlers = BTreeMap::new();
        for handler in self.apply_handlers {
            let kind = handler.kind();
            let Some((module, name)) = kind.split_once('.') else {
                return Err(RegistryError::BadProposalKind(kind.to_owned()));
            };
            // Only the module of a plugin can have a `_`.
            let fits = !module.contains('_') || known(module);
            if !snake(module) || !fits || !snake(name) {
                return Err(RegistryError::BadProposalKind(kind.to_owned()));
            }
            if !known(module) {
                return Err(RegistryError::UnknownProposalModule {
                    kind: kind.to_owned(),
                    module: module.to_owned(),
                });
            }
            if module == "review" {
                return Err(RegistryError::ReviewHandler(kind.to_owned()));
            }
            if apply_handlers.insert(kind, handler).is_some() {
                return Err(RegistryError::DuplicateProposalKind(kind.to_owned()));
            }
        }
        let mut types = BTreeMap::new();
        for spec in self.types {
            let Some((module, name)) = spec.id.split_once('.') else {
                return Err(RegistryError::BadTypeId(spec.id.to_owned()));
            };
            if !snake(module) || !snake(name) {
                return Err(RegistryError::BadTypeId(spec.id.to_owned()));
            }
            if !known(module) {
                return Err(RegistryError::UnknownModule {
                    id: spec.id.to_owned(),
                    module: module.to_owned(),
                });
            }
            if spec.rate_limit_per_hour == 0 {
                return Err(RegistryError::ZeroRateLimit(spec.id.to_owned()));
            }
            for event_type in spec.resolve_on {
                if !is_event_type(event_type) {
                    return Err(RegistryError::BadEventType((*event_type).to_owned()));
                }
            }
            if types.insert(spec.id, spec).is_some() {
                return Err(RegistryError::DuplicateType(spec.id.to_owned()));
            }
        }
        let mut conditions = BTreeMap::new();
        for (type_id, check) in self.conditions {
            let is_condition = types
                .get(type_id)
                .is_some_and(|s| s.lifecycle == Lifecycle::Condition);
            if !is_condition {
                return Err(RegistryError::OrphanCondition(type_id.to_owned()));
            }
            conditions.insert(type_id, check);
        }
        for spec in types.values() {
            if spec.lifecycle == Lifecycle::Condition && !conditions.contains_key(spec.id) {
                return Err(RegistryError::MissingCondition(spec.id.to_owned()));
            }
        }
        let mut describers: BTreeMap<&'static str, Vec<OwnedDescriber>> = BTreeMap::new();
        for (owner, event_type, describer) in self.describers {
            if !is_event_type(event_type) {
                return Err(RegistryError::BadEventType(event_type.to_owned()));
            }
            let owner = owner.unwrap_or_else(|| event_type.split('.').next().unwrap_or(event_type));
            describers
                .entry(event_type)
                .or_default()
                .push((owner, describer));
        }
        let mut comment_policies = BTreeMap::new();
        for (prefix, policy) in self.comment_policies {
            if comment_policies.insert(prefix, policy).is_some() {
                return Err(RegistryError::DuplicateCommentPolicy(
                    prefix.as_str().to_owned(),
                ));
            }
        }
        Ok(Checked {
            types,
            describers,
            conditions,
            apply_handlers,
            comment_policies,
        })
    }
}

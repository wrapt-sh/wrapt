//! The caller of a request, by value.
//!
//! Wrapt decides who calls; the plugin decides with the same rules what that caller may see and
//! do. So everything those rules read travels, and nothing is summarized. The structs below are
//! filled by taking [`Principal`], [`AgentScope`] and [`Actor`] apart field by field: a field that
//! is added there and not carried here does not compile.
//!
//! Three things differ from the types in memory:
//!
//! * **Names instead of bits.** Data classes, modules and toolsets of plugins get their place in
//!   memory in the order in which a program registers them. They travel by name, and the receiver
//!   registers a name it has not seen.
//! * **An unknown limit is refused, an unknown grant is left out.** Wrapt and the plugin have their
//!   own release cycles. A field, a version or a write policy the receiver does not know could mean
//!   "not this", so the whole call is refused. A scope or a data class it does not know only gives
//!   access to something it does not have, so it is dropped.
//! * **Only Wrapt can write one.** The text carries a tag made with a key that never leaves the
//!   server. The plugin receives it inside a signed request and hands it back when it asks Wrapt
//!   something for this caller; it cannot make one for somebody else.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::actor::{Actor, AgentInfo, AgentKind};
use wrapt_core::auth::Authenticated;
pub use wrapt_core::ctx::Credential;
use wrapt_core::ctx::Origin;
use wrapt_core::id::{CorrelationId, GrantId, RequestId, UserId};
use wrapt_core::principal::{
    AgentScope, DataClass, LimitedEntity, ModuleOff, PolicyKey, PolicyMode, Principal,
    PrincipalKind, ProjectSet, ResourceLimit, Role, Scope, ScopeSet, WritePolicies,
    register_plugin_data_class, register_plugin_module,
};
use wrapt_core::refs::Ref;
use wrapt_core::time::{Clock, Timestamp};

use crate::sign::StartKey;

/// The version of the document below.
pub const VERSION: u32 = 0;

/// How long a caller is valid.
pub const VALID_SECONDS: i64 = 30;
/// How long after that Wrapt still exchanges it for a fresh one. Wrapt checks again what the caller
/// may do, so this only bounds how long an old text is of any use.
pub const RENEWABLE_SECONDS: i64 = 600;

/// Why a caller was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CallerError {
    /// It is not a sealed caller, or it was changed.
    #[error("the caller is not signed by Wrapt")]
    Seal,
    /// It is too old.
    #[error("the caller is no longer valid")]
    Expired,
    /// It was made for another plugin.
    #[error("the caller was made for another plugin")]
    Plugin,
    /// It has a version, a field or a name this program does not know.
    #[error("the caller has a form this program does not know: {0}")]
    Unknown(String),
}

/// Who a call is for.
#[derive(Debug, Clone, PartialEq)]
pub struct Caller {
    /// What access is decided with.
    pub principal: Arc<Principal>,
    /// Who acts.
    pub actor: Actor,
    /// The id of the request.
    pub request_id: RequestId,
    /// What groups everything that follows from one action.
    pub correlation_id: CorrelationId,
    /// When the answer is no longer needed.
    pub deadline: Option<Timestamp>,
    /// The credential, when the call began as a request with one.
    pub credential: Option<Credential>,
    /// When they asked for something. `None`: the plugin or a job of Wrapt named them, for work
    /// that nobody waits for. See [`is_asking`](Self::is_asking).
    pub asked_at: Option<Timestamp>,
}

impl Caller {
    /// The caller of a context. Whoever a context is for asks only when it says that a request
    /// began it. Wrapt's worker also makes contexts, hours after somebody caused the work, and
    /// then that person is named.
    #[must_use]
    pub fn of(cx: &Ctx) -> Self {
        let began = cx.origin().cloned().unwrap_or_default();
        Self {
            principal: Arc::new(cx.principal().clone()),
            actor: cx.actor().clone(),
            request_id: cx.request_id(),
            correlation_id: cx.correlation_id(),
            deadline: cx.deadline(),
            credential: began.credential,
            asked_at: began.asked_at,
        }
    }

    /// The caller of an authenticated request.
    #[must_use]
    pub fn of_request(who: &Authenticated, request_id: RequestId, now: Timestamp) -> Self {
        Self {
            principal: who.principal.clone(),
            actor: who.actor(),
            request_id,
            correlation_id: CorrelationId::from(request_id),
            deadline: None,
            credential: Some(Credential {
                id: who.credential_id,
                fingerprint: who.access_fingerprint.clone(),
            }),
            asked_at: Some(now),
        }
    }

    /// Whether somebody waits for the plugin at `now`: they sent the request themselves, and not
    /// long ago. A plugin can exchange a text again and again, so without the second condition one
    /// request would let it speak for that person for ever.
    #[must_use]
    pub fn is_asking(&self, now: Timestamp) -> bool {
        self.asked_at.is_some_and(|at| {
            now.as_jiff().as_second() - at.as_jiff().as_second() <= RENEWABLE_SECONDS
        })
    }

    /// The context the plugin's code works with.
    ///
    /// # Errors
    /// The actor and the principal name different users.
    pub fn ctx(&self, clock: Arc<dyn Clock>) -> Result<Ctx, CallerError> {
        let mut builder = Ctx::builder(self.actor.clone(), self.principal.clone(), clock)
            .request_id(self.request_id)
            .correlation_id(self.correlation_id)
            .origin(Origin {
                credential: self.credential.clone(),
                asked_at: self.asked_at,
            });
        if let Some(deadline) = self.deadline {
            builder = builder.deadline(deadline);
        }
        builder
            .build()
            .map_err(|e| CallerError::Unknown(e.to_string()))
    }

    /// The caller as the HTTP layer of a module expects it.
    #[must_use]
    pub fn authenticated(&self) -> Authenticated {
        let (credential_id, access_fingerprint) = self
            .credential
            .clone()
            .map_or_else(|| (Uuid::nil(), String::new()), |c| (c.id, c.fingerprint));
        Authenticated {
            principal: self.principal.clone(),
            credential_id,
            access_fingerprint,
            csrf_token: None,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Sealed {
    version: u32,
    plugin: String,
    expires: i64,
    principal: WirePrincipal,
    actor: WireActor,
    request_id: RequestId,
    correlation_id: CorrelationId,
    deadline: Option<Timestamp>,
    credential: Option<Credential>,
    asked_at: Option<Timestamp>,
}

/// Only the version, read first: a newer document may differ in everything else.
#[derive(Deserialize)]
struct Version {
    version: u32,
}

/// What a person may see and do, for a plugin that has to know it of somebody who is not the
/// caller, such as the people who are told about a change. It is not signed: handing it back to
/// Wrapt opens nothing.
#[derive(Serialize)]
#[serde(transparent)]
pub struct Rights(WirePrincipal);

impl Rights {
    /// The rights of `principal`.
    #[must_use]
    pub fn of(principal: &Principal) -> Self {
        Self(principal.into())
    }

    /// The principal in a document, to decide with.
    ///
    /// # Errors
    /// It has a field this program does not know, which could take a right away.
    pub fn read(document: serde_json::Value) -> Result<Principal, CallerError> {
        // Not by `wrapt_core::wire`, as below.
        serde_json::from_value::<WirePrincipal>(document)
            .map_err(|e| CallerError::Unknown(e.to_string()))?
            .into_principal()
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WirePrincipal {
    user_id: UserId,
    role: Role,
    principal_ids: Vec<Uuid>,
    data_classes: Vec<String>,
    scopes: Option<Vec<String>>,
    agent: Option<WireAgent>,
    kind: PrincipalKind,
    auth_time: Option<Timestamp>,
    onboarding_pending: bool,
    projects: WireProjects,
    modules_off: Vec<WireModuleOff>,
    plugin_id: Option<String>,
    came_through: Vec<String>,
    sources_off: Option<Vec<String>>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum WireProjects {
    Unscoped,
    All,
    List(Vec<Uuid>),
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WireModuleOff {
    module: String,
    project: Uuid,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WireAgent {
    grant_id: GrantId,
    subject: Ref,
    toolsets: BTreeSet<String>,
    tools: Option<Vec<String>>,
    policies: BTreeMap<String, WirePolicy>,
    resource_limit: Option<Vec<WireEntity>>,
    sandbox: Option<String>,
    expires_at: Timestamp,
    project: Option<Uuid>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum WirePolicy {
    Direct,
    /// The bound in thousandths.
    DirectAbove(u16),
    Review,
    Deny,
    RecordOnly,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WireEntity {
    module: String,
    id: Uuid,
    reference: Ref,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum WireActor {
    User {
        user_id: UserId,
    },
    Agent {
        user_id: UserId,
        kind: AgentKind,
        reference: Ref,
        grant_id: GrantId,
        provider: String,
    },
    Integration {
        user_id: UserId,
        integration: String,
    },
    System {
        user_id: UserId,
        component: String,
    },
}

impl From<&Actor> for WireActor {
    fn from(actor: &Actor) -> Self {
        match actor.clone() {
            Actor::User { user_id } => Self::User { user_id },
            Actor::Agent {
                user_id,
                agent:
                    AgentInfo {
                        kind,
                        reference,
                        grant_id,
                        provider,
                    },
            } => Self::Agent {
                user_id,
                kind,
                reference,
                grant_id,
                provider,
            },
            Actor::Integration {
                user_id,
                integration,
            } => Self::Integration {
                user_id,
                integration,
            },
            Actor::System { user_id, component } => Self::System { user_id, component },
        }
    }
}

impl From<WireActor> for Actor {
    fn from(actor: WireActor) -> Self {
        match actor {
            WireActor::User { user_id } => Self::User { user_id },
            WireActor::Agent {
                user_id,
                kind,
                reference,
                grant_id,
                provider,
            } => Self::Agent {
                user_id,
                agent: AgentInfo {
                    kind,
                    reference,
                    grant_id,
                    provider,
                },
            },
            WireActor::Integration {
                user_id,
                integration,
            } => Self::Integration {
                user_id,
                integration,
            },
            WireActor::System { user_id, component } => Self::System { user_id, component },
        }
    }
}

impl From<&Principal> for WirePrincipal {
    fn from(principal: &Principal) -> Self {
        let Principal {
            user_id,
            role,
            principal_ids,
            data_classes,
            scopes,
            agent,
            kind,
            auth_time,
            onboarding_pending,
            projects,
            modules_off,
            plugin_id,
            came_through,
            sources_off,
        } = principal;
        Self {
            user_id: *user_id,
            role: *role,
            principal_ids: principal_ids.clone(),
            data_classes: data_classes.iter().map(|c| c.to_string()).collect(),
            scopes: scopes
                .as_ref()
                .map(|s| s.iter().map(ToString::to_string).collect()),
            agent: agent.as_ref().map(WireAgent::from),
            kind: *kind,
            auth_time: *auth_time,
            onboarding_pending: *onboarding_pending,
            projects: match projects {
                ProjectSet::Unscoped => WireProjects::Unscoped,
                ProjectSet::All => WireProjects::All,
                ProjectSet::List(ids) => WireProjects::List(ids.clone()),
            },
            modules_off: modules_off
                .iter()
                .map(|ModuleOff { module, project }| WireModuleOff {
                    module: module.clone(),
                    project: *project,
                })
                .collect(),
            plugin_id: plugin_id.clone(),
            came_through: came_through.clone(),
            sources_off: sources_off.clone(),
        }
    }
}

impl WirePrincipal {
    fn into_principal(self) -> Result<Principal, CallerError> {
        Ok(Principal {
            user_id: self.user_id,
            role: self.role,
            principal_ids: self.principal_ids,
            data_classes: self
                .data_classes
                .iter()
                .filter_map(|c| data_class(c))
                .collect(),
            scopes: self
                .scopes
                .map(|s| s.iter().filter_map(|s| scope(s)).collect::<ScopeSet>()),
            agent: self.agent.map(WireAgent::into_scope).transpose()?,
            kind: self.kind,
            auth_time: self.auth_time,
            onboarding_pending: self.onboarding_pending,
            projects: match self.projects {
                WireProjects::Unscoped => ProjectSet::Unscoped,
                WireProjects::All => ProjectSet::All,
                WireProjects::List(ids) => ProjectSet::List(ids),
            },
            modules_off: self
                .modules_off
                .into_iter()
                .map(|m| ModuleOff {
                    module: m.module,
                    project: m.project,
                })
                .collect(),
            plugin_id: self.plugin_id,
            came_through: self.came_through,
            sources_off: self.sources_off,
        })
    }
}

impl From<&AgentScope> for WireAgent {
    fn from(agent: &AgentScope) -> Self {
        let AgentScope {
            grant_id,
            subject,
            toolsets,
            tools,
            policies,
            resource_limit,
            sandbox,
            expires_at,
            project,
        } = agent;
        Self {
            grant_id: *grant_id,
            subject: subject.clone(),
            toolsets: toolsets.clone(),
            tools: tools.clone(),
            policies: policies
                .iter()
                .map(|(key, mode)| {
                    let mode = match mode {
                        PolicyMode::Direct => WirePolicy::Direct,
                        PolicyMode::DirectAbove { min_confidence } => {
                            WirePolicy::DirectAbove(min_confidence.thousandths())
                        }
                        PolicyMode::Review => WirePolicy::Review,
                        PolicyMode::Deny => WirePolicy::Deny,
                        PolicyMode::RecordOnly => WirePolicy::RecordOnly,
                    };
                    (key.to_string(), mode)
                })
                .collect(),
            resource_limit: resource_limit.as_ref().map(|limit| {
                limit
                    .entities()
                    .map(
                        |LimitedEntity {
                             module,
                             id,
                             reference,
                         }| WireEntity {
                            module: module.clone(),
                            id: *id,
                            reference: reference.clone(),
                        },
                    )
                    .collect()
            }),
            sandbox: sandbox.clone(),
            expires_at: *expires_at,
            project: *project,
        }
    }
}

impl WireAgent {
    fn into_scope(self) -> Result<AgentScope, CallerError> {
        let mut policies = WritePolicies::new();
        for (key, mode) in self.policies {
            let key = if key == "*" {
                PolicyKey::Any
            } else {
                let known = scope(&key);
                PolicyKey::Scope(
                    known.ok_or_else(|| CallerError::Unknown(format!("write policy `{key}`")))?,
                )
            };
            let mode = match mode {
                WirePolicy::Direct => PolicyMode::Direct,
                WirePolicy::DirectAbove(bound) => PolicyMode::DirectAbove {
                    min_confidence: wrapt_core::principal::Confidence::from_thousandths(bound)
                        .ok_or_else(|| CallerError::Unknown(format!("confidence {bound}")))?,
                },
                WirePolicy::Review => PolicyMode::Review,
                WirePolicy::Deny => PolicyMode::Deny,
                WirePolicy::RecordOnly => PolicyMode::RecordOnly,
            };
            policies = policies.with(key, mode);
        }
        Ok(AgentScope {
            grant_id: self.grant_id,
            subject: self.subject,
            toolsets: self.toolsets,
            tools: self.tools,
            policies,
            resource_limit: self.resource_limit.map(|entities| {
                ResourceLimit::new(entities.into_iter().map(|e| LimitedEntity {
                    module: e.module,
                    id: e.id,
                    reference: e.reference,
                }))
            }),
            sandbox: self.sandbox,
            expires_at: self.expires_at,
            project: self.project,
        })
    }
}

/// The data class of this name; a plugin's class that this program has not seen is registered.
/// `None`: the name cannot be one here.
fn data_class(name: &str) -> Option<DataClass> {
    name.parse()
        .ok()
        .or_else(|| register_plugin_data_class(name).ok())
}

/// The scope of this text; the names of plugins in it are registered as for [`data_class`].
fn scope(text: &str) -> Option<Scope> {
    text.parse::<Scope>().ok().or_else(|| {
        let (first, rest) = text.split_once(':')?;
        if first == "dc" {
            register_plugin_data_class(rest).ok()?;
        } else {
            register_plugin_module(first).ok()?;
        }
        text.parse().ok()
    })
}

/// Writes callers for one plugin and reads those it hands back. Only the server has one.
#[derive(Debug, Clone)]
pub struct Sealer {
    key: StartKey,
    plugin: String,
}

impl Sealer {
    /// A sealer with a new key.
    #[must_use]
    pub fn new(plugin: impl Into<String>) -> Self {
        Self {
            key: StartKey::generate(),
            plugin: plugin.into(),
        }
    }

    /// `<document>.<tag>`: the caller as the header carries it.
    #[must_use]
    pub fn seal(&self, caller: &Caller, now: Timestamp) -> String {
        let Caller {
            principal,
            actor,
            request_id,
            correlation_id,
            deadline,
            credential,
            asked_at,
        } = caller;
        let document = Sealed {
            version: VERSION,
            plugin: self.plugin.clone(),
            expires: now.as_jiff().as_second() + VALID_SECONDS,
            principal: principal.as_ref().into(),
            actor: actor.into(),
            request_id: *request_id,
            correlation_id: *correlation_id,
            deadline: *deadline,
            credential: credential.clone(),
            asked_at: *asked_at,
        };
        let body = serde_json::to_vec(&document)
            .unwrap_or_else(|_| unreachable!("every map in the document has text keys"));
        let tag = self.key.mac(&[&body]);
        format!("{}.{tag}", URL_SAFE_NO_PAD.encode(body))
    }

    /// The caller of a text this sealer wrote.
    ///
    /// # Errors
    /// The text was changed, is too old or belongs to another plugin.
    pub fn open(&self, text: &str, now: Timestamp) -> Result<Caller, CallerError> {
        self.open_within(text, now, 0)
    }

    /// Like [`open`](Self::open) for a text that may be up to [`RENEWABLE_SECONDS`] too old. What
    /// it says was true once: the server decides again before it seals a fresh one.
    ///
    /// # Errors
    /// As [`open`](Self::open).
    pub fn open_to_renew(&self, text: &str, now: Timestamp) -> Result<Caller, CallerError> {
        self.open_within(text, now, RENEWABLE_SECONDS)
    }

    fn open_within(&self, text: &str, now: Timestamp, grace: i64) -> Result<Caller, CallerError> {
        let (body, tag) = split(text)?;
        if !self.key.verify(&[&body], tag) {
            return Err(CallerError::Seal);
        }
        parse(&body, &self.plugin, now, grace)
    }
}

/// The caller of a text that came in a signed request. The plugin cannot check the tag; the
/// request's signature covers the text.
///
/// # Errors
/// The text has a form this program does not know, is too old or belongs to another plugin.
pub fn read(text: &str, plugin: &str, now: Timestamp) -> Result<Caller, CallerError> {
    parse(&split(text)?.0, plugin, now, 0)
}

fn split(text: &str) -> Result<(Vec<u8>, &str), CallerError> {
    let (body, tag) = text.split_once('.').ok_or(CallerError::Seal)?;
    let body = URL_SAFE_NO_PAD
        .decode(body)
        .map_err(|_| CallerError::Seal)?;
    Ok((body, tag))
}

fn parse(body: &[u8], plugin: &str, now: Timestamp, grace: i64) -> Result<Caller, CallerError> {
    let unknown = |e: serde_json::Error| CallerError::Unknown(e.to_string());
    let Version { version } = serde_json::from_slice(body).map_err(unknown)?;
    if version != VERSION {
        return Err(CallerError::Unknown(format!("version {version}")));
    }
    // Not by `wrapt_core::wire`: a field that this program does not know may take a right away.
    let sealed: Sealed = serde_json::from_slice(body).map_err(unknown)?;
    if sealed.plugin != plugin {
        return Err(CallerError::Plugin);
    }
    if sealed.expires + grace < now.as_jiff().as_second() {
        return Err(CallerError::Expired);
    }
    Ok(Caller {
        principal: Arc::new(sealed.principal.into_principal()?),
        actor: sealed.actor.into(),
        request_id: sealed.request_id,
        correlation_id: sealed.correlation_id,
        deadline: sealed.deadline,
        credential: sealed.credential,
        asked_at: sealed.asked_at,
    })
}

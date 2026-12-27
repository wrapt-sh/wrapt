//! Authorization of subscriptions (KR8 plan D10): which topics a principal may subscribe to.
//!
//! The connection asks a [`SubscriptionAuthorizer`] about a batch of `(id, topic)` pairs (a
//! `hello`'s subscriptions, a single `sub`, or every subscription again after the principal
//! changed). The answer has one [`Decision`] per topic, in order, or a transient
//! [`AuthzError`] for the whole batch (the connection then closes with `1013` instead of
//! answering). [`GraphAuthorizer`] is the production implementation; tests of the connection
//! use their own.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use futures_util::future::BoxFuture;
use wrapt_authz::module_readable;
use wrapt_core::Ctx;
use wrapt_core::actor::Actor;
use wrapt_core::principal::Principal;
use wrapt_core::refs::Ref;
use wrapt_core::time::Clock;
use wrapt_db::{Db, Tx};
use wrapt_graph::{Graph, ResolveState};

use crate::hub::SubId;
use crate::protocol::ErrorCode;
use crate::registry::RealtimeRegistry;
use crate::topic::Topic;

/// The answer for one topic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// Register the subscription.
    Allow,
    /// Register the subscription under this canonical topic instead of the one asked for (a
    /// `project:<slug>` becomes `project:<id>`, so a rename does not break it).
    AllowAs(Topic),
    /// Refuse it: the connection sends `error {sub, code, message}`.
    Reject {
        /// The error code.
        code: ErrorCode,
        /// A hint for the client (for example the canonical ref).
        message: Option<String>,
    },
}

impl Decision {
    fn reject(code: ErrorCode) -> Self {
        Self::Reject {
            code,
            message: None,
        }
    }

    fn reject_with(code: ErrorCode, message: impl Into<String>) -> Self {
        Self::Reject {
            code,
            message: Some(message.into()),
        }
    }

    /// Whether the subscription is allowed.
    #[must_use]
    pub const fn is_allowed(&self) -> bool {
        matches!(self, Self::Allow | Self::AllowAs(_))
    }
}

/// Why a batch could not be decided.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AuthzError {
    /// A transient failure (the database is unavailable). The connection closes with `1013`.
    #[error("authorization is temporarily unavailable: {0}")]
    Unavailable(String),
}

/// When the decision is made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthorizeMode {
    /// A new subscription (`hello` or `sub`).
    Subscribe,
    /// Subscriptions that exist already, judged again after the principal changed (D11): a ref
    /// that has become an alias or a merged loser since it was subscribed is kept (it receives
    /// no further events) instead of being refused as non-canonical.
    Reauthorize,
}

/// Looks a project up for the `project:<slug>` topic (ADR-0112 "Realtime"). The realtime crate
/// sits below the projects service, so the app adapts the registry's directory to this trait.
pub trait ProjectTopics: Send + Sync + std::fmt::Debug {
    /// The id of the project named by `key` (a slug, an old slug or a UUID), `None` when there
    /// is none.
    ///
    /// # Errors
    /// [`AuthzError::Unavailable`] when the registry cannot answer now.
    fn find<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<Option<uuid::Uuid>, AuthzError>>;
}

/// Decides subscriptions. Object-safe, so the connection takes it as a trait object.
pub trait SubscriptionAuthorizer: Send + Sync {
    /// One decision per entry of `topics`, in order.
    ///
    /// # Errors
    /// [`AuthzError::Unavailable`] when the batch cannot be decided now.
    fn authorize<'a>(
        &'a self,
        principal: &'a Principal,
        topics: &'a [(SubId, Topic)],
        mode: AuthorizeMode,
    ) -> BoxFuture<'a, Result<Vec<Decision>, AuthzError>>;
}

/// The authorizer over the graph and the collection registry.
#[derive(Debug)]
pub struct GraphAuthorizer {
    db: Db,
    graph: Graph,
    registry: Arc<RealtimeRegistry>,
    clock: Arc<dyn Clock>,
    resolves: AtomicUsize,
    projects: Option<Arc<dyn ProjectTopics>>,
}

impl GraphAuthorizer {
    /// An authorizer that resolves refs through `graph` on `db`.
    #[must_use]
    pub fn new(
        db: Db,
        graph: Graph,
        registry: Arc<RealtimeRegistry>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self {
            db,
            graph,
            registry,
            clock,
            resolves: AtomicUsize::new(0),
            projects: None,
        }
    }

    /// Lets subscribers to `project:<slug>` through when they reach the project. Without it the
    /// topic is refused like an unknown one.
    #[must_use]
    pub fn with_projects(mut self, projects: Arc<dyn ProjectTopics>) -> Self {
        self.projects = Some(projects);
        self
    }

    /// How many `Graph::resolve` calls this authorizer has made (a batch makes at most one).
    #[must_use]
    pub fn resolve_calls(&self) -> usize {
        self.resolves.load(Ordering::Relaxed)
    }

    async fn decide(
        &self,
        principal: &Principal,
        topics: &[(SubId, Topic)],
        mode: AuthorizeMode,
    ) -> Result<Vec<Decision>, AuthzError> {
        let mut out: Vec<Option<Decision>> = vec![None; topics.len()];
        let mut project_lookups: Vec<(usize, String)> = Vec::new();
        let mut lookups: Vec<(usize, Ref)> = Vec::new();
        for (i, (_, topic)) in topics.iter().enumerate() {
            match topic {
                Topic::Entity(r) | Topic::Links(r) | Topic::Activity(r) => {
                    if topic.ref_is_canonical() {
                        lookups.push((i, r.clone()));
                    } else {
                        out[i] = Some(Decision::reject_with(
                            ErrorCode::InvalidTopic,
                            "the reference must not carry an anchor",
                        ));
                    }
                }
                Topic::Collection(name) => {
                    out[i] = Some(match self.registry.collection_module(name) {
                        None => Decision::reject(ErrorCode::InvalidTopic),
                        Some(module) if module_readable(principal, module) => Decision::Allow,
                        Some(_) => Decision::reject(ErrorCode::Forbidden),
                    });
                }
                Topic::UserMe | Topic::ActivityHome => out[i] = Some(Decision::Allow),
                Topic::Project(key) => project_lookups.push((i, key.clone())),
                Topic::Presence(_) | Topic::Channel { .. } => {
                    out[i] = Some(Decision::reject(ErrorCode::Unsupported));
                }
            }
        }
        for (i, key) in project_lookups {
            out[i] = Some(self.decide_project(principal, &key).await?);
        }
        if !lookups.is_empty() {
            let mut unique: Vec<Ref> = Vec::new();
            let mut at: HashMap<Ref, usize> = HashMap::new();
            for (_, r) in &lookups {
                at.entry(r.clone()).or_insert_with(|| {
                    unique.push(r.clone());
                    unique.len() - 1
                });
            }
            let resolutions = self.resolve(principal, &unique).await?;
            for (i, r) in lookups {
                let resolution = &resolutions[at[&r]];
                out[i] = Some(judge(&r, resolution, mode));
            }
        }
        Ok(out
            .into_iter()
            .map(|d| d.unwrap_or_else(|| Decision::reject(ErrorCode::InvalidTopic)))
            .collect())
    }

    /// `project:<key>`: allowed to a person who reaches the project (a member, a workspace admin
    /// or the system); an unknown project and one the caller cannot reach are refused the same
    /// way, as an unknown topic.
    async fn decide_project(
        &self,
        principal: &Principal,
        key: &str,
    ) -> Result<Decision, AuthzError> {
        let Some(projects) = &self.projects else {
            return Ok(Decision::reject(ErrorCode::InvalidTopic));
        };
        Ok(match projects.find(key).await? {
            Some(id) if principal.projects.contains(id) => {
                Decision::AllowAs(Topic::Project(id.hyphenated().to_string()))
            }
            _ => Decision::reject(ErrorCode::InvalidTopic),
        })
    }

    /// One `Graph::resolve` for all refs, in one transaction as `harness_graph`.
    async fn resolve(
        &self,
        principal: &Principal,
        refs: &[Ref],
    ) -> Result<Vec<wrapt_graph::Resolution>, AuthzError> {
        let unavailable = |e: &dyn std::fmt::Display| AuthzError::Unavailable(e.to_string());
        let cx = Ctx::builder(
            Actor::User {
                user_id: principal.user_id,
            },
            principal.clone(),
            Arc::clone(&self.clock),
        )
        .build()
        .map_err(|e| unavailable(&e))?;
        let mut tx = Tx::begin(&self.db, wrapt_graph::SCHEMA, &cx)
            .await
            .map_err(|e| unavailable(&e))?;
        self.resolves.fetch_add(1, Ordering::Relaxed);
        let result = self.graph.resolve(&mut tx, principal, refs).await;
        let _ = tx.rollback().await;
        let resolutions = result.map_err(|e| unavailable(&e))?;
        if resolutions.len() == refs.len() {
            Ok(resolutions)
        } else {
            Err(AuthzError::Unavailable(
                "resolve returned a different number of results".to_owned(),
            ))
        }
    }
}

/// The decision for one resolved ref (D10).
fn judge(r: &Ref, resolution: &wrapt_graph::Resolution, mode: AuthorizeMode) -> Decision {
    let redirected = resolution.redirected_from.is_some()
        || resolution.canonical_ref.as_ref().is_some_and(|c| c != r);
    let readable = matches!(
        resolution.state,
        ResolveState::Active | ResolveState::Archived
    );
    if redirected {
        return match mode {
            AuthorizeMode::Subscribe => match &resolution.canonical_ref {
                Some(c) => Decision::reject_with(
                    ErrorCode::InvalidTopic,
                    format!("this reference redirects; subscribe to {c}"),
                ),
                None => Decision::reject_with(ErrorCode::InvalidTopic, "this reference redirects"),
            },
            AuthorizeMode::Reauthorize if readable || resolution.state == ResolveState::Merged => {
                Decision::Allow
            }
            AuthorizeMode::Reauthorize => Decision::reject(ErrorCode::Forbidden),
        };
    }
    if readable {
        Decision::Allow
    } else {
        Decision::reject(ErrorCode::Forbidden)
    }
}

impl SubscriptionAuthorizer for GraphAuthorizer {
    fn authorize<'a>(
        &'a self,
        principal: &'a Principal,
        topics: &'a [(SubId, Topic)],
        mode: AuthorizeMode,
    ) -> BoxFuture<'a, Result<Vec<Decision>, AuthzError>> {
        Box::pin(self.decide(principal, topics, mode))
    }
}

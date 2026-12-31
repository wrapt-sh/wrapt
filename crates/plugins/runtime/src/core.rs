//! What the plugin asks Wrapt.
//!
//! The key of the start proves which program asks. For whom it asks, only Wrapt can say: every
//! caller came from Wrapt with a sealed text, and [`Core`] hands that text back with each question.
//! Plugin code passes the [`Ctx`] it works with and never sees the text.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use serde::Serialize;
use serde::de::DeserializeOwned;
use wrapt_core::id::{CorrelationId, RequestId};
use wrapt_core::time::Timestamp;
use wrapt_core::{Actor, Ctx};
use wrapt_plugin_link::caller::{RENEWABLE_SECONDS, VALID_SECONDS};
use wrapt_plugin_link::wire::{CORE, ResolveActor, ResolvedActor};
use wrapt_plugin_link::{Call, CallerOf, Link, LinkError, caller};

/// A text is exchanged for a fresh one this long before it ends.
const MARGIN_SECONDS: i64 = 10;
/// How long the caller of a job is known after its last use.
const FORGOTTEN_SECONDS: i64 = 3600;

/// The client for Wrapt. Cheap to clone.
#[derive(Debug, Clone)]
pub struct Core {
    link: Link,
    plugin: String,
    /// The sealed texts of the callers the plugin works for now, by the id of their request.
    callers: Arc<Mutex<HashMap<RequestId, Held>>>,
}

#[derive(Debug, Clone)]
struct Held {
    text: String,
    since: Timestamp,
    /// What to ask for a fresh text; `None`: the text itself.
    stored: Option<ResolveActor>,
    /// The requests that work with it; the caller of a job has none.
    requests: u32,
}

/// Keeps the caller of a request known until the request ends.
pub(crate) struct Holding {
    core: Core,
    id: RequestId,
}

impl Drop for Holding {
    fn drop(&mut self) {
        let mut callers = self.core.callers();
        if let Some(held) = callers.get_mut(&self.id) {
            held.requests = held.requests.saturating_sub(1);
            if held.requests == 0 && held.stored.is_none() {
                callers.remove(&self.id);
            }
        }
    }
}

/// Why a piece of work may not act for its actor.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ActorError {
    /// Never again: the grant or token was revoked or the person is no longer active.
    #[error("{message}")]
    Refused {
        /// `grant_revoked`, `actor_inactive` or `credential_ended`.
        code: String,
        /// Why.
        message: String,
    },
    /// Not now.
    #[error(transparent)]
    Link(#[from] LinkError),
}

impl From<ActorError> for LinkError {
    fn from(error: ActorError) -> Self {
        match error {
            ActorError::Refused { code, message } => refused(code, message),
            ActorError::Link(error) => error,
        }
    }
}

fn refused(code: impl Into<String>, detail: impl Into<String>) -> LinkError {
    LinkError::Refused {
        status: 403,
        code: code.into(),
        detail: detail.into(),
    }
}

impl Core {
    pub(crate) fn new(link: Link, plugin: String) -> Self {
        Self {
            link,
            plugin,
            callers: Arc::default(),
        }
    }

    fn callers(&self) -> std::sync::MutexGuard<'_, HashMap<RequestId, Held>> {
        self.callers.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn now(&self) -> Timestamp {
        self.link.clock().now()
    }

    /// Asks `path` below `/_core/v0`. `cx` is the context of the request or job this is for, as
    /// Wrapt gave it to the plugin; `None`, or a system context of the plugin's own, when the
    /// plugin asks for itself.
    ///
    /// # Errors
    /// Wrapt cannot be reached or refuses. A context for a person that did not come from Wrapt is
    /// refused here already.
    pub async fn ask<O: DeserializeOwned>(
        &self,
        cx: Option<&Ctx>,
        path: &str,
        input: &impl Serialize,
    ) -> Result<O, LinkError> {
        let sealed = match cx {
            Some(cx) => self.text_for(cx).await?,
            None => None,
        };
        let target = format!("{CORE}/{path}");
        self.link
            .json(Call::post(&target, input).caller(sealed.as_deref()))
            .await
    }

    /// The sealed text of the caller of `cx`, fresh enough to be used.
    async fn text_for(&self, cx: &Ctx) -> Result<Option<String>, LinkError> {
        let id = cx.request_id();
        let Some(held) = self.callers().get(&id).cloned() else {
            return if cx.principal().is_system() {
                Ok(None)
            } else {
                Err(refused(
                    "caller_missing",
                    "Wrapt did not give this context to the plugin",
                ))
            };
        };
        if seconds_between(held.since, self.now()) < VALID_SECONDS - MARGIN_SECONDS {
            return Ok(Some(held.text));
        }
        let question = held.stored.unwrap_or(ResolveActor::Again(held.text));
        let text = self.exchange(&question).await?;
        if let Some(held) = self.callers().get_mut(&id) {
            held.text.clone_from(&text);
            held.since = self.now();
        }
        Ok(Some(text))
    }

    async fn exchange(&self, question: &ResolveActor) -> Result<String, ActorError> {
        let target = format!("{CORE}/actor/resolve");
        match self.link.json(Call::post(&target, question)).await? {
            ResolvedActor::Active(text) => Ok(text),
            ResolvedActor::Refused { code, message } => Err(ActorError::Refused { code, message }),
        }
    }

    /// What `actor` may do at this moment. Work without a request asks before every attempt, so a
    /// revoked grant or a person who left stops it.
    ///
    /// # Errors
    /// The actor may not act any more, or Wrapt cannot be reached.
    pub async fn resolve(
        &self,
        actor: &Actor,
        correlation_id: Option<CorrelationId>,
    ) -> Result<Ctx, ActorError> {
        let question = ResolveActor::Stored {
            actor: actor.clone(),
            correlation_id,
        };
        let text = self.exchange(&question).await?;
        let clock = self.link.clock().clone();
        let now = clock.now();
        let cx = caller::read(&text, &self.plugin, now)
            .and_then(|c| c.ctx(clock))
            .map_err(|e| LinkError::Unreadable(e.to_string()))?;
        let mut callers = self.callers();
        callers
            .retain(|_, h| h.stored.is_none() || seconds_between(h.since, now) < FORGOTTEN_SECONDS);
        callers.insert(
            cx.request_id(),
            Held {
                text,
                since: now,
                stored: Some(question),
                requests: 0,
            },
        );
        Ok(cx)
    }

    /// Remembers the caller of a request while the plugin works for it.
    pub(crate) fn hold(&self, who: &CallerOf) -> Holding {
        let id = who.caller.request_id;
        let mut callers = self.callers();
        let held = callers.entry(id).or_insert_with(|| Held {
            text: String::new(),
            since: self.now(),
            stored: None,
            requests: 0,
        });
        // Two calls of one request, such as an erasure and its export: the later text lasts longer.
        held.text.clone_from(&who.sealed);
        held.since = self.now();
        held.requests += 1;
        drop(callers);
        Holding {
            core: self.clone(),
            id,
        }
    }
}

fn seconds_between(from: Timestamp, to: Timestamp) -> i64 {
    to.as_jiff().as_second() - from.as_jiff().as_second()
}

const _: () = assert!(MARGIN_SECONDS < VALID_SECONDS && VALID_SECONDS < RENEWABLE_SECONDS);

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use axum::routing::post;
    use axum::{Json, Router};
    use wrapt_core::principal::{Principal, PrincipalKind, Role};
    use wrapt_core::time::{Clock, ManualClock};
    use wrapt_plugin_link::{Caller, Guard, Sealer, Side, SocketDir, StartKey, socket};

    use super::*;

    /// A server that says who asks, and exchanges texts.
    struct Server {
        core: Core,
        sealer: Sealer,
        clock: Arc<ManualClock>,
        exchanged: Arc<AtomicU32>,
        _dir: SocketDir,
    }

    fn server() -> Server {
        let clock = Arc::new(ManualClock::new("2027-01-04T09:00:00Z".parse().unwrap()));
        let shared: Arc<dyn Clock> = clock.clone();
        let dir = SocketDir::create(&std::env::temp_dir()).unwrap();
        let key = StartKey::generate();
        let sealer = Sealer::new("counters");
        let exchanged = Arc::new(AtomicU32::new(0));
        let who = |who: Option<CallerOf>| async move {
            Json(who.map(|w| w.caller.principal.user_id.to_string()))
        };
        let again = {
            let (sealer, clock, count) = (sealer.clone(), shared.clone(), exchanged.clone());
            move |Json(question): Json<ResolveActor>| async move {
                let caller = match question {
                    ResolveActor::Again(text) => sealer.open_to_renew(&text, clock.now()).unwrap(),
                    ResolveActor::Stored { actor, .. } => person(&actor, &clock),
                };
                count.fetch_add(1, Ordering::SeqCst);
                Json(ResolvedActor::Active(sealer.seal(&caller, clock.now())))
            }
        };
        let router = Router::new()
            .route(&format!("{CORE}/who"), post(who))
            .route(&format!("{CORE}/actor/resolve"), post(again))
            .layer(axum::middleware::from_fn_with_state(
                Guard::of_wrapt(key.clone(), sealer.clone(), shared.clone()),
                Guard::check,
            ));
        let listener = socket::listen(&dir.core()).unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await });
        let link = Link::new(dir.core(), key, Side::Plugin, shared);
        Server {
            core: Core::new(link, "counters".to_owned()),
            sealer,
            clock,
            exchanged,
            _dir: dir,
        }
    }

    fn person(actor: &Actor, clock: &Arc<dyn Clock>) -> Caller {
        let Actor::User { user_id } = actor else {
            panic!("not a person")
        };
        let who = Principal::new(*user_id, Role::Member, PrincipalKind::Session);
        Caller::of(
            &Ctx::builder(actor.clone(), who, clock.clone())
                .build()
                .unwrap(),
        )
    }

    #[tokio::test]
    async fn the_text_of_a_request_goes_back_with_each_question_and_is_exchanged_in_time() {
        let s = server();
        let clock: Arc<dyn Clock> = s.clock.clone();
        let user_id = wrapt_core::id::UserId::new();
        let caller = person(&Actor::User { user_id }, &clock);
        let who = CallerOf {
            sealed: s.sealer.seal(&caller, clock.now()),
            caller,
        };
        let cx = who.caller.ctx(clock).unwrap();
        let ask = || s.core.ask::<Option<String>>(Some(&cx), "who", &());

        let holding = s.core.hold(&who);
        assert_eq!(ask().await.unwrap(), Some(user_id.to_string()));
        assert_eq!(s.exchanged.load(Ordering::SeqCst), 0);
        for _ in 0..3 {
            s.clock.advance(jiff::SignedDuration::from_secs(25));
            assert_eq!(ask().await.unwrap(), Some(user_id.to_string()));
        }
        assert_eq!(s.exchanged.load(Ordering::SeqCst), 3);

        // After the request nobody can ask for its caller any more.
        drop(holding);
        let error = ask().await.unwrap_err();
        assert!(
            matches!(&error, LinkError::Refused { code, .. } if code == "caller_missing"),
            "{error:?}"
        );
    }

    #[tokio::test]
    async fn a_long_job_asks_again_with_its_stored_actor() {
        let s = server();
        let user_id = wrapt_core::id::UserId::new();
        let cx = s
            .core
            .resolve(&Actor::User { user_id }, None)
            .await
            .unwrap();
        s.clock.advance(jiff::SignedDuration::from_secs(1200));
        let who: Option<String> = s.core.ask(Some(&cx), "who", &()).await.unwrap();
        assert_eq!(who, Some(user_id.to_string()));
        assert_eq!(s.exchanged.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn the_plugin_asks_for_itself_without_a_caller() {
        let s = server();
        let own = Ctx::system("counters.tidy", s.clock.clone());
        let who: Option<String> = s.core.ask(Some(&own), "who", &()).await.unwrap();
        assert_eq!(who, None);
        let who: Option<String> = s.core.ask(None, "who", &()).await.unwrap();
        assert_eq!(who, None);
    }
}

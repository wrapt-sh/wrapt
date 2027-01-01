//! What the plugin asks Wrapt.
//!
//! The key of the start proves which program asks. For whom it asks, only Wrapt can say: every
//! caller came from Wrapt with a sealed text, and [`Core`] hands that text back with each question.
//! Plugin code passes the [`Ctx`] it works with and never sees the text.
//!
//! Every call carries a key ([`crate::keys`]), so one whose answer got lost is not done twice.
//!
//! Rights can change while the plugin works for somebody. Wrapt says so with `recheck`: from then on
//! no text is used that is older, and a job looks whether it may go on.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::sync::broadcast;
use uuid::Uuid;
use wrapt_core::id::{CorrelationId, RequestId};
use wrapt_core::time::Timestamp;
use wrapt_core::{Actor, Ctx};
use wrapt_plugin_link::caller::{RENEWABLE_SECONDS, VALID_SECONDS};
use wrapt_plugin_link::wire::{CORE, ResolveActor, ResolvedActor};
use wrapt_plugin_link::{Answer, Call, CallerOf, Link, LinkError, caller};

use crate::keys;

/// A text is exchanged for a fresh one this long before it ends.
const MARGIN_SECONDS: i64 = 10;
/// How long the caller of a job is known after its last use.
const FORGOTTEN_SECONDS: i64 = 3600;
/// How long an answer may take. Wrapt gives up earlier and says so.
const ANSWER: Duration = Duration::from_secs(30);
/// How often a job looks whether its actor still has the same rights when nobody tells it to.
const LOOK: Duration = Duration::from_secs(60);

/// The client for Wrapt. Cheap to clone.
#[derive(Debug, Clone)]
pub struct Core {
    link: Link,
    plugin: String,
    /// The sealed texts of the callers the plugin works for now, by the id of their request.
    callers: Arc<Mutex<HashMap<RequestId, Held>>>,
    /// Whose rights may have changed; `None`: everybody's.
    changes: broadcast::Sender<Option<Uuid>>,
}

#[derive(Debug, Clone)]
struct Held {
    user: Uuid,
    text: String,
    since: Timestamp,
    /// The rights may have changed since.
    stale: bool,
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
            changes: broadcast::channel(64).0,
        }
    }

    fn callers(&self) -> std::sync::MutexGuard<'_, HashMap<RequestId, Held>> {
        self.callers.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn now(&self) -> Timestamp {
        self.link.clock().now()
    }

    /// The context of the plugin's own work.
    pub(crate) fn itself(&self) -> Ctx {
        Ctx::system(self.plugin.clone(), self.link.clock().clone())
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
        let input = serde_json::to_vec(input).map_err(|e| LinkError::Unreadable(e.to_string()))?;
        self.send(cx, path, input).await?.json()
    }

    /// As [`ask`](Self::ask), with the JSON as it is and the answer as it came.
    pub(crate) async fn send(
        &self,
        cx: Option<&Ctx>,
        path: &str,
        input: Vec<u8>,
    ) -> Result<Answer, LinkError> {
        let sealed = match cx {
            Some(cx) => self.text_for(cx).await?,
            None => None,
        };
        let target = format!("{CORE}/{path}");
        let key = keys::next(cx, path, &input);
        let mut call = Call::post(&target, &())
            .caller(sealed.as_deref())
            .idempotency(&key)
            .timeout(ANSWER);
        call.body = input.into();
        match self.link.send(call.clone()).await {
            // Wrapt may have done it. With the same key it does not do it a second time.
            Err(LinkError::Broken(why)) => {
                tracing::warn!(path, why, "the answer of Wrapt got lost; asking again");
                self.link.send(call).await
            }
            answered => answered,
        }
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
        let age = seconds_between(held.since, self.now());
        if !held.stale && age < VALID_SECONDS - MARGIN_SECONDS {
            return Ok(Some(held.text));
        }
        let question = held.stored.unwrap_or(ResolveActor::Again(held.text));
        let text = self.exchange(&question).await?;
        if let Some(held) = self.callers().get_mut(&id) {
            held.text.clone_from(&text);
            held.since = self.now();
            held.stale = false;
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

    /// A fresh text for the caller of `text`.
    pub(crate) async fn again(&self, text: String) -> Result<String, ActorError> {
        self.exchange(&ResolveActor::Again(text)).await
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
        let (text, cx) = self.present(&question).await?;
        let now = self.now();
        let mut callers = self.callers();
        callers
            .retain(|_, h| h.stored.is_none() || seconds_between(h.since, now) < FORGOTTEN_SECONDS);
        callers.insert(
            cx.request_id(),
            Held {
                user: cx.principal().user_id.as_uuid(),
                text,
                since: now,
                stale: false,
                stored: Some(question),
                requests: 0,
            },
        );
        Ok(cx)
    }

    /// The sealed text of an actor and its context, as they are now.
    async fn present(&self, question: &ResolveActor) -> Result<(String, Ctx), ActorError> {
        let text = self.exchange(question).await?;
        let clock = self.link.clock().clone();
        let cx = caller::read(&text, &self.plugin, clock.now())
            .and_then(|c| c.ctx(clock))
            .map_err(|e| LinkError::Unreadable(e.to_string()))?;
        Ok((text, cx))
    }

    /// The rights of `user` may have changed, or everybody's.
    pub(crate) fn recheck(&self, user: Option<Uuid>) {
        for held in self.callers().values_mut() {
            held.stale |= user.is_none_or(|user| user == held.user);
        }
        // Nobody listens while no job runs.
        let _ = self.changes.send(user);
    }

    /// Ends when the actor of a job may not act any more or has other rights than `cx`. Never for
    /// the plugin's own work.
    pub(crate) async fn rights_changed(&self, cx: &Ctx) {
        if cx.principal().is_system() {
            return std::future::pending().await;
        }
        let user = cx.principal().user_id.as_uuid();
        let question = ResolveActor::Stored {
            actor: cx.actor().clone(),
            correlation_id: Some(cx.correlation_id()),
        };
        let mut changes = self.changes.subscribe();
        loop {
            let told = async {
                // Whoever missed a change looks as well.
                while let Ok(Some(other)) = changes.recv().await {
                    if other == user {
                        break;
                    }
                }
            };
            let _ = tokio::time::timeout(LOOK, told).await;
            match self.present(&question).await {
                Ok((_, now)) if now.principal() == cx.principal() => {}
                Ok(_) | Err(ActorError::Refused { .. }) => return,
                Err(ActorError::Link(error)) => {
                    tracing::warn!(%error, "the rights behind a job cannot be checked now");
                }
            }
        }
    }

    /// Remembers the caller of a request while the plugin works for it.
    pub(crate) fn hold(&self, who: &CallerOf) -> Holding {
        let id = who.caller.request_id;
        let mut callers = self.callers();
        let held = callers.entry(id).or_insert_with(|| Held {
            user: who.caller.principal.user_id.as_uuid(),
            text: String::new(),
            since: self.now(),
            stale: false,
            stored: None,
            requests: 0,
        });
        // Two calls of one request, such as an erasure and its export: the later text lasts longer.
        held.text.clone_from(&who.sealed);
        held.since = self.now();
        held.stale = false;
        held.requests += 1;
        drop(callers);
        Holding {
            core: self.clone(),
            id,
        }
    }
}

pub(crate) fn seconds_between(from: Timestamp, to: Timestamp) -> i64 {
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
    use wrapt_plugin_link::{
        Caller, Guard, IdempotencyKey, Sealer, Side, SocketDir, StartKey, socket,
    };

    use super::*;

    /// A server that says who asks, and exchanges texts.
    struct Server {
        core: Core,
        sealer: Sealer,
        clock: Arc<ManualClock>,
        exchanged: Arc<AtomicU32>,
        /// What the next answers say about everybody.
        role: Arc<Mutex<Option<Role>>>,
        /// How many of the next writes get no answer.
        lose: Arc<AtomicU32>,
        /// The keys of the writes that arrived.
        keys: Arc<Mutex<Vec<Option<String>>>>,
        _dir: SocketDir,
    }

    fn server() -> Server {
        let clock = Arc::new(ManualClock::new("2027-01-04T09:00:00Z".parse().unwrap()));
        let shared: Arc<dyn Clock> = clock.clone();
        let dir = SocketDir::create(&std::env::temp_dir()).unwrap();
        let key = StartKey::generate();
        let sealer = Sealer::new("counters");
        let exchanged = Arc::new(AtomicU32::new(0));
        let role = Arc::new(Mutex::new(Some(Role::Member)));
        let who = |who: Option<CallerOf>| async move {
            Json(who.map(|w| w.caller.principal.user_id.to_string()))
        };
        let again = {
            let (sealer, clock, count) = (sealer.clone(), shared.clone(), exchanged.clone());
            let role = role.clone();
            move |Json(question): Json<ResolveActor>| async move {
                count.fetch_add(1, Ordering::SeqCst);
                let Some(role) = *role.lock().unwrap() else {
                    return Json(ResolvedActor::Refused {
                        code: "actor_inactive".to_owned(),
                        message: "gone".to_owned(),
                    });
                };
                let caller = match question {
                    ResolveActor::Again(text) => sealer.open_to_renew(&text, clock.now()).unwrap(),
                    ResolveActor::Stored { actor, .. } => person(&actor, role, &clock),
                };
                Json(ResolvedActor::Active(sealer.seal(&caller, clock.now())))
            }
        };
        let lose = Arc::new(AtomicU32::new(0));
        let keys = Arc::new(Mutex::new(Vec::new()));
        let write = {
            let (lose, keys) = (lose.clone(), keys.clone());
            move |IdempotencyKey(key): IdempotencyKey| async move {
                keys.lock().unwrap().push(key);
                let left = |n: u32| n.checked_sub(1);
                if lose
                    .try_update(Ordering::SeqCst, Ordering::SeqCst, left)
                    .is_ok()
                {
                    // Ends the connection, as a server does that stops here.
                    std::panic::resume_unwind(Box::new("lost"));
                }
                Json(7)
            }
        };
        let router = Router::new()
            .route(&format!("{CORE}/who"), post(who))
            .route(&format!("{CORE}/write"), post(write))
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
            role,
            lose,
            keys,
            _dir: dir,
        }
    }

    fn person(actor: &Actor, role: Role, clock: &Arc<dyn Clock>) -> Caller {
        let Actor::User { user_id } = actor else {
            panic!("not a person")
        };
        let who = Principal::new(*user_id, role, PrincipalKind::Session);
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
        let caller = person(&Actor::User { user_id }, Role::Member, &clock);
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

    /// Wrapt does the work and the connection breaks before the answer is there.
    #[tokio::test]
    async fn a_call_whose_answer_got_lost_is_repeated_with_the_same_key() {
        let s = server();
        for lost in [1, 2] {
            s.lose.store(lost, Ordering::SeqCst);
            s.keys.lock().unwrap().clear();
            let answer = s.core.ask::<u32>(None, "write", &()).await;
            let keys = s.keys.lock().unwrap().clone();
            assert_eq!(keys.len(), 2, "{keys:?}");
            assert!(keys[0].is_some() && keys[0] == keys[1], "{keys:?}");
            match lost {
                1 => assert_eq!(answer.unwrap(), 7),
                _ => assert!(matches!(answer, Err(LinkError::Broken(_))), "{answer:?}"),
            }
        }
        s.keys.lock().unwrap().clear();
        for _ in 0..2 {
            s.core.ask::<u32>(None, "write", &()).await.unwrap();
        }
        let keys = s.keys.lock().unwrap().clone();
        assert!(keys.len() == 2 && keys[0] != keys[1], "{keys:?}");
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

    #[tokio::test]
    async fn after_a_recheck_no_older_text_is_used() {
        let s = server();
        let actor = || Actor::User {
            user_id: wrapt_core::id::UserId::new(),
        };
        let cx = s.core.resolve(&actor(), None).await.unwrap();
        let ask = || s.core.ask::<Option<String>>(Some(&cx), "who", &());
        ask().await.unwrap();
        s.core.recheck(Some(Uuid::new_v4()));
        ask().await.unwrap();
        assert_eq!(s.exchanged.load(Ordering::SeqCst), 1);

        s.core.recheck(Some(cx.principal().user_id.as_uuid()));
        ask().await.unwrap();
        ask().await.unwrap();
        assert_eq!(s.exchanged.load(Ordering::SeqCst), 2);

        *s.role.lock().unwrap() = None;
        s.core.recheck(None);
        let error = ask().await.unwrap_err();
        assert!(
            matches!(&error, LinkError::Refused { code, .. } if code == "actor_inactive"),
            "{error:?}"
        );
    }

    #[tokio::test]
    async fn a_job_hears_when_its_rights_change_and_not_when_they_stay() {
        let s = server();
        let user_id = wrapt_core::id::UserId::new();
        for next in [Some(Role::Admin), None] {
            *s.role.lock().unwrap() = Some(Role::Member);
            let cx = s.core.resolve(&Actor::User { user_id }, None).await;
            let cx = cx.unwrap();
            let changed = s.core.rights_changed(&cx);
            tokio::pin!(changed);
            let mut soon =
                async |wait| tokio::time::timeout(Duration::from_millis(wait), &mut changed).await;
            // It listens from here on.
            assert!(soon(10).await.is_err());
            s.core.recheck(Some(user_id.as_uuid()));
            assert!(soon(200).await.is_err(), "the same rights");
            *s.role.lock().unwrap() = next;
            s.core.recheck(Some(Uuid::new_v4()));
            assert!(soon(200).await.is_err(), "somebody else");
            s.core.recheck(None);
            soon(5000).await.expect("it hears of it");
        }
        // The plugin's own work belongs to nobody.
        let own = Ctx::system("counters.tidy", s.clock.clone());
        let own = tokio::time::timeout(Duration::from_millis(50), s.core.rights_changed(&own));
        s.core.recheck(None);
        assert!(own.await.is_err());
    }
}

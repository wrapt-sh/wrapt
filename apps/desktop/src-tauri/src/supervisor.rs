//! One watcher per instance that has a token (OS3i). `sync` is the single entry point: the shell
//! calls it with the instance list whenever the list or a token changed, and it starts, restarts
//! and stops watchers to match. It never blocks; the waiting happens in the tasks it spawns.
//!
//! Needs a Tokio runtime context (it uses `tokio::spawn`).

use std::collections::{HashMap, HashSet};
use std::marker::PhantomData;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::task::JoinHandle;

use crate::backoff::{Backoff, Random};
use crate::feed::Connector;
use crate::instances::Instance;
use crate::notify::{BadgeShare, Notifier};
use crate::tokens::TokenStore;
use crate::watcher::{CancelHandle, Clock, Deps, Exit, InboxFactory, cancel_pair, run};

struct Running {
    /// The token the watcher started with.
    token: String,
    cancel: CancelHandle,
    join: JoinHandle<Exit>,
}

/// Owns the watchers.
pub struct Supervisor<C, F, T, N, B, K, R> {
    deps: Arc<Deps<C, F, T, N, B, K>>,
    running: Mutex<HashMap<String, Running>>,
    /// The instance ids of the last pass: one that left the list is forgotten even when it had no
    /// watcher (a signed-out instance that is then removed).
    listed: Mutex<HashSet<String>>,
    /// Bumped by every `sync` and by `stop_all`: a retry of an older list gives way.
    generation: AtomicU64,
    random: PhantomData<fn() -> R>,
}

/// How many times a `sync` that met a keychain error is retried (the backoff caps each wait at
/// 30 s, so a locked keychain is waited for a few minutes, then the next `sync` takes over).
const SYNC_RETRIES: u32 = 12;

fn lock<X>(m: &Mutex<X>) -> MutexGuard<'_, X> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl<C, F, T, N, B, K, R> Supervisor<C, F, T, N, B, K, R>
where
    C: Connector + 'static,
    C::Conn: 'static,
    F: InboxFactory + 'static,
    F::Inbox: 'static,
    T: TokenStore + 'static,
    N: Notifier + 'static,
    B: BadgeShare + 'static,
    K: Clock + 'static,
    R: Random + Default + Send + 'static,
{
    #[must_use]
    pub fn new(deps: Arc<Deps<C, F, T, N, B, K>>) -> Arc<Self> {
        Arc::new(Self {
            deps,
            running: Mutex::new(HashMap::new()),
            listed: Mutex::new(HashSet::new()),
            generation: AtomicU64::new(0),
            random: PhantomData,
        })
    }

    fn start(
        &self,
        instance: &Instance,
        token: String,
        after: Option<JoinHandle<Exit>>,
    ) -> Running {
        let (cancel, cancelled) = cancel_pair();
        let deps = Arc::clone(&self.deps);
        let instance = instance.clone();
        let join = tokio::spawn(async move {
            // A replaced watcher is fully gone first, so two never write the same state.
            if let Some(previous) = after {
                let _ = previous.await;
            }
            run(&deps, &instance, cancelled, R::default()).await
        });
        Running {
            token,
            cancel,
            join,
        }
    }

    /// Stops a watcher; `forget` also deletes the instance's notified file and pending clicks
    /// (removal). The badge share goes in both cases (the token is gone or the instance is).
    fn stop(&self, id: &str, running: Running, forget: bool) {
        let deps = Arc::clone(&self.deps);
        let id = id.to_owned();
        running.cancel.cancel();
        tokio::spawn(async move {
            let _ = running.join.await;
            deps.badges.clear(&id);
            if forget {
                let _ = deps.store.forget(&id);
                deps.notifier.forget_instance(&id);
            }
        });
    }

    /// Makes the running watchers match `instances` and their tokens. A keychain error is not a
    /// missing token: the watcher of that instance is left as it is, and the sync is retried with
    /// a backoff until every token read answered.
    pub fn sync(self: &Arc<Self>, instances: &[Instance]) {
        let generation = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        if !self.sync_once(instances) {
            return;
        }
        let this = Arc::clone(self);
        let instances = instances.to_vec();
        tokio::spawn(async move {
            let mut backoff = Backoff::new();
            let mut rng = R::default();
            for _ in 0..SYNC_RETRIES {
                let delay: Duration = backoff.next_delay(&mut rng);
                tokio::time::sleep(delay).await;
                if this.generation.load(Ordering::SeqCst) != generation {
                    return;
                }
                if !this.sync_once(&instances) {
                    return;
                }
            }
        });
    }

    /// One pass; `true` when a token read failed (the caller retries).
    fn sync_once(&self, instances: &[Instance]) -> bool {
        let mut errored = false;
        let mut running = lock(&self.running);
        let gone: Vec<String> = running
            .keys()
            .filter(|id| !instances.iter().any(|i| &i.id == *id))
            .cloned()
            .collect();
        for id in &gone {
            if let Some(r) = running.remove(id) {
                self.stop(id, r, true);
            }
        }
        {
            let mut listed = lock(&self.listed);
            for id in listed
                .iter()
                .filter(|id| !instances.iter().any(|i| &i.id == *id))
            {
                if !gone.contains(id) {
                    // No watcher to stop (it was signed out): the traces still go.
                    self.deps.badges.clear(id);
                    let _ = self.deps.store.forget(id);
                    self.deps.notifier.forget_instance(id);
                }
            }
            *listed = instances.iter().map(|i| i.id.clone()).collect();
        }
        for instance in instances {
            let token = match self.deps.tokens.get(&instance.id) {
                Ok(Some(t)) => Some(t.expose().to_owned()),
                Ok(None) => None,
                Err(_) => {
                    // Unknown: keep whatever runs, start nothing, try again later.
                    errored = true;
                    continue;
                }
            };
            match (running.remove(&instance.id), token) {
                // Same token: keep it (a watcher that ended on 4401 stays ended).
                (Some(r), Some(t)) if r.token == t => {
                    running.insert(instance.id.clone(), r);
                }
                (Some(r), Some(t)) => {
                    // Replaced token: the old watcher goes, the new one starts after it.
                    r.cancel.cancel();
                    let next = self.start(instance, t, Some(r.join));
                    running.insert(instance.id.clone(), next);
                }
                (Some(r), None) => self.stop(&instance.id, r, false),
                (None, Some(t)) => {
                    let started = self.start(instance, t, None);
                    running.insert(instance.id.clone(), started);
                }
                (None, None) => {}
            }
        }
        errored
    }

    /// How many watchers are alive (not ended).
    #[must_use]
    pub fn active(&self) -> usize {
        lock(&self.running)
            .values()
            .filter(|r| !r.join.is_finished())
            .count()
    }

    /// Stops every watcher and waits for them (shutdown, tests). Keeps the notified files.
    pub async fn stop_all(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        let all: Vec<Running> = lock(&self.running).drain().map(|(_, r)| r).collect();
        for r in &all {
            r.cancel.cancel();
        }
        for r in all {
            let _ = r.join.await;
        }
    }
}

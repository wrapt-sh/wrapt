//! The shell's decisions, with no Tauri types: what to do on app start, on opening an instance,
//! on a navigation, on a deep link and at the end of a system-browser sign-in. The windows, the
//! tray and the browser are behind [`Host`]; the network is behind [`InstanceApi`]; the keychain
//! is behind [`TokenStore`], so the tests drive the whole sequence with fakes.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use serde::Serialize;
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};
use url::Url;

use crate::ai_tools::AiControl;
use crate::allowance::Allowances;
use crate::api::{ApiError, InstanceApi, session_script};
use crate::deeplink::{self, DeepLink, Resolution};
use crate::external;
use crate::instances::{Instance, InstanceStore, Removal, RemovalLog, StoreError, store_dir};
use crate::localserver::LocalControl;
use crate::login::{
    BeginRequest, LEGACY_REDIRECT_URI, LoginError, PENDING_TTL_SECS, PendingLogins, Purpose,
};
use crate::nav::window_label;
use crate::origin::Origin;
use crate::pages::{Notice, Page};
use crate::pkce::Secret;
use crate::runnermode::RunnerControl;
use crate::tokens::TokenStore;
use crate::version::{self, VersionError, VersionInfo};

/// The windows, the tray and the system browser.
/// What [`Host::show_instance`] does with the instance's webview (OS3h-2).
#[derive(Clone, Copy)]
pub enum Show<'a> {
    /// Bring it to the front of the app window, creating it (and loading the URL) when there is
    /// none. `navigate`: also load the URL in an existing webview (a link or a destination was
    /// given); a plain open shows it as it is. `still_wanted` is asked under the host's transition
    /// lock, at the moment the front would change: `false` (a later navigation has the window)
    /// leaves the front alone, and a webview made for this call is closed again.
    Front {
        navigate: bool,
        still_wanted: &'a dyn Fn() -> bool,
    },
    /// Load the URL in the instance's existing webview where it is, never changing what is in
    /// front: a page of that instance asked for it (the local sign-in, OV3).
    InPlace,
}

/// Every `still_wanted` of a request that no later one can overtake.
pub const ALWAYS: &dyn Fn() -> bool = &|| true;

pub trait Host: Send + Sync {
    /// Shows the instance's webview as [`Show`] says: creates it (isolated store, navigation
    /// guard, capability) or reuses it. `Ok(true)` when it came to the front.
    ///
    /// # Errors
    /// [`HostError`] when the webview cannot be made.
    fn show_instance(
        &self,
        instance: &Instance,
        url: &Url,
        show: Show<'_>,
    ) -> Result<bool, HostError>;
    /// Builds the instance's webview, or loads the URL in the one it has, without changing what
    /// is in front: the webview stays hidden behind the page in front (the local Wrapt's own
    /// setup page, which reports to the shell's "Setting up" page). No window is made for it.
    /// `still_wanted` is asked before anything is made and again under the host's transition
    /// lock: `false` leaves everything as it was, and a webview made for this call is closed.
    /// `Ok(true)` when the URL is loading.
    ///
    /// # Errors
    /// [`HostError`] when the webview cannot be made.
    fn load_instance_hidden(
        &self,
        instance: &Instance,
        url: &Url,
        still_wanted: &dyn Fn() -> bool,
    ) -> Result<bool, HostError>;
    /// Closes the instance's webview if there is one; when it was in front, the Wrapt list takes
    /// its place.
    fn close_instance(&self, instance_id: &str);
    /// Shows a local page in front of the app window.
    fn show_page(&self, page: &Page) {
        self.show_page_if(page, ALWAYS);
    }
    /// Shows a local page in front, if `still_wanted` holds at the moment the front would change
    /// (asked under the host's transition lock). `true` when it was shown.
    fn show_page_if(&self, page: &Page, still_wanted: &dyn Fn() -> bool) -> bool;
    /// The Wrapt "Back" returns to: the one most recently in front whose webview still exists.
    fn current_wrapt(&self) -> Option<String>;
    /// Brings that Wrapt back to the front as it was, loading nothing, if `still_wanted` holds
    /// then; `false` when there is none or it is no longer wanted.
    fn show_current(&self, still_wanted: &dyn Fn() -> bool) -> bool;
    /// Runs a script in a webview.
    ///
    /// # Errors
    /// [`HostError`] when there is no such window.
    fn eval(&self, label: &str, script: String) -> Result<(), HostError>;
    /// How many page loads the webview has started so far.
    fn load_count(&self, label: &str) -> u64;
    /// Opens an already validated URL in the system browser.
    ///
    /// # Errors
    /// [`HostError`] when the browser cannot be started.
    fn open_external(&self, url: &Url) -> Result<(), HostError>;
    /// Opens a folder in the file manager.
    ///
    /// # Errors
    /// [`HostError`] when the file manager cannot be started.
    fn open_folder(&self, path: &Path) -> Result<(), HostError>;
    /// The list changed: rebuild the tray.
    fn instances_changed(&self, instances: &[Instance]);
    /// Clears the instance's stored web data (cookies, cache, local storage) in the platform's
    /// own store, also when its window is already closed.
    ///
    /// # Errors
    /// [`HostError`] when the store could not be cleared (the removal is retried later).
    fn clear_web_data(
        &self,
        instance_id: &str,
    ) -> impl std::future::Future<Output = Result<(), HostError>> + Send;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the window or browser could not be used")]
pub struct HostError;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ShellError {
    #[error("no such instance")]
    NotFound,
    #[error("{0}")]
    Store(#[from] StoreError),
    #[error("{0}")]
    Api(#[from] ApiError),
    #[error("{0}")]
    Login(#[from] LoginError),
    #[error(
        "the instance was removed from the list, but its credential or stored data could not be \
         deleted yet; it is retried at the next start and when the address is added again"
    )]
    Cleanup,
    #[error("Could not sign out; try again")]
    SignOut,
    #[error(
        "Signed out, but the saved web data could not be cleared yet; it is retried at the next \
         start and before the instance opens"
    )]
    SignOutCleanup,
    #[error("this link cannot be opened outside the app")]
    External,
    #[error("the window or browser could not be used")]
    Host,
    #[error("Wrapt cannot run on this computer")]
    LocalUnavailable,
    #[error("This is not a Wrapt address or invite link.")]
    JoinInvalid,
    #[error("This is the Wrapt on {}. Open it from Start instead.", crate::start::Platform::current().word())]
    JoinOwn,
    #[error("Wrapt does not answer at this address.")]
    RepointUnanswered,
    #[error("Another entry already uses this address.")]
    RepointDuplicate,
    #[error("This entry already uses this address.")]
    RepointSame,
    #[error(
        "The address was changed, but the old sign-in data could not be cleared yet; it is \
         retried at the next start and before the instance opens"
    )]
    RepointCleanup,
    #[error("Confirm first: this deletes Wrapt and its data from this computer")]
    NotConfirmed,
    #[error("Wrapt could not be set up on this computer; try again")]
    LocalSetup,
    #[error("Wrapt could not be removed completely from this computer; try again")]
    LocalRemove,
    #[error("This computer cannot be used as a runner")]
    RunnerUnavailable,
    #[error("Confirm first: this deletes the runner and every workspace in it")]
    RunnerNotConfirmed,
    #[error("This runner cannot be stopped or removed from here yet")]
    RunnerUnsupported,
    #[error("The runner could not be changed; try again")]
    RunnerFailed,
    #[error("Wrapt is already being set up on this computer")]
    SetupRunning,
    #[error("No setup is waiting for this")]
    NoSetup,
    #[error("This is not a step of this setup")]
    SetupStep,
    #[error("Wrapt needs this step; try again")]
    SetupRequired,
}

impl From<HostError> for ShellError {
    fn from(_: HostError) -> Self {
        Self::Host
    }
}

impl From<external::ExternalError> for ShellError {
    fn from(_: external::ExternalError) -> Self {
        Self::External
    }
}

/// The result of opening an instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Opened {
    /// The window is showing the instance.
    Shown,
    /// The version guard, an unreachable instance or a window failure stopped it; the picker
    /// shows why and the instance was not loaded.
    Blocked,
}

/// What `check_instance` tells the add page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Checked {
    pub origin: String,
    pub server_version: String,
}

/// An instance as the picker sees it. The token itself is never part of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InstanceView {
    pub id: String,
    pub name: String,
    pub origin: String,
    pub last_used: u64,
    pub signed_in: bool,
    /// The entry of the Wrapt this app runs on this computer.
    pub local: bool,
    /// The Wrapt loaded behind the list, which "Back" returns to.
    pub current: bool,
}

/// A ticket was handed to a window: check a little later that it navigated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Redemption {
    label: String,
    loads_before: u64,
}

impl Redemption {
    #[must_use]
    pub fn label(&self) -> &str {
        &self.label
    }
}

/// The sign-in an instance is waiting for: from the authorize URL until the ticket is redeemed.
/// Automatic triggers reuse it; a newer sign-in or the instance's removal ends it.
#[derive(Debug)]
struct ActiveLogin {
    state: String,
    expires_at: u64,
    sign_in: bool,
}

fn lock<X>(m: &Mutex<X>) -> MutexGuard<'_, X> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The shell.
pub struct Shell<A, T, H> {
    api: A,
    tokens: T,
    host: H,
    version: String,
    data_dir: PathBuf,
    clock: Box<dyn Fn() -> u64 + Send + Sync>,
    store: Mutex<InstanceStore>,
    logins: Mutex<PendingLogins>,
    /// Locks are taken in this order when nested: `store`, `removals`, `active`; `logins` alone.
    active: Mutex<HashMap<String, ActiveLogin>>,
    removals: Mutex<RemovalLog>,
    /// The sign-outs still to finish (`signouts.json`, the removal log's mechanism): while an
    /// entry exists the instance neither opens nor starts a sign-in.
    signouts: Mutex<RemovalLog>,
    /// Bumped by every sign-out: a sign-in response of an older generation is dropped. Locked
    /// last when nested.
    generations: Mutex<HashMap<String, u64>>,
    /// One async lock per instance. Held across a whole sign-out (fence, token read, revoke,
    /// cleanup), a recovery, the credential write of a login and an open's window creation, so
    /// none of them interleaves with another. Taken before any of the locks above; never held
    /// while waiting for another instance's lock.
    instance_locks: Mutex<HashMap<String, Arc<AsyncMutex<()>>>>,
    observer: Mutex<Option<Observer>>,
    /// The `redirect_uri` each origin's last version answer allowed (ADR-0124): `wrapt://auth`
    /// only when the server listed it. An origin not in the map (no answer yet, or the request
    /// failed) gets the legacy callback.
    redirects: Mutex<HashMap<String, &'static str>>,
    /// The supervisor of the local server (OV3), set once at app start; none in most tests and
    /// on a build without a bundled server.
    local: OnceLock<Arc<dyn LocalControl>>,
    /// The runner mode of this computer (OV3, D5), set once at app start; none in most tests
    /// and on Windows.
    runner: OnceLock<Arc<dyn RunnerControl>>,
    /// The one-time allowances for the local instance's sign-in pages (OV3, D2). Locked alone.
    allowances: Mutex<Allowances>,
    /// The number of the latest navigation request (OS3h-2, D5): an open that started earlier
    /// shows nothing once a later one began. Closing the window counts as one.
    navigation: Arc<AtomicU64>,
    /// The number the launch took; the startup check's page shows only while it is the latest.
    launch_navigation: AtomicU64,
    /// The AI tools of this computer (local setup), set once at app start; none in most tests and
    /// on Windows.
    ai: OnceLock<Arc<dyn AiControl>>,
    /// Setting up a Wrapt on this computer: the answers of the question pages, in memory only,
    /// and the steps of the "Setting up" page. Locked alone.
    setup: Mutex<setup::SetupState>,
    /// A start of the local server the person asked for (Continue, the Start choice, "Try
    /// again") is under way: a repeat of it does nothing ([`Shell::claim_local_start`]).
    local_start: AtomicBool,
}

/// The claim on the person's start of the local server; dropping it ends the claim.
pub(super) struct LocalStart<'a>(&'a AtomicBool);

impl Drop for LocalStart<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// Told, with the current list, whenever the instance list or a stored token changed (OS3i's
/// supervisor starts and stops the notification watchers from it).
pub type Observer = Box<dyn Fn(&[Instance]) + Send + Sync>;

impl<A: InstanceApi, T: TokenStore, H: Host> Shell<A, T, H> {
    pub fn new(
        api: A,
        tokens: T,
        host: H,
        store: InstanceStore,
        data_dir: PathBuf,
        version: &str,
        clock: Box<dyn Fn() -> u64 + Send + Sync>,
    ) -> Self {
        // A damaged removal log is set aside; an unreadable directory means an empty log in
        // memory and the next write reports the real problem.
        let removals = RemovalLog::open(data_dir.join("removals.json"))
            .unwrap_or_else(|_| RemovalLog::empty(data_dir.join("removals.json")));
        let signouts = RemovalLog::open(data_dir.join("signouts.json"))
            .unwrap_or_else(|_| RemovalLog::empty(data_dir.join("signouts.json")));
        Self {
            api,
            tokens,
            host,
            version: version.to_owned(),
            data_dir,
            clock,
            store: Mutex::new(store),
            logins: Mutex::new(PendingLogins::new()),
            active: Mutex::new(HashMap::new()),
            removals: Mutex::new(removals),
            signouts: Mutex::new(signouts),
            generations: Mutex::new(HashMap::new()),
            instance_locks: Mutex::new(HashMap::new()),
            observer: Mutex::new(None),
            redirects: Mutex::new(HashMap::new()),
            local: OnceLock::new(),
            runner: OnceLock::new(),
            allowances: Mutex::new(Allowances::new()),
            navigation: Arc::new(AtomicU64::new(0)),
            launch_navigation: AtomicU64::new(0),
            ai: OnceLock::new(),
            setup: Mutex::new(setup::SetupState::default()),
            local_start: AtomicBool::new(false),
        }
    }

    /// Sets the observer (none by default, so the shell's own tests stay hermetic).
    pub fn set_observer(&self, observer: Observer) {
        *lock(&self.observer) = Some(observer);
    }

    /// The instance's lock (see `instance_locks`).
    async fn instance_lock(&self, id: &str) -> OwnedMutexGuard<()> {
        let mutex = Arc::clone(lock(&self.instance_locks).entry(id.to_owned()).or_default());
        mutex.lock_owned().await
    }

    fn changed(&self) {
        if let Some(observer) = lock(&self.observer).as_ref() {
            observer(&self.instances());
        }
    }

    #[must_use]
    pub const fn host(&self) -> &H {
        &self.host
    }

    #[must_use]
    pub fn version(&self) -> &str {
        &self.version
    }

    fn now(&self) -> u64 {
        (self.clock)()
    }

    fn notice(&self, notice: Notice) {
        self.host.show_page(&Page::Notice(notice));
    }

    /// Numbers a new navigation request (an open, the launch, the list asked for): one that
    /// started later wins.
    fn navigation(&self) -> u64 {
        self.navigation.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// Whether no navigation started after `ticket`.
    fn is_latest(&self, ticket: u64) -> bool {
        self.navigation.load(Ordering::SeqCst) == ticket
    }

    /// Shows the page of the navigation `ticket`, unless a later one started; the host asks at
    /// the moment the front changes, so a later request that finishes first always wins.
    fn show_for(&self, ticket: u64, page: &Page) -> bool {
        self.host.show_page_if(page, &|| self.is_latest(ticket))
    }

    /// "Switch Wrapt…" (the web app's account menu) and the tray's "Manage Wrapts…": the list
    /// comes to the front; the Wrapt that was there stays loaded behind it.
    pub fn show_switcher(&self) {
        let ticket = self.navigation();
        self.show_for(ticket, &Page::Picker);
    }

    /// The list's "Back": the Wrapt behind it comes back as it was, with no version check and no
    /// reload. `false` when no Wrapt is loaded.
    pub fn show_current(&self) -> bool {
        let ticket = self.navigation();
        self.host.show_current(&|| self.is_latest(ticket))
    }

    /// The app window was closed: whatever was still on its way to it (an open waiting for the
    /// local server or a version check) shows nothing, so the window stays closed.
    pub fn window_closed(&self) {
        self.navigation();
    }

    /// The Wrapt "Back" returns to.
    #[must_use]
    pub fn current_wrapt(&self) -> Option<String> {
        self.host.current_wrapt()
    }

    /// The registered instances, as copies.
    #[must_use]
    pub fn instances(&self) -> Vec<Instance> {
        lock(&self.store).list().to_vec()
    }

    fn instance(&self, id: &str) -> Result<Instance, ShellError> {
        lock(&self.store)
            .get(id)
            .cloned()
            .ok_or(ShellError::NotFound)
    }

    /// The picker's list, with whether a token is stored for each.
    #[must_use]
    pub fn list_instances(&self) -> Vec<InstanceView> {
        let current = self.host.current_wrapt();
        self.instances()
            .into_iter()
            .map(|i| InstanceView {
                current: current.as_deref() == Some(i.id.as_str()),
                signed_in: matches!(self.tokens.get(&i.id), Ok(Some(_))),
                id: i.id,
                name: i.name,
                origin: i.origin.as_str().to_owned(),
                last_used: i.last_used,
                local: i.local,
            })
            .collect()
    }

    // --- the version guard ---

    /// `GET /api/v1/version` and the `min_desktop_version` check.
    ///
    /// # Errors
    /// [`ShellError::Store`] for a bad address, [`ShellError::Api`] for an unreachable, malformed
    /// or too-new instance.
    pub async fn check_instance(&self, url: &str) -> Result<Checked, ShellError> {
        let origin = Origin::parse(url).map_err(StoreError::from)?;
        let answer = self.api.fetch_version(&origin).await;
        self.note_redirect(&origin, &answer);
        let info = answer?;
        version::check(&info, &self.version).map_err(ApiError::from)?;
        Ok(Checked {
            origin: origin.as_str().to_owned(),
            server_version: info.server_version,
        })
    }

    /// Remembers which callback the origin's version answer allows (`wrapt://auth` only when the
    /// server lists it); a failed answer forgets it, so the legacy callback is used.
    fn note_redirect(&self, origin: &Origin, answer: &Result<VersionInfo, ApiError>) {
        let redirect = version::redirect_uri_for(answer);
        let mut map = lock(&self.redirects);
        if redirect == LEGACY_REDIRECT_URI {
            map.remove(origin.as_str());
        } else {
            map.insert(origin.as_str().to_owned(), redirect);
        }
    }

    /// The `redirect_uri` to send to `origin`: the new callback only when the server said it
    /// accepts it, the legacy one otherwise.
    fn redirect_for(&self, origin: &Origin) -> &'static str {
        lock(&self.redirects)
            .get(origin.as_str())
            .copied()
            .unwrap_or(LEGACY_REDIRECT_URI)
    }

    /// The page to show when the guard does not pass, `None` when it does.
    async fn blocked_by(&self, instance: &Instance) -> Option<Page> {
        let answer = self.api.fetch_version(&instance.origin).await;
        self.note_redirect(&instance.origin, &answer);
        match answer {
            Ok(info) => match version::check(&info, &self.version) {
                Ok(()) => None,
                Err(VersionError::UpdateRequired { required, current }) => {
                    Some(Page::UpdateRequired { required, current })
                }
                Err(VersionError::Malformed) => Some(Page::Notice(Notice::BadVersionAnswer)),
            },
            Err(ApiError::Network) => Some(Page::Offline {
                name: instance.name.clone(),
            }),
            Err(_) => Some(Page::Notice(Notice::BadVersionAnswer)),
        }
    }

    /// App start: the version guard for every registered instance; the first one that fails shows
    /// its page, unless something was opened since the launch (an instance that needs the update
    /// is still blocked when it opens). Nothing is loaded here.
    pub async fn startup_check(&self) {
        let ticket = self.launch_navigation.load(Ordering::SeqCst);
        self.retry_removals().await;
        for instance in self.instances() {
            if let Some(page @ Page::UpdateRequired { .. }) = self.blocked_by(&instance).await {
                self.show_for(ticket, &page);
                return;
            }
        }
    }

    // --- instances ---

    /// Checks and registers an instance.
    ///
    /// # Errors
    /// Everything [`Self::check_instance`] and the store refuse; [`ShellError::Cleanup`] when an
    /// earlier removal of the same address could not be finished (its old data would stay
    /// reachable only through a lost id).
    pub async fn add_instance(&self, name: &str, url: &str) -> Result<Instance, ShellError> {
        let checked = self.check_instance(url).await?;
        let earlier = lock(&self.removals)
            .list()
            .iter()
            .find(|r| r.origin == checked.origin)
            .cloned();
        if let Some(removal) = earlier {
            self.finish_removal(&removal).await?;
        }
        let added = lock(&self.store).add(name, &checked.origin, self.now())?;
        self.host.instances_changed(&self.instances());
        self.changed();
        Ok(added)
    }

    /// Removes an instance, its token and its stored web data, and closes its window.
    ///
    /// The instance leaves the list at once, but a removal record stays on disk until the
    /// credential, the platform web store and the data directory are all gone, so a failure can be
    /// retried: call this again with the same id, or restart the app.
    ///
    /// # Errors
    /// [`ShellError::Store`] when the instance is unknown (and no removal is pending for it) or the
    /// records cannot be written; [`ShellError::Cleanup`] when a cleanup step failed.
    pub async fn remove_instance(&self, id: &str) -> Result<(), ShellError> {
        // The same per-instance lock as sign-out, open and login: held for the whole removal.
        let _guard = self.instance_lock(id).await;
        // A sign-out whose revoke the server has not confirmed: revoke now, with the token still
        // in the keychain; if that fails nothing is touched and the failure is returned.
        let unconfirmed = lock(&self.signouts)
            .get(id)
            .filter(|entry| !entry.revoked)
            .cloned();
        if let Some(entry) = unconfirmed
            && self.instance(id).is_ok()
        {
            self.revoke_unconfirmed(&entry).await?;
        }
        let removal = {
            let mut store = lock(&self.store);
            let mut log = lock(&self.removals);
            if let Some(instance) = store.get(id).cloned() {
                let removal = Removal {
                    id: instance.id.clone(),
                    origin: instance.origin.as_str().to_owned(),
                    revoked: false,
                };
                // The record first: a crash after the list changed must not lose the cleanup.
                log.add(removal.clone())?;
                if let Err(e) = store.remove(id) {
                    let _ = log.finish(id);
                    return Err(e.into());
                }
                // Ends every sign-in of the instance, so a response in flight is dropped.
                lock(&self.active).remove(id);
                // The removal covers everything a pending sign-out still had to do.
                let _ = lock(&self.signouts).finish(id);
                removal
            } else {
                log.get(id).cloned().ok_or(StoreError::NotFound)?
            }
        };
        lock(&self.logins).drop_instance(&removal.id);
        self.host.instances_changed(&self.instances());
        self.changed();
        self.finish_removal(&removal).await
    }

    /// The cleanup of one removal; every step runs, and the record goes only when all succeeded.
    async fn finish_removal(&self, removal: &Removal) -> Result<(), ShellError> {
        self.host.close_instance(&removal.id);
        let mut failed = self.tokens.delete(&removal.id).is_err();
        // The platform's own store (the macOS data store identified by the id).
        failed |= self.host.clear_web_data(&removal.id).await.is_err();
        // The data directory of Windows and Linux (and anything left on macOS).
        let dir = store_dir(&self.data_dir, &removal.id);
        if let Err(e) = std::fs::remove_dir_all(&dir)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            failed = true;
        }
        if failed {
            return Err(ShellError::Cleanup);
        }
        lock(&self.removals).finish(&removal.id)?;
        Ok(())
    }

    /// Retries every removal and sign-out that did not finish (at app start). Failures stay
    /// recorded.
    pub async fn retry_removals(&self) {
        let pending = lock(&self.removals).list().to_vec();
        for removal in pending {
            let _ = self.finish_removal(&removal).await;
        }
        let signouts = lock(&self.signouts).list().to_vec();
        for entry in signouts {
            if self.instance(&entry.id).is_ok() {
                let _guard = self.instance_lock(&entry.id).await;
                // Re-read under the lock: a sign-out may have finished it meanwhile.
                let current = lock(&self.signouts).get(&entry.id).cloned();
                if let Some(current) = current {
                    let _ = self.recover_signout(&current).await;
                }
            }
        }
    }

    // --- sign out (OS3i-2) ---

    /// Signs out of one instance: fence, revoke, delete the credential and stop the watcher,
    /// wipe the instance's web store. A no-op for an instance without a token.
    ///
    /// 1. The fence: pending logins are cancelled, the credential generation moves on (a
    ///    sign-in response in flight is dropped) and a `signouts.json` entry is written, which
    ///    keeps the instance from opening or signing in until the cleanup is done.
    /// 2. `POST /me/tokens:revokeCurrent`: 204 or 401 (already revoked) continue; any other
    ///    answer, or no answer, drops the entry and leaves everything as it was.
    /// 3. and 4. see [`Self::finish_signout`].
    ///
    /// # Errors
    /// [`ShellError::NotFound`]; [`ShellError::SignOut`] when the revoke did not go through (or
    /// the keychain could not be read); [`ShellError::SignOutCleanup`] when a cleanup step failed
    /// after the revoke (it is retried at the next start and before the instance opens).
    pub async fn sign_out(&self, id: &str) -> Result<(), ShellError> {
        let instance = self.instance(id)?;
        let _guard = self.instance_lock(id).await;
        // Re-check under the lock: the instance may have been removed while this waited.
        self.instance(id)?;
        let unfinished = lock(&self.signouts).get(id).cloned();
        if let Some(entry) = unfinished {
            return self.recover_signout(&entry).await;
        }
        let entry = Removal {
            id: instance.id.clone(),
            origin: instance.origin.as_str().to_owned(),
            revoked: false,
        };
        // 1. The fence, before the token is chosen: a login completing after it is dropped, one
        //    that completed before it (the credential write holds the same lock) is the token
        //    read below.
        lock(&self.logins).drop_instance(id);
        lock(&self.active).remove(id);
        self.bump_generation(id);
        lock(&self.signouts).add(entry.clone())?;
        let token = match self.tokens.get(id) {
            Ok(Some(token)) => token,
            Ok(None) => {
                let _ = lock(&self.signouts).finish(id);
                return Ok(());
            }
            Err(_) => {
                let _ = lock(&self.signouts).finish(id);
                return Err(ShellError::SignOut);
            }
        };
        // 2. The revoke. 401: the server already refuses this token.
        if self.revoke(&instance, &token).await.is_err() {
            let _ = lock(&self.signouts).finish(id);
            return Err(ShellError::SignOut);
        }
        self.finish_signout(&entry).await
    }

    /// Revokes the token and records the confirmation (204 or 401) in the journal.
    async fn revoke(&self, instance: &Instance, token: &Secret) -> Result<(), ShellError> {
        match self.api.revoke_current(&instance.origin, token).await {
            Ok(()) | Err(ApiError::Status(401)) => {}
            Err(_) => return Err(ShellError::SignOut),
        }
        lock(&self.signouts)
            .mark_revoked(&instance.id)
            .map_err(|_| ShellError::SignOut)
    }

    /// Resumes a journaled sign-out (the instance lock is held): an entry the server has not
    /// confirmed is revoked first, with the token still in the keychain; if that fails the entry
    /// and the token stay. Then the local cleanup.
    async fn recover_signout(&self, entry: &Removal) -> Result<(), ShellError> {
        if !entry.revoked {
            self.revoke_unconfirmed(entry).await?;
        }
        self.finish_signout(entry).await
    }

    /// Revokes the token of an unconfirmed sign-out entry (the instance lock is held), with the
    /// token still in the keychain.
    async fn revoke_unconfirmed(&self, entry: &Removal) -> Result<(), ShellError> {
        let instance = self.instance(&entry.id)?;
        match self.tokens.get(&entry.id) {
            Ok(Some(token)) => self.revoke(&instance, &token).await,
            // Nothing left to revoke.
            Ok(None) => Ok(()),
            Err(_) => Err(ShellError::SignOut),
        }
    }

    /// Steps 3 and 4 of a sign-out; every step runs, and the entry goes only when all succeeded.
    /// The keychain entry is deleted and the watchers are told (they stop and the badge share
    /// clears); then the instance's windows close and its platform web store is deleted, which
    /// removes the session cookie, IndexedDB caches, drafts and offline data. On macOS 13 and
    /// earlier the shared store cannot be cleared (ADR-0116): the windows close and the cookie
    /// stays until it expires or the person signs out in the web app.
    async fn finish_signout(&self, entry: &Removal) -> Result<(), ShellError> {
        let mut failed = self.tokens.delete(&entry.id).is_err();
        if !failed {
            self.changed();
        }
        self.host.close_instance(&entry.id);
        failed |= self.host.clear_web_data(&entry.id).await.is_err();
        let dir = store_dir(&self.data_dir, &entry.id);
        if let Err(e) = std::fs::remove_dir_all(&dir)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            failed = true;
        }
        // The tray offers "Sign out" only with a token.
        self.host.instances_changed(&self.instances());
        if failed {
            return Err(ShellError::SignOutCleanup);
        }
        lock(&self.signouts).finish(&entry.id)?;
        Ok(())
    }

    fn generation(&self, id: &str) -> u64 {
        lock(&self.generations).get(id).copied().unwrap_or(0)
    }

    fn bump_generation(&self, id: &str) {
        *lock(&self.generations).entry(id.to_owned()).or_insert(0) += 1;
    }

    /// Opens (or focuses) an instance's window, after the version guard. `destination` is a safe
    /// path with optional query and fragment (from a deep link). Without a stored token the
    /// system-browser sign-in starts and carries the destination.
    ///
    /// # Errors
    /// [`ShellError::NotFound`]; a window failure.
    pub async fn open_instance(
        &self,
        id: &str,
        destination: Option<&str>,
    ) -> Result<Opened, ShellError> {
        self.open_inner(id, destination, true).await
    }

    /// Finishes a journaled sign-out of the instance under its lock; `false` when it could not.
    async fn recovered(&self, id: &str) -> bool {
        let _guard = self.instance_lock(id).await;
        let unfinished = lock(&self.signouts).get(id).cloned();
        match unfinished {
            Some(entry) => self.recover_signout(&entry).await.is_ok(),
            None => true,
        }
    }

    async fn open_inner(
        &self,
        id: &str,
        destination: Option<&str>,
        auto_sign_in: bool,
    ) -> Result<Opened, ShellError> {
        let instance = self.instance(id)?;
        // A navigation request: when another one starts before this one shows anything, this one
        // shows nothing at all (D5).
        let ticket = self.navigation();
        // The local Wrapt: wait for the server first (the starting page shows meanwhile). Its
        // sign-in rules are not the system browser's (the local sign-in rules come with the
        // local entry's navigation rules), so no automatic sign-in here.
        let mut auto_sign_in = auto_sign_in;
        if instance.local {
            auto_sign_in = false;
            if !self.await_local(ticket).await {
                return Ok(Opened::Blocked);
            }
        }
        // A sign-out that did not finish: its cleanup first, or nothing loads.
        if !self.recovered(id).await {
            self.show_for(ticket, &Page::Notice(Notice::SignOutFailed));
            return Ok(Opened::Blocked);
        }
        let blocked = self.blocked_by(&instance).await;
        // The version check awaited: from here on the instance's lock is held until the window
        // exists, so a sign-out cannot run in between, and the journal is read again, since one
        // may have started and failed meanwhile (its store must not be loaded).
        let _guard = self.instance_lock(id).await;
        // The instance may have been removed while the version check was in flight, or moved to
        // another address (a re-point holds the same lock): nothing of the old address loads.
        if self.instance(id)?.origin != instance.origin {
            return Ok(Opened::Blocked);
        }
        let unfinished = lock(&self.signouts).get(id).cloned();
        if let Some(entry) = unfinished
            && self.recover_signout(&entry).await.is_err()
        {
            self.show_for(ticket, &Page::Notice(Notice::SignOutFailed));
            return Ok(Opened::Blocked);
        }
        if let Some(page) = blocked {
            self.show_for(ticket, &page);
            return Ok(Opened::Blocked);
        }
        // Every wait is over: a later request has the window now (checked again by the host at
        // the moment the front changes).
        if !self.is_latest(ticket) {
            return Ok(Opened::Blocked);
        }
        let url = destination
            .and_then(|d| instance.origin.join(d))
            .or_else(|| Url::parse(instance.origin.as_str()).ok())
            .ok_or(ShellError::NotFound)?;
        let show = Show::Front {
            // A destination, `/` included, is loaded; a plain open shows the page as it is.
            navigate: destination.is_some(),
            still_wanted: &|| self.is_latest(ticket),
        };
        match self.host.show_instance(&instance, &url, show) {
            Ok(true) => {}
            Ok(false) => return Ok(Opened::Blocked),
            Err(_) => {
                self.show_for(ticket, &Page::Notice(Notice::OpenFailed));
                return Ok(Opened::Blocked);
            }
        }
        if self.instance(id).is_err() {
            // Removed after the check above and before the window existed: undo the window.
            self.host.close_instance(id);
            return Err(ShellError::NotFound);
        }
        if instance.local {
            self.opened_set_up();
        }
        // Not fatal when it cannot be written: the window is open.
        let _ = lock(&self.store).touch(&instance.id, self.now());
        self.host.instances_changed(&self.instances());
        if auto_sign_in {
            match self.tokens.get(&instance.id) {
                Ok(None) => {
                    let destination = destination.filter(|d| instance.origin.join(d).is_some());
                    self.start_login(&instance, Purpose::SignIn, destination, true)?;
                }
                Ok(Some(_)) => {}
                Err(_) => self.notice(Notice::Keychain),
            }
        }
        Ok(Opened::Shown)
    }

    // --- sign-in ---

    /// The tray's and the picker's "Sign in": always starts a new sign-in.
    ///
    /// # Errors
    /// [`ShellError::NotFound`] and the errors of starting a login.
    pub async fn start_sign_in(&self, id: &str) -> Result<(), ShellError> {
        self.instance(id)?;
        if self.open_inner(id, None, false).await? == Opened::Blocked {
            return Ok(());
        }
        // Read again: a re-point may have moved the entry while the window opened.
        let instance = self.instance(id)?;
        self.start_login(&instance, Purpose::SignIn, None, false)
    }

    /// The window navigated to the instance's `/auth/login` (the navigation was cancelled).
    ///
    /// # Errors
    /// [`ShellError::NotFound`] and the errors of starting a login.
    pub fn on_login_navigation(
        &self,
        id: &str,
        purpose: Purpose,
        destination: Option<&str>,
    ) -> Result<(), ShellError> {
        let instance = self.instance(id)?;
        self.start_login(&instance, purpose, destination, true)
    }

    fn start_login(
        &self,
        instance: &Instance,
        purpose: Purpose,
        destination: Option<&str>,
        automatic: bool,
    ) -> Result<(), ShellError> {
        // No sign-in starts while a sign-out is unfinished.
        if lock(&self.signouts).get(&instance.id).is_some() {
            return Ok(());
        }
        let now = self.now();
        let sign_in = purpose == Purpose::SignIn;
        let label = window_label(&instance.id);
        let authorize_url = {
            let mut active = lock(&self.active);
            // An automatic trigger (the window opening without a token, the web app's own redirect
            // to /auth/login) joins a sign-in that is still waiting, however late it arrives;
            // only an explicit sign-in, a step-up or the expiry starts a new one.
            if automatic
                && sign_in
                && active
                    .get(&instance.id)
                    .is_some_and(|a| a.sign_in && now <= a.expires_at)
            {
                return Ok(());
            }
            let begun = lock(&self.logins).begin(
                &BeginRequest {
                    instance_id: &instance.id,
                    origin: &instance.origin,
                    purpose,
                    window_label: &label,
                    destination,
                    redirect_uri: self.redirect_for(&instance.origin),
                },
                now,
            )?;
            active.insert(
                instance.id.clone(),
                ActiveLogin {
                    state: begun.state,
                    expires_at: now + PENDING_TTL_SECS,
                    sign_in,
                },
            );
            begun.authorize_url
        };
        self.open_external(authorize_url.as_str())
    }

    /// The end of a system-browser sign-in: `wrapt://auth?code&state` (or the legacy `workplace://auth?...`).
    ///
    /// Returns the redemption to check shortly, `None` when nothing was redeemed.
    pub async fn complete_login(&self, code: &Secret, state: &str) -> Option<Redemption> {
        let taken = lock(&self.logins).take(state, self.now());
        let pending = match taken {
            Ok(p) => p,
            Err(LoginError::Expired) => {
                self.notice(Notice::ExpiredSignIn);
                return None;
            }
            Err(_) => {
                self.notice(Notice::UnknownSignIn);
                return None;
            }
        };
        let Ok(instance) = self.instance(&pending.instance_id) else {
            self.notice(Notice::UnknownSignIn);
            return None;
        };
        let generation = self.generation(&instance.id);
        let exchanged = self
            .api
            .exchange_code(
                &instance.origin,
                code,
                pending.verifier(),
                pending.redirect_uri,
            )
            .await;
        // The exchange awaited: the instance may be gone and a newer sign-in may have replaced this
        // one. Check both and store the token under the same locks, so a removal cannot slip in
        // between and an older response never overwrites a newer sign-in.
        // The credential write holds the instance's lock, which a sign-out holds from its fence to
        // its end: this either ran before the fence (the sign-out then reads and revokes this
        // token) or sees the new generation and is dropped.
        let guard = self.instance_lock(&instance.id).await;
        let mut keychain_failed = false;
        let grant = {
            let store = lock(&self.store);
            let mut active = lock(&self.active);
            let current = store.get(&instance.id).is_some()
                && active.get(&instance.id).is_some_and(|a| a.state == state)
                && self.generation(&instance.id) == generation;
            if !current {
                return None;
            }
            let grant = match exchanged {
                Ok(grant) => grant,
                Err(e) => {
                    active.remove(&instance.id);
                    drop(active);
                    drop(store);
                    self.notice(if e == ApiError::Network {
                        Notice::Unreachable
                    } else {
                        // The error page is in the picker, never in the instance window.
                        Notice::SignInFailed
                    });
                    return None;
                }
            };
            active.remove(&instance.id);
            if pending.purpose == Purpose::SignIn {
                // Only a sign-in has a token; a step-up answer never touches the keychain.
                let Some(token) = grant.access_token.as_ref() else {
                    drop(active);
                    drop(store);
                    self.notice(Notice::SignInFailed);
                    return None;
                };
                keychain_failed = self.tokens.set(&instance.id, token).is_err();
            }
            grant
        };
        drop(guard);
        if pending.purpose == Purpose::SignIn && !keychain_failed {
            // A new token: the instance's watcher starts, or restarts with it, and the tray
            // offers "Sign out".
            self.changed();
            self.host.instances_changed(&self.instances());
        }
        if keychain_failed {
            // The session still works; the next open will ask to sign in again.
            self.notice(Notice::Keychain);
        }
        let Ok(script) = session_script(
            &grant.ticket,
            pending.binding(),
            pending.destination.as_deref(),
        ) else {
            self.notice(Notice::SignInFailed);
            return None;
        };
        let loads_before = self.host.load_count(&pending.window_label);
        if self.host.eval(&pending.window_label, script).is_err() {
            self.notice(Notice::NoWindow);
            return None;
        }
        Some(Redemption {
            label: pending.window_label.clone(),
            loads_before,
        })
    }

    /// Called a little after [`Self::complete_login`]: the redemption script navigates the window
    /// when it succeeds (`location.assign`); a window that started no new load did not get its
    /// session, which the script cannot report itself.
    pub fn check_redemption(&self, redemption: &Redemption) {
        if self.host.load_count(&redemption.label) == redemption.loads_before {
            self.notice(Notice::SignInIncomplete);
        }
    }

    // --- deep links and the system browser ---

    /// Handles one `wrapt://` (or legacy `workplace://`) link (from the OS, or a second launch's arguments).
    ///
    /// `raw` is text the shell received verbatim (a second launch's arguments): the strict parser
    /// sees it all. See [`Self::handle_delivered_link`] for the deep-link plugin's links.
    pub async fn handle_deep_link(&self, raw: &str) -> Option<Redemption> {
        self.handle_parsed(deeplink::parse(raw)).await
    }

    /// Handles one link the deep-link plugin delivered as an already parsed `Url`; see
    /// [`deeplink::parse_delivered`] for what that means for the checks.
    pub async fn handle_delivered_link(&self, url: &Url) -> Option<Redemption> {
        self.handle_parsed(deeplink::parse_delivered(url)).await
    }

    async fn handle_parsed(
        &self,
        parsed: Result<DeepLink, deeplink::DeepLinkError>,
    ) -> Option<Redemption> {
        let Ok(link) = parsed else {
            self.notice(Notice::InvalidLink);
            return None;
        };
        if let DeepLink::Auth { code, state } = &link {
            return self.complete_login(code, state).await;
        }
        let rest = match &link {
            DeepLink::Open { rest, .. } => rest.clone(),
            DeepLink::Auth { .. } => return None,
        };
        match deeplink::resolve(&link, &self.instances())? {
            Resolution::AddInstance { origin } => {
                self.host.show_page(&Page::Join {
                    origin: Some(origin),
                });
            }
            Resolution::Navigate { instance_id, .. } => {
                if self.open_instance(&instance_id, Some(&rest)).await.is_err() {
                    self.notice(Notice::OpenFailed);
                }
            }
        }
        None
    }

    /// The one way to open something in the system browser: `external::validate` first.
    ///
    /// # Errors
    /// [`ShellError::External`] for a URL the rule refuses (nothing is opened);
    /// [`ShellError::Host`] when the browser fails.
    pub fn open_external(&self, raw: &str) -> Result<(), ShellError> {
        let url = external::validate(raw)?;
        self.host.open_external(&url)?;
        Ok(())
    }
}

pub mod local;
mod localsignin;
mod moved;
mod repoint;
mod runner;
pub mod setup;
mod start;
pub use local::{LocalOpen, LocalView};
pub use setup::{ConnectResult, SetupOptions, SetupView, TakenSetup};
pub use start::Joined;

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests;

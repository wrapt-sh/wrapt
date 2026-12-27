use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use super::*;
use crate::api::{AuthOptions, TokenGrant};
use crate::nav::Navigation;
use crate::pkce::s256;
use crate::tokens::{MemoryTokenStore, TokenError};
use crate::version::VersionInfo;

const SHELL_VERSION: &str = "0.1.0";

// --- fakes ---

#[derive(Clone)]
struct FakeApi(Arc<ApiInner>);

/// A fake version answer: (server version, minimum desktop version).
type VersionAnswer = Result<(String, String), ApiError>;

struct ApiInner {
    version: Mutex<Result<(String, String), ApiError>>,
    grant: Mutex<Result<serde_json::Value, ApiError>>,
    version_calls: Mutex<u32>,
    exchanges: Mutex<Vec<(String, String, String)>>,
    /// The `redirect_uri` of every exchange.
    exchange_redirects: Mutex<Vec<String>>,
    /// The `desktop_callbacks` the fake version answer carries (`None`: the field is absent).
    callbacks: Mutex<Option<Vec<String>>>,
    exchange_gate: Mutex<Option<Arc<AtomicBool>>>,
    version_gate: Mutex<Option<Arc<AtomicBool>>>,
    revoke: Mutex<Result<(), ApiError>>,
    revokes: Mutex<Vec<(String, String)>>,
    revoke_gate: Mutex<Option<Arc<AtomicBool>>>,
    /// What `GET /auth/options` answers, and the origins it was asked for.
    options: Mutex<Result<AuthOptions, ApiError>>,
    options_calls: Mutex<Vec<String>>,
    /// What `fetch_moved` answers, by origin.
    moved: Mutex<HashMap<String, crate::moved::MovedFacts>>,
    /// A version answer for one origin only (the others get `version`).
    origin_versions: Mutex<HashMap<String, VersionAnswer>>,
    /// A gate for one origin's version checks only.
    origin_gates: Mutex<HashMap<String, Arc<AtomicBool>>>,
    /// A gate for the next `/auth/options` reads.
    options_gate: Mutex<Option<Arc<AtomicBool>>>,
}

/// Suspends the caller (cooperatively) until the gate is opened.
async fn wait_open(gate: Option<Arc<AtomicBool>>) {
    if let Some(gate) = gate {
        while !gate.load(Ordering::SeqCst) {
            tokio::task::yield_now().await;
        }
    }
}

/// Lets the other side of a `join!` run until `done` holds (bounded).
async fn until(mut done: impl FnMut() -> bool) {
    for _ in 0..10_000 {
        if done() {
            return;
        }
        tokio::task::yield_now().await;
    }
    panic!("the condition was never reached");
}

impl FakeApi {
    fn new() -> Self {
        Self(Arc::new(ApiInner {
            version: Mutex::new(Ok(("1.0.0".into(), "0".into()))),
            grant: Mutex::new(Ok(serde_json::json!({
                "ticket": "TICKET-abc",
                "access_token": "pat-secret-value",
                "token_expires_in": 3600,
                "scope": "tasks:read"
            }))),
            version_calls: Mutex::new(0),
            exchanges: Mutex::new(Vec::new()),
            exchange_redirects: Mutex::new(Vec::new()),
            callbacks: Mutex::new(None),
            exchange_gate: Mutex::new(None),
            version_gate: Mutex::new(None),
            revoke: Mutex::new(Ok(())),
            revokes: Mutex::new(Vec::new()),
            revoke_gate: Mutex::new(None),
            options: Mutex::new(Ok(AuthOptions::default())),
            options_calls: Mutex::new(Vec::new()),
            moved: Mutex::new(HashMap::new()),
            origin_versions: Mutex::new(HashMap::new()),
            origin_gates: Mutex::new(HashMap::new()),
            options_gate: Mutex::new(None),
        }))
    }
    /// The next `/auth/options` reads answer only after the returned gate is opened.
    fn gate_options(&self) -> Arc<AtomicBool> {
        let gate = Arc::new(AtomicBool::new(false));
        *self.0.options_gate.lock().unwrap() = Some(Arc::clone(&gate));
        gate
    }
    /// The version answer of one origin (`https://host`, no trailing slash).
    fn set_origin_version(&self, origin: &str, answer: Result<(&str, &str), ApiError>) {
        self.0.origin_versions.lock().unwrap().insert(
            origin.to_owned(),
            answer.map(|(s, m)| (s.to_owned(), m.to_owned())),
        );
    }
    /// The version checks of one origin answer only after the returned gate is opened.
    fn gate_origin(&self, origin: &str) -> Arc<AtomicBool> {
        let gate = Arc::new(AtomicBool::new(false));
        self.0
            .origin_gates
            .lock()
            .unwrap()
            .insert(origin.to_owned(), Arc::clone(&gate));
        gate
    }
    fn set_moved(&self, origin: &str, facts: crate::moved::MovedFacts) {
        self.0
            .moved
            .lock()
            .unwrap()
            .insert(origin.to_owned(), facts);
    }
    fn set_options(&self, options: Result<AuthOptions, ApiError>) {
        *self.0.options.lock().unwrap() = options;
    }
    /// The origin of every `/auth/options` read.
    fn options_calls(&self) -> Vec<String> {
        self.0.options_calls.lock().unwrap().clone()
    }
    fn set_min(&self, min: &str) {
        *self.0.version.lock().unwrap() = Ok(("1.0.0".into(), min.into()));
    }
    fn set_callbacks(&self, callbacks: &[&str]) {
        *self.0.callbacks.lock().unwrap() =
            Some(callbacks.iter().map(|c| (*c).to_owned()).collect());
    }
    fn exchange_redirects(&self) -> Vec<String> {
        self.0.exchange_redirects.lock().unwrap().clone()
    }
    fn set_version_error(&self, e: ApiError) {
        *self.0.version.lock().unwrap() = Err(e);
    }
    fn set_grant(&self, g: Result<serde_json::Value, ApiError>) {
        *self.0.grant.lock().unwrap() = g;
    }
    /// The next exchange answers only after the returned gate is opened.
    fn gate_exchange(&self) -> Arc<AtomicBool> {
        let gate = Arc::new(AtomicBool::new(false));
        *self.0.exchange_gate.lock().unwrap() = Some(Arc::clone(&gate));
        gate
    }
    /// The next version checks answer only after the returned gate is opened.
    fn gate_version(&self) -> Arc<AtomicBool> {
        let gate = Arc::new(AtomicBool::new(false));
        *self.0.version_gate.lock().unwrap() = Some(Arc::clone(&gate));
        gate
    }
    fn set_revoke(&self, r: Result<(), ApiError>) {
        *self.0.revoke.lock().unwrap() = r;
    }
    /// The next revoke answers only after the returned gate is opened.
    fn gate_revoke(&self) -> Arc<AtomicBool> {
        let gate = Arc::new(AtomicBool::new(false));
        *self.0.revoke_gate.lock().unwrap() = Some(Arc::clone(&gate));
        gate
    }
    /// (origin, token) of every self-revoke call.
    fn revokes(&self) -> Vec<(String, String)> {
        self.0.revokes.lock().unwrap().clone()
    }
    fn exchanges(&self) -> Vec<(String, String, String)> {
        self.0.exchanges.lock().unwrap().clone()
    }
    fn version_calls(&self) -> u32 {
        *self.0.version_calls.lock().unwrap()
    }
}

impl InstanceApi for FakeApi {
    async fn fetch_version(&self, origin: &Origin) -> Result<VersionInfo, ApiError> {
        *self.0.version_calls.lock().unwrap() += 1;
        let own_gate = self
            .0
            .origin_gates
            .lock()
            .unwrap()
            .get(origin.as_str())
            .cloned();
        let gate = own_gate.or_else(|| self.0.version_gate.lock().unwrap().clone());
        wait_open(gate).await;
        let own = self
            .0
            .origin_versions
            .lock()
            .unwrap()
            .get(origin.as_str())
            .cloned();
        own.unwrap_or_else(|| self.0.version.lock().unwrap().clone())
            .map(|(s, m)| VersionInfo {
                server_version: s,
                min_desktop_version: m,
                desktop_callbacks: self.0.callbacks.lock().unwrap().clone().unwrap_or_default(),
            })
    }

    async fn fetch_options(&self, origin: &Origin) -> Result<AuthOptions, ApiError> {
        self.0
            .options_calls
            .lock()
            .unwrap()
            .push(origin.as_str().to_owned());
        let gate = self.0.options_gate.lock().unwrap().clone();
        wait_open(gate).await;
        self.0.options.lock().unwrap().clone()
    }

    async fn fetch_moved(&self, origin: &Origin) -> Option<crate::moved::MovedFacts> {
        self.0.moved.lock().unwrap().get(origin.as_str()).cloned()
    }

    async fn revoke_current(&self, origin: &Origin, token: &Secret) -> Result<(), ApiError> {
        self.0
            .revokes
            .lock()
            .unwrap()
            .push((origin.as_str().to_owned(), token.expose().to_owned()));
        let gate = self.0.revoke_gate.lock().unwrap().clone();
        wait_open(gate).await;
        self.0.revoke.lock().unwrap().clone()
    }

    async fn exchange_code(
        &self,
        origin: &Origin,
        code: &Secret,
        verifier: &Secret,
        redirect_uri: &str,
    ) -> Result<TokenGrant, ApiError> {
        self.0
            .exchange_redirects
            .lock()
            .unwrap()
            .push(redirect_uri.to_owned());
        self.0.exchanges.lock().unwrap().push((
            origin.as_str().to_owned(),
            code.expose().to_owned(),
            verifier.expose().to_owned(),
        ));
        let gate = self.0.exchange_gate.lock().unwrap().clone();
        wait_open(gate).await;
        match self.0.grant.lock().unwrap().clone() {
            Ok(v) => Ok(serde_json::from_value(v).unwrap()),
            Err(e) => Err(e),
        }
    }
}

#[derive(Clone)]
struct SharedTokens(Arc<MemoryTokenStore>);

impl TokenStore for SharedTokens {
    fn set(&self, id: &str, t: &Secret) -> Result<(), TokenError> {
        self.0.set(id, t)
    }
    fn get(&self, id: &str) -> Result<Option<Secret>, TokenError> {
        self.0.get(id)
    }
    fn delete(&self, id: &str) -> Result<(), TokenError> {
        self.0.delete(id)
    }
}

struct FailingTokens;

impl TokenStore for FailingTokens {
    fn set(&self, _: &str, _: &Secret) -> Result<(), TokenError> {
        Err(TokenError::Store("locked".into()))
    }
    fn get(&self, _: &str) -> Result<Option<Secret>, TokenError> {
        Ok(None)
    }
    fn delete(&self, _: &str) -> Result<(), TokenError> {
        Ok(())
    }
}

#[derive(Clone, Default)]
struct FakeHost(Arc<HostInner>);

#[derive(Default)]
struct HostInner {
    shown: Mutex<Vec<(String, String)>>,
    pages: Mutex<Vec<Page>>,
    evals: Mutex<Vec<(String, String)>>,
    external: Mutex<Vec<String>>,
    closed: Mutex<Vec<String>>,
    loads: Mutex<HashMap<String, u64>>,
    no_window: Mutex<bool>,
    /// "close:<id>" and "clear:<id>", in call order.
    events: Mutex<Vec<String>>,
    fail_clear: AtomicBool,
    folders: Mutex<Vec<PathBuf>>,
    /// The one window, as `TauriHost` keeps it.
    screen: Mutex<crate::screen::Screen>,
    /// Every Wrapt `show_current` brought back.
    currents: Mutex<Vec<String>>,
    /// (label, url, navigate) of every `Show::Front` that came to the front.
    navigations: Mutex<Vec<(String, String, bool)>>,
    /// Runs once inside the next transition, before its `still_wanted` is asked: a later request
    /// that completes while an earlier one is inside the host.
    before_commit: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// (label, url) of every webview loaded hidden (the front never changes for them).
    hidden: Mutex<Vec<(String, String)>>,
    /// The next hidden loads fail as a webview that cannot be made.
    fail_hidden: AtomicBool,
}

impl FakeHost {
    fn shown(&self) -> Vec<(String, String)> {
        self.0.shown.lock().unwrap().clone()
    }
    fn pages(&self) -> Vec<Page> {
        self.0.pages.lock().unwrap().clone()
    }
    fn evals(&self) -> Vec<(String, String)> {
        self.0.evals.lock().unwrap().clone()
    }
    fn external(&self) -> Vec<String> {
        self.0.external.lock().unwrap().clone()
    }
    fn events(&self) -> Vec<String> {
        self.0.events.lock().unwrap().clone()
    }
    fn folders(&self) -> Vec<PathBuf> {
        self.0.folders.lock().unwrap().clone()
    }
    fn set_fail_clear(&self, fail: bool) {
        self.0.fail_clear.store(fail, Ordering::SeqCst);
    }
    fn front(&self) -> Option<crate::screen::Front> {
        self.0.screen.lock().unwrap().front().cloned()
    }
    fn currents(&self) -> Vec<String> {
        self.0.currents.lock().unwrap().clone()
    }
    fn navigations(&self) -> Vec<(String, String, bool)> {
        self.0.navigations.lock().unwrap().clone()
    }
    fn hidden(&self) -> Vec<(String, String)> {
        self.0.hidden.lock().unwrap().clone()
    }
    fn set_fail_hidden(&self, fail: bool) {
        self.0.fail_hidden.store(fail, Ordering::SeqCst);
    }
    /// The next transition runs `f` first (see `before_commit`).
    fn before_commit(&self, f: impl FnOnce() + Send + 'static) {
        *self.0.before_commit.lock().unwrap() = Some(Box::new(f));
    }
    fn run_before_commit(&self) {
        let hook = self.0.before_commit.lock().unwrap().take();
        if let Some(hook) = hook {
            hook();
        }
    }
    /// What a later Switch does inside the host: the list comes to the front.
    fn switch_now(&self) {
        self.0.pages.lock().unwrap().push(Page::Picker);
        self.0.screen.lock().unwrap().show_page();
    }
    fn bump_loads(&self, label: &str) {
        *self
            .0
            .loads
            .lock()
            .unwrap()
            .entry(label.into())
            .or_default() += 1;
    }
}

impl Host for FakeHost {
    fn show_instance(
        &self,
        instance: &Instance,
        url: &Url,
        show: Show<'_>,
    ) -> Result<bool, HostError> {
        let label = window_label(&instance.id);
        match show {
            Show::InPlace => {
                self.0
                    .shown
                    .lock()
                    .unwrap()
                    .push((label, url.as_str().to_owned()));
                Ok(false)
            }
            Show::Front {
                navigate,
                still_wanted,
            } => {
                self.run_before_commit();
                if !still_wanted() {
                    return Ok(false);
                }
                self.0
                    .shown
                    .lock()
                    .unwrap()
                    .push((label.clone(), url.as_str().to_owned()));
                self.0
                    .navigations
                    .lock()
                    .unwrap()
                    .push((label, url.as_str().to_owned(), navigate));
                self.0.screen.lock().unwrap().show_wrapt(&instance.id);
                Ok(true)
            }
        }
    }
    fn load_instance_hidden(
        &self,
        instance: &Instance,
        url: &Url,
        still_wanted: &dyn Fn() -> bool,
    ) -> Result<bool, HostError> {
        self.run_before_commit();
        if self.0.fail_hidden.load(Ordering::SeqCst) {
            return Err(HostError);
        }
        if !still_wanted() {
            return Ok(false);
        }
        self.0
            .hidden
            .lock()
            .unwrap()
            .push((window_label(&instance.id), url.as_str().to_owned()));
        Ok(true)
    }
    fn close_instance(&self, id: &str) {
        self.0.events.lock().unwrap().push(format!("close:{id}"));
        self.0.closed.lock().unwrap().push(id.to_owned());
        self.0.screen.lock().unwrap().close_wrapt(id);
    }
    fn show_page_if(&self, page: &Page, still_wanted: &dyn Fn() -> bool) -> bool {
        self.run_before_commit();
        if !still_wanted() {
            return false;
        }
        self.0.pages.lock().unwrap().push(page.clone());
        self.0.screen.lock().unwrap().show_page();
        true
    }
    fn current_wrapt(&self) -> Option<String> {
        self.0
            .screen
            .lock()
            .unwrap()
            .return_target()
            .map(str::to_owned)
    }
    fn show_current(&self, still_wanted: &dyn Fn() -> bool) -> bool {
        self.run_before_commit();
        if !still_wanted() {
            return false;
        }
        let mut screen = self.0.screen.lock().unwrap();
        let Some(id) = screen.return_target().map(str::to_owned) else {
            return false;
        };
        screen.show_wrapt(&id);
        self.0.currents.lock().unwrap().push(id);
        true
    }
    fn eval(&self, label: &str, script: String) -> Result<(), HostError> {
        if *self.0.no_window.lock().unwrap() {
            return Err(HostError);
        }
        self.0
            .evals
            .lock()
            .unwrap()
            .push((label.to_owned(), script));
        Ok(())
    }
    fn load_count(&self, label: &str) -> u64 {
        self.0
            .loads
            .lock()
            .unwrap()
            .get(label)
            .copied()
            .unwrap_or(0)
    }
    fn open_external(&self, url: &Url) -> Result<(), HostError> {
        self.0
            .external
            .lock()
            .unwrap()
            .push(url.as_str().to_owned());
        Ok(())
    }
    fn open_folder(&self, path: &Path) -> Result<(), HostError> {
        self.0.folders.lock().unwrap().push(path.to_path_buf());
        Ok(())
    }
    fn instances_changed(&self, _: &[Instance]) {}
    async fn clear_web_data(&self, id: &str) -> Result<(), HostError> {
        self.0.events.lock().unwrap().push(format!("clear:{id}"));
        if self.0.fail_clear.load(Ordering::SeqCst) {
            Err(HostError)
        } else {
            Ok(())
        }
    }
}

type TestShell<T> = Shell<FakeApi, T, FakeHost>;

struct Rig {
    shell: TestShell<SharedTokens>,
    api: FakeApi,
    host: FakeHost,
    tokens: Arc<MemoryTokenStore>,
    clock: Arc<AtomicU64>,
    dir: tempfile::TempDir,
    id: String,
}

fn rig() -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let mut store = InstanceStore::open(dir.path().join("instances.json")).unwrap();
    let added = store.add("Work", "https://work.example", 1).unwrap();
    let api = FakeApi::new();
    let host = FakeHost::default();
    let tokens = Arc::new(MemoryTokenStore::new());
    let clock = Arc::new(AtomicU64::new(1000));
    let c = Arc::clone(&clock);
    let shell = Shell::new(
        api.clone(),
        SharedTokens(Arc::clone(&tokens)),
        host.clone(),
        store,
        dir.path().to_path_buf(),
        SHELL_VERSION,
        Box::new(move || c.load(Ordering::SeqCst)),
    );
    Rig {
        shell,
        api,
        host,
        tokens,
        clock,
        dir,
        id: added.id,
    }
}

fn query(url: &str, key: &str) -> Option<String> {
    Url::parse(url)
        .unwrap()
        .query_pairs()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.into_owned())
}

fn auth_link(state: &str) -> String {
    format!("workplace://auth?code=CODE_abc123&state={state}")
}

fn last_state(host: &FakeHost) -> String {
    query(host.external().last().unwrap(), "state").unwrap()
}

// --- tests ---

#[tokio::test]
async fn full_sign_in_sequence() {
    let r = rig();
    assert_eq!(
        r.shell.open_instance(&r.id, None).await.unwrap(),
        Opened::Shown
    );
    let label = window_label(&r.id);
    assert_eq!(
        r.host.shown(),
        vec![(label.clone(), "https://work.example/".into())]
    );
    // No token: the sign-in starts in the system browser.
    let authorize = r.host.external().pop().unwrap();
    assert!(authorize.starts_with("https://work.example/auth/desktop/authorize?"));
    let state = query(&authorize, "state").unwrap();

    assert!(r.shell.handle_deep_link(&auth_link(&state)).await.is_some());

    // The exchange used the verifier whose challenge was in the authorize URL.
    let ex = r.api.exchanges();
    assert_eq!(ex.len(), 1);
    assert_eq!(ex[0].0, "https://work.example");
    assert_eq!(ex[0].1, "CODE_abc123");
    assert_eq!(s256(&ex[0].2), query(&authorize, "code_challenge").unwrap());
    // The token went to the keychain, and only there.
    assert_eq!(
        r.tokens.get(&r.id).unwrap().unwrap().expose(),
        "pat-secret-value"
    );
    // The ticket is redeemed in the initiating window, with the server's own redirect.
    let evals = r.host.evals();
    assert_eq!(evals.len(), 1);
    assert_eq!(evals[0].0, label);
    assert!(evals[0].1.contains("TICKET-abc"));
    assert!(evals[0].1.contains("/auth/desktop/session"));
    assert!(evals[0].1.contains("const d=null"));
    assert!(!evals[0].1.contains("pat-secret-value"));
    assert!(
        !evals[0].1.contains(&ex[0].2),
        "the verifier never reaches the page"
    );
    assert!(r.host.pages().is_empty(), "no notice on success");
}

/// Opens the instance (which asks for the version) and returns the authorize URL.
async fn authorize_url(r: &Rig) -> String {
    r.shell.open_instance(&r.id, None).await.unwrap();
    r.host.external().pop().unwrap()
}

#[tokio::test]
async fn a_new_server_gets_the_wrapt_redirect_and_the_token_request_repeats_it() {
    let r = rig();
    r.api.set_callbacks(&["wrapt://auth", "workplace://auth"]);
    let authorize = authorize_url(&r).await;
    assert_eq!(
        query(&authorize, "redirect_uri").as_deref(),
        Some("wrapt://auth")
    );
    let state = query(&authorize, "state").unwrap();
    let link = format!("wrapt://auth?code=CODE_abc123&state={state}");
    assert!(r.shell.handle_deep_link(&link).await.is_some());
    assert_eq!(r.api.exchange_redirects(), vec!["wrapt://auth".to_owned()]);
}

#[tokio::test]
async fn an_old_server_without_the_field_gets_the_legacy_redirect() {
    let r = rig();
    let authorize = authorize_url(&r).await;
    // legacy (ADR-0124): removed in WR3
    assert_eq!(
        query(&authorize, "redirect_uri").as_deref(),
        Some("workplace://auth")
    );
    let state = query(&authorize, "state").unwrap();
    assert!(r.shell.handle_deep_link(&auth_link(&state)).await.is_some());
    assert_eq!(
        r.api.exchange_redirects(),
        vec!["workplace://auth".to_owned()]
    );
}

#[tokio::test]
async fn a_failed_version_request_gets_the_legacy_redirect() {
    let r = rig();
    // The server first said it accepts the new callback, then the request fails.
    r.api.set_callbacks(&["wrapt://auth"]);
    r.shell
        .check_instance("https://work.example")
        .await
        .unwrap();
    r.api.set_version_error(ApiError::Network);
    assert!(
        r.shell
            .check_instance("https://work.example")
            .await
            .is_err()
    );
    r.shell
        .on_login_navigation(&r.id, Purpose::SignIn, None)
        .unwrap();
    let authorize = r.host.external().pop().unwrap();
    // legacy (ADR-0124): removed in WR3
    assert_eq!(
        query(&authorize, "redirect_uri").as_deref(),
        Some("workplace://auth")
    );
}

#[tokio::test]
async fn step_up_stores_no_token_and_redeems_in_the_window() {
    let r = rig();
    r.tokens
        .set(&r.id, &Secret::new("old-token".into()))
        .unwrap();
    r.api
        .set_grant(Ok(serde_json::json!({"ticket": "TICKET-up"})));
    r.shell
        .on_login_navigation(
            &r.id,
            Purpose::StepUp {
                return_path: "/settings".into(),
            },
            None,
        )
        .unwrap();
    let authorize = r.host.external().pop().unwrap();
    assert_eq!(query(&authorize, "step_up").as_deref(), Some("1"));
    assert_eq!(query(&authorize, "return").as_deref(), Some("/settings"));
    let state = query(&authorize, "state").unwrap();

    assert!(r.shell.handle_deep_link(&auth_link(&state)).await.is_some());

    assert_eq!(r.tokens.get(&r.id).unwrap().unwrap().expose(), "old-token");
    let evals = r.host.evals();
    assert_eq!(evals.len(), 1);
    assert!(evals[0].1.contains("TICKET-up"));
    assert!(r.host.pages().is_empty());
}

#[tokio::test]
async fn a_replayed_link_is_ignored_with_a_notice() {
    let r = rig();
    r.shell.open_instance(&r.id, None).await.unwrap();
    let link = auth_link(&last_state(&r.host));
    assert!(r.shell.handle_deep_link(&link).await.is_some());
    assert!(r.shell.handle_deep_link(&link).await.is_none());
    assert_eq!(r.api.exchanges().len(), 1);
    assert_eq!(r.host.evals().len(), 1);
    assert_eq!(r.host.pages(), vec![Page::Notice(Notice::UnknownSignIn)]);
}

#[tokio::test]
async fn an_unknown_state_is_ignored() {
    let r = rig();
    assert!(
        r.shell
            .handle_deep_link(&auth_link("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"))
            .await
            .is_none()
    );
    assert!(r.api.exchanges().is_empty());
    assert_eq!(r.host.pages(), vec![Page::Notice(Notice::UnknownSignIn)]);
}

#[tokio::test]
async fn an_expired_sign_in_is_refused_before_any_exchange() {
    let r = rig();
    r.shell.open_instance(&r.id, None).await.unwrap();
    let link = auth_link(&last_state(&r.host));
    r.clock.fetch_add(301, Ordering::SeqCst);
    assert!(r.shell.handle_deep_link(&link).await.is_none());
    assert!(r.api.exchanges().is_empty());
    assert_eq!(r.host.pages(), vec![Page::Notice(Notice::ExpiredSignIn)]);
}

#[tokio::test]
async fn an_unregistered_host_asks_to_add_and_loads_nothing() {
    let r = rig();
    r.shell
        .handle_deep_link("workplace://other.example/t/T-1")
        .await;
    assert_eq!(
        r.host.pages(),
        vec![Page::Join {
            origin: Some(Origin::parse("https://other.example").unwrap())
        }]
    );
    assert!(r.host.shown().is_empty());
    assert!(r.host.external().is_empty());
    assert_eq!(r.api.version_calls(), 0);
}

#[tokio::test]
async fn a_signed_out_deep_link_destination_is_restored_after_sign_in() {
    let r = rig();
    r.shell
        .handle_deep_link("workplace://work.example/t/T-7?tab=2#c1")
        .await;
    assert_eq!(
        r.host.shown(),
        vec![(
            window_label(&r.id),
            "https://work.example/t/T-7?tab=2#c1".into()
        )]
    );
    let state = last_state(&r.host);
    assert!(r.shell.handle_deep_link(&auth_link(&state)).await.is_some());
    let script = r.host.evals().pop().unwrap().1;
    assert!(script.contains(r#"const d="/t/T-7?tab=2#c1""#), "{script}");
}

#[tokio::test]
async fn a_signed_in_deep_link_just_navigates() {
    let r = rig();
    r.tokens.set(&r.id, &Secret::new("t".into())).unwrap();
    r.shell
        .handle_deep_link("workplace://work.example/t/T-7")
        .await;
    assert_eq!(r.host.shown().len(), 1);
    assert!(r.host.external().is_empty());
}

#[tokio::test]
async fn the_version_guard_blocks_a_registered_instance_whose_minimum_rose() {
    let r = rig();
    r.api.set_min("9.0.0");
    assert_eq!(
        r.shell.open_instance(&r.id, None).await.unwrap(),
        Opened::Blocked
    );
    assert_eq!(
        r.host.pages(),
        vec![Page::UpdateRequired {
            required: "9.0.0".into(),
            current: SHELL_VERSION.into()
        }]
    );
    assert!(r.host.shown().is_empty());
    assert!(r.host.external().is_empty(), "no sign-in either");
}

#[tokio::test]
async fn the_version_guard_blocks_a_deep_link_to_a_registered_instance() {
    let r = rig();
    r.api.set_min("9.0.0");
    r.shell
        .handle_deep_link("workplace://work.example/t/T-1")
        .await;
    assert!(r.host.shown().is_empty());
    assert!(matches!(r.host.pages()[0], Page::UpdateRequired { .. }));
}

#[tokio::test]
async fn start_checks_every_registered_instance() {
    let r = rig();
    r.shell.startup_check().await;
    assert!(r.host.pages().is_empty());
    r.api.set_min("2.0.0");
    r.shell.startup_check().await;
    assert!(matches!(r.host.pages()[0], Page::UpdateRequired { .. }));
    assert!(r.host.shown().is_empty());
}

#[tokio::test]
async fn an_unreachable_instance_shows_the_offline_page() {
    let r = rig();
    r.api.set_version_error(ApiError::Network);
    assert_eq!(
        r.shell.open_instance(&r.id, None).await.unwrap(),
        Opened::Blocked
    );
    assert_eq!(
        r.host.pages(),
        vec![Page::Offline {
            name: "Work".into()
        }]
    );
    assert!(r.host.shown().is_empty());
}

#[tokio::test]
async fn a_bad_version_answer_loads_nothing() {
    let r = rig();
    r.api.set_version_error(ApiError::Status(404));
    r.shell.open_instance(&r.id, None).await.unwrap();
    assert_eq!(r.host.pages(), vec![Page::Notice(Notice::BadVersionAnswer)]);
    assert!(r.host.shown().is_empty());
}

#[tokio::test]
async fn a_refused_exchange_shows_the_error_in_the_picker_and_redeems_nothing() {
    let r = rig();
    r.shell.open_instance(&r.id, None).await.unwrap();
    r.api.set_grant(Err(ApiError::InvalidGrant));
    let link = auth_link(&last_state(&r.host));
    assert!(r.shell.handle_deep_link(&link).await.is_none());
    assert_eq!(r.host.pages(), vec![Page::Notice(Notice::SignInFailed)]);
    assert!(r.host.evals().is_empty());
    assert!(r.tokens.get(&r.id).unwrap().is_none());
}

#[tokio::test]
async fn a_sign_in_grant_without_a_token_is_refused() {
    let r = rig();
    r.api.set_grant(Ok(serde_json::json!({"ticket": "T"})));
    r.shell.open_instance(&r.id, None).await.unwrap();
    let link = auth_link(&last_state(&r.host));
    assert!(r.shell.handle_deep_link(&link).await.is_none());
    assert!(r.host.evals().is_empty());
    assert_eq!(r.host.pages(), vec![Page::Notice(Notice::SignInFailed)]);
}

#[tokio::test]
async fn a_keychain_failure_is_reported_but_the_session_is_still_redeemed() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = InstanceStore::open(dir.path().join("i.json")).unwrap();
    let inst = store.add("Work", "https://work.example", 1).unwrap();
    let host = FakeHost::default();
    let shell = Shell::new(
        FakeApi::new(),
        FailingTokens,
        host.clone(),
        store,
        dir.path().to_path_buf(),
        SHELL_VERSION,
        Box::new(|| 1000),
    );
    shell.open_instance(&inst.id, None).await.unwrap();
    let state = last_state(&host);
    assert!(shell.handle_deep_link(&auth_link(&state)).await.is_some());
    assert_eq!(host.evals().len(), 1);
    assert_eq!(host.pages(), vec![Page::Notice(Notice::Keychain)]);
}

#[tokio::test]
async fn a_missing_window_is_a_notice_not_a_panic() {
    let r = rig();
    r.shell.open_instance(&r.id, None).await.unwrap();
    *r.host.0.no_window.lock().unwrap() = true;
    let link = auth_link(&last_state(&r.host));
    assert!(r.shell.handle_deep_link(&link).await.is_none());
    assert_eq!(r.host.pages(), vec![Page::Notice(Notice::NoWindow)]);
}

#[tokio::test]
async fn a_redemption_that_did_not_navigate_is_reported() {
    let r = rig();
    r.shell.open_instance(&r.id, None).await.unwrap();
    let link = auth_link(&last_state(&r.host));
    let redemption = r.shell.handle_deep_link(&link).await.unwrap();
    r.shell.check_redemption(&redemption);
    assert_eq!(r.host.pages(), vec![Page::Notice(Notice::SignInIncomplete)]);
}

#[tokio::test]
async fn a_redemption_that_navigated_is_silent() {
    let r = rig();
    r.shell.open_instance(&r.id, None).await.unwrap();
    let link = auth_link(&last_state(&r.host));
    let redemption = r.shell.handle_deep_link(&link).await.unwrap();
    r.host.bump_loads(redemption.label());
    r.shell.check_redemption(&redemption);
    assert!(r.host.pages().is_empty());
}

#[tokio::test]
async fn invalid_links_show_a_notice_and_do_nothing() {
    let r = rig();
    for bad in [
        "https://work.example/",
        "workplace://",
        "workplace://work.example/../x",
        "workplace://auth?code=x",
        "workplace://user@work.example/",
    ] {
        assert!(r.shell.handle_deep_link(bad).await.is_none());
    }
    assert_eq!(r.host.pages().len(), 5);
    assert!(
        r.host
            .pages()
            .iter()
            .all(|p| *p == Page::Notice(Notice::InvalidLink))
    );
    assert!(r.host.shown().is_empty());
    assert!(r.api.exchanges().is_empty());
}

#[tokio::test]
async fn an_active_sign_in_is_reused_by_automatic_triggers_however_late() {
    let r = rig();
    r.shell.open_instance(&r.id, None).await.unwrap();
    let first = last_state(&r.host);
    // The web app's own redirect to /auth/login right after the open.
    r.shell
        .on_login_navigation(&r.id, Purpose::SignIn, None)
        .unwrap();
    assert_eq!(r.host.external().len(), 1);
    // A slow bootstrap: the redirect arrives well after 3 s, while consent is still going on.
    r.clock.fetch_add(10, Ordering::SeqCst);
    r.shell
        .on_login_navigation(&r.id, Purpose::SignIn, None)
        .unwrap();
    assert_eq!(r.host.external().len(), 1, "no second authorization");
    // The original callback still completes.
    assert!(r.shell.handle_deep_link(&auth_link(&first)).await.is_some());
    assert!(r.host.pages().is_empty(), "no unknown sign-in notice");
    assert_eq!(r.api.exchanges().len(), 1);
}

#[tokio::test]
async fn an_expired_sign_in_is_replaced_by_an_automatic_trigger_and_explicit_ones_always() {
    let r = rig();
    r.shell.open_instance(&r.id, None).await.unwrap();
    r.clock.fetch_add(301, Ordering::SeqCst);
    r.shell
        .on_login_navigation(&r.id, Purpose::SignIn, None)
        .unwrap();
    assert_eq!(r.host.external().len(), 2);
    r.shell.start_sign_in(&r.id).await.unwrap();
    assert_eq!(r.host.external().len(), 3);
}

#[tokio::test]
async fn a_new_sign_in_replaces_the_old_one() {
    let r = rig();
    r.shell.start_sign_in(&r.id).await.unwrap();
    let first = last_state(&r.host);
    r.shell.start_sign_in(&r.id).await.unwrap();
    assert!(r.shell.handle_deep_link(&auth_link(&first)).await.is_none());
    assert!(r.api.exchanges().is_empty());
}

#[test]
fn rejected_schemes_never_reach_the_opener() {
    let r = rig();
    for bad in [
        "javascript:alert(1)",
        "file:///etc/passwd",
        "data:text/html,x",
        "ftp://docs.example/x",
        "workplace://auth?code=a&state=b",
        "http://docs.example/",
        "https://u:p@docs.example/",
        "https:///docs.example",
    ] {
        assert_eq!(
            r.shell.open_external(bad),
            Err(ShellError::External),
            "{bad}"
        );
    }
    assert!(r.host.external().is_empty());
    r.shell.open_external("https://docs.example/a").unwrap();
    r.shell.open_external("http://127.0.0.1:3000/").unwrap();
    assert_eq!(r.host.external().len(), 2);
}

#[tokio::test]
async fn adding_an_instance_runs_the_version_guard() {
    let r = rig();
    r.api.set_min("9.0.0");
    let err = r
        .shell
        .add_instance("New", "https://new.example")
        .await
        .unwrap_err();
    assert!(matches!(err, ShellError::Api(ApiError::Version(_))));
    assert_eq!(r.shell.instances().len(), 1);
    r.api.set_min("0");
    let added = r
        .shell
        .add_instance("New", "https://new.example")
        .await
        .unwrap();
    assert_eq!(r.shell.instances().len(), 2);
    assert_eq!(added.origin.as_str(), "https://new.example");
    // Duplicates and bad addresses are refused.
    assert!(
        r.shell
            .add_instance("Again", "https://new.example")
            .await
            .is_err()
    );
    assert!(
        r.shell
            .add_instance("Plain", "http://plain.example")
            .await
            .is_err()
    );
}

#[tokio::test]
async fn removing_an_instance_deletes_its_token_data_and_window() {
    let r = rig();
    r.tokens.set(&r.id, &Secret::new("t".into())).unwrap();
    let data = crate::instances::store_dir(r.dir.path(), &r.id);
    std::fs::create_dir_all(&data).unwrap();
    r.shell.remove_instance(&r.id).await.unwrap();
    assert!(r.tokens.get(&r.id).unwrap().is_none());
    assert!(!data.exists());
    assert_eq!(r.host.0.closed.lock().unwrap().clone(), vec![r.id.clone()]);
    assert!(r.shell.instances().is_empty());
    assert!(r.shell.remove_instance(&r.id).await.is_err());
}

#[tokio::test]
async fn the_picker_list_says_who_is_signed_in_without_the_token() {
    let r = rig();
    assert!(!r.shell.list_instances()[0].signed_in);
    r.tokens
        .set(&r.id, &Secret::new("topsecret".into()))
        .unwrap();
    let list = r.shell.list_instances();
    assert!(list[0].signed_in);
    assert!(!serde_json::to_string(&list).unwrap().contains("topsecret"));
}

#[tokio::test]
async fn opening_updates_last_used() {
    let r = rig();
    r.tokens.set(&r.id, &Secret::new("t".into())).unwrap();
    r.shell.open_instance(&r.id, None).await.unwrap();
    assert_eq!(r.shell.instances()[0].last_used, 1000);
}

#[tokio::test]
async fn opening_an_unknown_instance_fails() {
    let r = rig();
    assert_eq!(
        r.shell.open_instance("nope", None).await,
        Err(ShellError::NotFound)
    );
}

// --- races ---

#[tokio::test]
async fn removal_during_the_token_exchange_stores_and_redeems_nothing() {
    let r = rig();
    r.shell.open_instance(&r.id, None).await.unwrap();
    let state = last_state(&r.host);
    let gate = r.api.gate_exchange();
    let link = auth_link(&state);
    let (redeemed, ()) = tokio::join!(r.shell.handle_deep_link(&link), async {
        until(|| r.api.exchanges().len() == 1).await;
        let _ = r.shell.remove_instance(&r.id).await;
        gate.store(true, Ordering::SeqCst);
    });
    assert!(redeemed.is_none());
    assert!(r.tokens.get(&r.id).unwrap().is_none(), "no orphaned token");
    assert!(r.host.evals().is_empty());
}

#[tokio::test]
async fn a_newer_sign_in_during_the_exchange_wins_over_the_older_response() {
    let r = rig();
    r.shell.open_instance(&r.id, None).await.unwrap();
    let first = last_state(&r.host);
    let gate = r.api.gate_exchange();
    let link = auth_link(&first);
    let (redeemed, ()) = tokio::join!(r.shell.handle_deep_link(&link), async {
        until(|| r.api.exchanges().len() == 1).await;
        r.shell.start_sign_in(&r.id).await.unwrap();
        gate.store(true, Ordering::SeqCst);
    });
    assert!(redeemed.is_none(), "the older response is dropped");
    assert!(r.tokens.get(&r.id).unwrap().is_none());
    assert!(r.host.evals().is_empty());
    // The newer sign-in still completes.
    let second = last_state(&r.host);
    assert_ne!(first, second);
    assert!(
        r.shell
            .handle_deep_link(&auth_link(&second))
            .await
            .is_some()
    );
    assert!(r.tokens.get(&r.id).unwrap().is_some());
}

#[tokio::test]
async fn removal_during_the_version_check_creates_no_window() {
    let r = rig();
    let gate = r.api.gate_version();
    let (opened, ()) = tokio::join!(r.shell.open_instance(&r.id, None), async {
        until(|| r.api.version_calls() == 1).await;
        r.shell.remove_instance(&r.id).await.unwrap();
        gate.store(true, Ordering::SeqCst);
    });
    assert_eq!(opened, Err(ShellError::NotFound));
    assert!(
        r.host.shown().is_empty(),
        "no window for a removed instance"
    );
    assert!(r.host.external().is_empty(), "no sign-in either");
}

// --- removal is retryable and clears the web store ---

struct ToggleTokens {
    inner: MemoryTokenStore,
    fail_delete: AtomicBool,
}

impl ToggleTokens {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: MemoryTokenStore::new(),
            fail_delete: AtomicBool::new(false),
        })
    }
}

#[derive(Clone)]
struct SharedToggle(Arc<ToggleTokens>);

impl TokenStore for SharedToggle {
    fn set(&self, id: &str, t: &Secret) -> Result<(), TokenError> {
        self.0.inner.set(id, t)
    }
    fn get(&self, id: &str) -> Result<Option<Secret>, TokenError> {
        self.0.inner.get(id)
    }
    fn delete(&self, id: &str) -> Result<(), TokenError> {
        if self.0.fail_delete.load(Ordering::SeqCst) {
            return Err(TokenError::Store("locked".into()));
        }
        self.0.inner.delete(id)
    }
}

struct Flaky {
    dir: tempfile::TempDir,
    api: FakeApi,
    host: FakeHost,
    tokens: Arc<ToggleTokens>,
    id: String,
}

impl Flaky {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let mut store = InstanceStore::open(dir.path().join("instances.json")).unwrap();
        let id = store.add("Work", "https://work.example", 1).unwrap().id;
        let f = Self {
            dir,
            api: FakeApi::new(),
            host: FakeHost::default(),
            tokens: ToggleTokens::new(),
            id,
        };
        f.tokens
            .inner
            .set(&f.id, &Secret::new("pat".into()))
            .unwrap();
        f
    }
    /// A shell over the same data directory, as after an app restart.
    fn shell(&self) -> Shell<FakeApi, SharedToggle, FakeHost> {
        let store = InstanceStore::open(self.dir.path().join("instances.json")).unwrap();
        Shell::new(
            self.api.clone(),
            SharedToggle(Arc::clone(&self.tokens)),
            self.host.clone(),
            store,
            self.dir.path().to_path_buf(),
            SHELL_VERSION,
            Box::new(|| 1000),
        )
    }
    fn data(&self) -> std::path::PathBuf {
        let d = crate::instances::store_dir(self.dir.path(), &self.id);
        std::fs::create_dir_all(&d).unwrap();
        d
    }
}

#[tokio::test]
async fn a_keychain_failure_on_removal_is_returned_and_the_removal_is_retryable() {
    let f = Flaky::new();
    let data = f.data();
    f.tokens.fail_delete.store(true, Ordering::SeqCst);
    let shell = f.shell();
    assert!(shell.remove_instance(&f.id).await.is_err());
    assert!(shell.instances().is_empty(), "no longer listed");
    assert!(
        f.tokens.inner.get(&f.id).unwrap().is_some(),
        "token remains"
    );
    // The failure survives an app restart: the same id can be retried by a new shell.
    f.tokens.fail_delete.store(false, Ordering::SeqCst);
    let again = f.shell();
    again.remove_instance(&f.id).await.unwrap();
    assert!(f.tokens.inner.get(&f.id).unwrap().is_none());
    assert!(!data.exists());
    // Done means done.
    assert!(again.remove_instance(&f.id).await.is_err());
}

#[cfg(unix)]
#[tokio::test]
async fn a_data_cleanup_failure_on_removal_is_returned_and_retryable() {
    use std::os::unix::fs::PermissionsExt;
    let f = Flaky::new();
    let data = f.data();
    std::fs::write(data.join("cookie"), b"x").unwrap();
    let stores = data.parent().unwrap().to_path_buf();
    std::fs::set_permissions(&stores, std::fs::Permissions::from_mode(0o555)).unwrap();
    let shell = f.shell();
    let first = shell.remove_instance(&f.id).await;
    std::fs::set_permissions(&stores, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(first.is_err(), "the failure reaches the caller");
    assert!(data.exists());
    shell.remove_instance(&f.id).await.unwrap();
    assert!(!data.exists());
}

#[tokio::test]
async fn re_adding_an_origin_with_a_pending_removal_finishes_the_cleanup_first() {
    let f = Flaky::new();
    f.tokens.fail_delete.store(true, Ordering::SeqCst);
    let shell = f.shell();
    assert!(shell.remove_instance(&f.id).await.is_err());
    // Cleanup still failing: the same origin is refused (the old credential stays reachable).
    assert!(
        shell
            .add_instance("Work again", "https://work.example")
            .await
            .is_err()
    );
    assert!(shell.instances().is_empty());
    f.tokens.fail_delete.store(false, Ordering::SeqCst);
    let added = shell
        .add_instance("Work again", "https://work.example")
        .await
        .unwrap();
    assert_ne!(added.id, f.id);
    assert!(
        f.tokens.inner.get(&f.id).unwrap().is_none(),
        "old token gone"
    );
}

#[tokio::test]
async fn removal_clears_the_platform_web_store_after_closing_the_window() {
    let f = Flaky::new();
    let shell = f.shell();
    shell.remove_instance(&f.id).await.unwrap();
    assert_eq!(
        f.host.events(),
        vec![format!("close:{}", f.id), format!("clear:{}", f.id)]
    );
}

#[tokio::test]
async fn a_web_store_failure_on_removal_is_returned_and_retried() {
    let f = Flaky::new();
    f.host.set_fail_clear(true);
    let shell = f.shell();
    assert!(shell.remove_instance(&f.id).await.is_err());
    f.host.set_fail_clear(false);
    shell.remove_instance(&f.id).await.unwrap();
    let clears = f
        .host
        .events()
        .iter()
        .filter(|e| e.starts_with("clear:"))
        .count();
    assert_eq!(clears, 2);
}

// --- the destination survives a re-authentication ---

#[tokio::test]
async fn the_login_redirect_destination_is_kept_when_a_token_already_exists() {
    let r = rig();
    r.tokens.set(&r.id, &Secret::new("pat".into())).unwrap();
    r.shell.open_instance(&r.id, None).await.unwrap();
    assert!(
        r.host.external().is_empty(),
        "a token exists: no sign-in yet"
    );
    // The web session expired: the SPA redirects to /auth/login?return=...
    let url = Url::parse("https://work.example/auth/login?return=%2Fthreads%2FTH-7%3Ftab%3D2%23c1")
        .unwrap();
    let origin = Origin::parse("https://work.example").unwrap();
    let Navigation::Login {
        purpose,
        destination,
    } = crate::nav::decide_navigation(&origin, &url)
    else {
        panic!("not a login");
    };
    r.shell
        .on_login_navigation(&r.id, purpose, destination.as_deref())
        .unwrap();
    let state = last_state(&r.host);
    assert!(r.shell.handle_deep_link(&auth_link(&state)).await.is_some());
    let script = r.host.evals().pop().unwrap().1;
    assert!(
        script.contains(r#"const d="/threads/TH-7?tab=2#c1""#),
        "{script}"
    );
}

#[tokio::test]
async fn the_observer_hears_add_sign_in_and_removal_with_the_current_list() {
    let r = rig();
    let seen: Arc<Mutex<Vec<usize>>> = Arc::default();
    let s = Arc::clone(&seen);
    r.shell
        .set_observer(Box::new(move |list| s.lock().unwrap().push(list.len())));

    r.shell
        .add_instance("Home", "https://home.example")
        .await
        .unwrap();
    assert_eq!(*seen.lock().unwrap(), vec![2]);

    r.shell.open_instance(&r.id, None).await.unwrap();
    let state = last_state(&r.host);
    assert!(r.shell.handle_deep_link(&auth_link(&state)).await.is_some());
    assert_eq!(*seen.lock().unwrap(), vec![2, 2], "the token was stored");

    r.shell.remove_instance(&r.id).await.unwrap();
    assert_eq!(*seen.lock().unwrap(), vec![2, 2, 1]);
}

#[tokio::test]
async fn a_step_up_does_not_wake_the_observer() {
    let r = rig();
    let seen: Arc<Mutex<u32>> = Arc::default();
    let s = Arc::clone(&seen);
    r.shell
        .set_observer(Box::new(move |_| *s.lock().unwrap() += 1));
    r.shell.open_instance(&r.id, None).await.unwrap();
    let state = last_state(&r.host);
    r.api.set_grant(Ok(serde_json::json!({"ticket": "T"})));
    // A plain sign-in without a token fails and stores nothing: no wake.
    let _ = r.shell.handle_deep_link(&auth_link(&state)).await;
    assert_eq!(*seen.lock().unwrap(), 0);
}

// --- OS3i-2: desktop sign out (plan D-C) ---

fn signouts_file(dir: &std::path::Path) -> String {
    std::fs::read_to_string(dir.join("signouts.json")).unwrap_or_default()
}

#[tokio::test]
async fn sign_out_revokes_then_deletes_the_token_closes_the_window_and_wipes_the_store() {
    let r = rig();
    r.tokens.set(&r.id, &Secret::new("pat-1".into())).unwrap();
    let data = crate::instances::store_dir(r.dir.path(), &r.id);
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("IndexedDB.sqlite"), b"cached boards").unwrap();
    r.shell.sign_out(&r.id).await.unwrap();
    assert_eq!(
        r.api.revokes(),
        vec![("https://work.example".to_owned(), "pat-1".to_owned())]
    );
    assert!(r.tokens.get(&r.id).unwrap().is_none());
    assert_eq!(
        r.host.events(),
        vec![format!("close:{}", r.id), format!("clear:{}", r.id)],
        "the windows close, then the platform store goes"
    );
    assert!(!data.exists(), "the store directory and its files are gone");
    assert!(
        !signouts_file(r.dir.path()).contains(&r.id),
        "the entry goes when the store is gone"
    );
    assert!(
        r.shell.instances().iter().any(|i| i.id == r.id),
        "still listed"
    );
    assert!(!r.shell.list_instances()[0].signed_in);
}

#[tokio::test]
async fn a_401_means_already_revoked_and_the_sign_out_completes() {
    let r = rig();
    r.tokens.set(&r.id, &Secret::new("pat-1".into())).unwrap();
    r.api.set_revoke(Err(ApiError::Status(401)));
    r.shell.sign_out(&r.id).await.unwrap();
    assert!(r.tokens.get(&r.id).unwrap().is_none());
    assert_eq!(r.host.events().len(), 2);
}

#[tokio::test]
async fn a_failed_revoke_keeps_the_token_the_window_and_the_data() {
    for failure in [
        ApiError::Network,
        ApiError::Status(500),
        ApiError::Status(503),
    ] {
        let r = rig();
        r.tokens.set(&r.id, &Secret::new("pat-1".into())).unwrap();
        let seen: Arc<Mutex<u32>> = Arc::default();
        let s = Arc::clone(&seen);
        r.shell
            .set_observer(Box::new(move |_| *s.lock().unwrap() += 1));
        let data = crate::instances::store_dir(r.dir.path(), &r.id);
        std::fs::create_dir_all(&data).unwrap();
        r.api.set_revoke(Err(failure.clone()));
        assert_eq!(
            r.shell.sign_out(&r.id).await,
            Err(ShellError::SignOut),
            "{failure:?}"
        );
        assert!(r.tokens.get(&r.id).unwrap().is_some(), "{failure:?}");
        assert!(r.host.events().is_empty(), "window and store untouched");
        assert!(data.exists());
        assert!(
            !signouts_file(r.dir.path()).contains(&r.id),
            "the entry is dropped"
        );
        assert_eq!(*seen.lock().unwrap(), 0, "the watcher is not stopped");
        // And it can be tried again.
        r.api.set_revoke(Ok(()));
        r.shell.sign_out(&r.id).await.unwrap();
        assert!(r.tokens.get(&r.id).unwrap().is_none());
    }
}

#[tokio::test]
async fn signing_out_an_instance_without_a_token_is_a_no_op() {
    let r = rig();
    r.shell.sign_out(&r.id).await.unwrap();
    assert!(r.api.revokes().is_empty());
    assert!(r.host.events().is_empty());
    assert_eq!(r.shell.sign_out("nope").await, Err(ShellError::NotFound));
}

#[tokio::test]
async fn the_fence_is_persisted_before_the_revoke_and_the_wipe_comes_after_it() {
    let r = rig();
    r.tokens.set(&r.id, &Secret::new("pat-1".into())).unwrap();
    let gate = r.api.gate_revoke();
    let (done, ()) = tokio::join!(r.shell.sign_out(&r.id), async {
        until(|| r.api.revokes().len() == 1).await;
        assert!(
            signouts_file(r.dir.path()).contains(&r.id),
            "the sign-out entry is on disk before the revoke is sent"
        );
        assert!(
            r.tokens.get(&r.id).unwrap().is_some(),
            "token kept until revoked"
        );
        assert!(
            r.host.events().is_empty(),
            "nothing wiped before the revoke"
        );
        gate.store(true, Ordering::SeqCst);
    });
    done.unwrap();
    assert_eq!(r.host.events().len(), 2);
}

#[tokio::test]
async fn a_pending_login_is_cancelled_by_a_sign_out() {
    let r = rig();
    r.tokens.set(&r.id, &Secret::new("pat-1".into())).unwrap();
    r.shell.start_sign_in(&r.id).await.unwrap();
    let state = last_state(&r.host);
    r.shell.sign_out(&r.id).await.unwrap();
    assert!(r.shell.handle_deep_link(&auth_link(&state)).await.is_none());
    assert!(r.api.exchanges().is_empty(), "the code is never exchanged");
    assert!(r.tokens.get(&r.id).unwrap().is_none());
    assert!(r.host.evals().is_empty());
}

#[tokio::test]
async fn a_login_response_arriving_during_the_sign_out_writes_no_token() {
    let r = rig();
    r.tokens.set(&r.id, &Secret::new("old".into())).unwrap();
    r.shell.start_sign_in(&r.id).await.unwrap();
    let state = last_state(&r.host);
    let gate = r.api.gate_exchange();
    let link = auth_link(&state);
    let (redeemed, ()) = tokio::join!(r.shell.handle_deep_link(&link), async {
        until(|| r.api.exchanges().len() == 1).await;
        r.shell.sign_out(&r.id).await.unwrap();
        // The response only now arrives: after the sign-out finished.
        gate.store(true, Ordering::SeqCst);
    });
    assert!(redeemed.is_none());
    assert!(
        r.tokens.get(&r.id).unwrap().is_none(),
        "no token after sign-out"
    );
    assert!(
        r.host.evals().is_empty(),
        "no session is handed to a window"
    );
}

#[tokio::test]
async fn a_login_response_arriving_while_the_revoke_is_in_flight_is_dropped() {
    let r = rig();
    r.tokens.set(&r.id, &Secret::new("old".into())).unwrap();
    r.shell.start_sign_in(&r.id).await.unwrap();
    let state = last_state(&r.host);
    let exchange_gate = r.api.gate_exchange();
    let revoke_gate = r.api.gate_revoke();
    let link = auth_link(&state);
    let (redeemed, signed_out, ()) = tokio::join!(
        r.shell.handle_deep_link(&link),
        r.shell.sign_out(&r.id),
        async {
            until(|| r.api.exchanges().len() == 1 && r.api.revokes().len() == 1).await;
            exchange_gate.store(true, Ordering::SeqCst);
            for _ in 0..50 {
                tokio::task::yield_now().await;
            }
            revoke_gate.store(true, Ordering::SeqCst);
        }
    );
    signed_out.unwrap();
    assert!(redeemed.is_none());
    assert!(r.tokens.get(&r.id).unwrap().is_none());
    assert!(r.host.evals().is_empty());
}

#[tokio::test]
async fn a_crash_after_the_revoke_resumes_the_cleanup_at_the_next_start() {
    let f = Flaky::new();
    let data = f.data();
    f.host.set_fail_clear(true);
    let first = f.shell();
    assert_eq!(first.sign_out(&f.id).await, Err(ShellError::SignOutCleanup));
    assert!(
        f.tokens.inner.get(&f.id).unwrap().is_none(),
        "step 3 was done"
    );
    assert!(
        signouts_file(f.dir.path()).contains(&f.id),
        "the entry stays"
    );
    drop(first);
    // A restart: a new shell over the same directory.
    f.host.set_fail_clear(false);
    let second = f.shell();
    second.retry_removals().await;
    assert!(!signouts_file(f.dir.path()).contains(&f.id));
    assert!(!data.exists());
    let clears = f
        .host
        .events()
        .iter()
        .filter(|e| e.starts_with("clear:"))
        .count();
    assert_eq!(clears, 2);
    assert_eq!(f.api.revokes().len(), 1, "the revoke is not repeated");
}

#[tokio::test]
async fn a_keychain_failure_after_the_revoke_keeps_the_entry_and_is_retried() {
    let f = Flaky::new();
    f.tokens.fail_delete.store(true, Ordering::SeqCst);
    let shell = f.shell();
    assert_eq!(shell.sign_out(&f.id).await, Err(ShellError::SignOutCleanup));
    assert!(signouts_file(f.dir.path()).contains(&f.id));
    f.tokens.fail_delete.store(false, Ordering::SeqCst);
    shell.retry_removals().await;
    assert!(f.tokens.inner.get(&f.id).unwrap().is_none());
    assert!(!signouts_file(f.dir.path()).contains(&f.id));
}

#[tokio::test]
async fn close_sign_out_reopen_shows_no_authenticated_page_and_starts_a_normal_sign_in() {
    let f = Flaky::new();
    let shell = f.shell();
    assert_eq!(
        shell.open_instance(&f.id, None).await.unwrap(),
        Opened::Shown
    );
    assert_eq!(f.host.shown().len(), 1);
    f.host.set_fail_clear(true);
    assert!(shell.sign_out(&f.id).await.is_err());
    // The wipe has not finished: the instance does not load.
    assert_eq!(
        shell.open_instance(&f.id, None).await.unwrap(),
        Opened::Blocked
    );
    assert_eq!(f.host.shown().len(), 1, "nothing was loaded again");
    assert!(
        f.host
            .pages()
            .iter()
            .any(|p| matches!(p, Page::Notice(Notice::SignOutFailed))),
        "the error page is shown"
    );
    assert!(f.host.external().is_empty());
    // The wipe succeeds on the retry that open makes; the instance opens and asks to sign in.
    f.host.set_fail_clear(false);
    assert_eq!(
        shell.open_instance(&f.id, None).await.unwrap(),
        Opened::Shown
    );
    assert_eq!(f.host.shown().len(), 2);
    assert!(!signouts_file(f.dir.path()).contains(&f.id));
    let authorize = f.host.external();
    assert_eq!(authorize.len(), 1, "the normal sign-in started");
    assert!(authorize[0].contains("/auth/desktop/authorize"));
}

#[tokio::test]
async fn removing_the_instance_finishes_and_forgets_a_pending_sign_out() {
    let f = Flaky::new();
    f.host.set_fail_clear(true);
    let shell = f.shell();
    assert!(shell.sign_out(&f.id).await.is_err());
    f.host.set_fail_clear(false);
    shell.remove_instance(&f.id).await.unwrap();
    assert!(!signouts_file(f.dir.path()).contains(&f.id));
}

// --- OS3i-2 follow-ups: recovery revokes, the open gate, the login fence ---

/// Writes a `signouts.json` as an earlier build or a crash before the revoke left it.
fn write_unrevoked_entry(f: &Flaky) {
    std::fs::write(
        f.dir.path().join("signouts.json"),
        format!(r#"[{{"id":"{}","origin":"https://work.example"}}]"#, f.id),
    )
    .unwrap();
}

#[tokio::test]
async fn recovery_of_an_unrevoked_entry_revokes_before_deleting_the_token() {
    let f = Flaky::new();
    write_unrevoked_entry(&f);
    // A restart: a fresh shell over the same files.
    let shell = f.shell();
    shell.retry_removals().await;
    assert_eq!(
        f.api.revokes(),
        vec![("https://work.example".to_owned(), "pat".to_owned())],
        "the token was still in the keychain when it was revoked"
    );
    assert!(f.tokens.inner.get(&f.id).unwrap().is_none());
    assert!(!signouts_file(f.dir.path()).contains(&f.id));
}

#[tokio::test]
async fn a_failed_revoke_on_recovery_keeps_the_entry_and_the_token_and_gates_open() {
    let f = Flaky::new();
    write_unrevoked_entry(&f);
    f.api.set_revoke(Err(ApiError::Network));
    let shell = f.shell();
    shell.retry_removals().await;
    assert!(
        f.tokens.inner.get(&f.id).unwrap().is_some(),
        "the token stays"
    );
    assert!(signouts_file(f.dir.path()).contains(&f.id));
    assert_eq!(
        shell.open_instance(&f.id, None).await.unwrap(),
        Opened::Blocked
    );
    assert!(f.host.shown().is_empty());
    assert!(f.tokens.inner.get(&f.id).unwrap().is_some());
    // The server answers again: the next attempt finishes the sign-out.
    f.api.set_revoke(Ok(()));
    shell.retry_removals().await;
    assert!(f.tokens.inner.get(&f.id).unwrap().is_none());
    assert!(!signouts_file(f.dir.path()).contains(&f.id));
}

#[tokio::test]
async fn an_open_during_a_pending_revoke_does_not_clean_up() {
    let f = Flaky::new();
    let shell = f.shell();
    let gate = f.api.gate_revoke();
    let (signed_out, opened, ()) = tokio::join!(
        shell.sign_out(&f.id),
        async {
            // Starts once the revoke is pending.
            until(|| f.api.revokes().len() == 1).await;
            shell.open_instance(&f.id, None).await
        },
        async {
            until(|| f.api.revokes().len() == 1).await;
            for _ in 0..100 {
                tokio::task::yield_now().await;
            }
            assert!(
                f.tokens.inner.get(&f.id).unwrap().is_some(),
                "the token is kept while the revoke is pending"
            );
            assert!(f.host.events().is_empty(), "nothing was cleaned up yet");
            assert_eq!(f.api.revokes().len(), 1);
            gate.store(true, Ordering::SeqCst);
        }
    );
    signed_out.unwrap();
    assert_eq!(opened.unwrap(), Opened::Shown);
    assert_eq!(f.api.revokes().len(), 1);
}

#[tokio::test]
async fn an_open_during_a_revoke_that_then_fails_leaves_the_token() {
    let f = Flaky::new();
    let shell = f.shell();
    let gate = f.api.gate_revoke();
    f.api.set_revoke(Err(ApiError::Network));
    let (signed_out, opened, ()) = tokio::join!(
        shell.sign_out(&f.id),
        async {
            until(|| f.api.revokes().len() == 1).await;
            shell.open_instance(&f.id, None).await
        },
        async {
            until(|| f.api.revokes().len() == 1).await;
            for _ in 0..100 {
                tokio::task::yield_now().await;
            }
            gate.store(true, Ordering::SeqCst);
        }
    );
    assert_eq!(signed_out, Err(ShellError::SignOut));
    assert!(opened.is_ok());
    assert!(
        f.tokens.inner.get(&f.id).unwrap().is_some(),
        "a sign-out that was not revoked leaves the token"
    );
    assert!(!signouts_file(f.dir.path()).contains(&f.id));
}

#[tokio::test]
async fn an_open_in_flight_during_a_failed_sign_out_cleanup_opens_no_window() {
    let f = Flaky::new();
    let shell = f.shell();
    let gate = f.api.gate_version();
    let (opened, ()) = tokio::join!(shell.open_instance(&f.id, None), async {
        until(|| f.api.version_calls() == 1).await;
        f.host.set_fail_clear(true);
        assert_eq!(shell.sign_out(&f.id).await, Err(ShellError::SignOutCleanup));
        gate.store(true, Ordering::SeqCst);
    });
    assert_eq!(opened.unwrap(), Opened::Blocked);
    assert!(
        f.host.shown().is_empty(),
        "the preserved authenticated store is not loaded"
    );
    assert!(signouts_file(f.dir.path()).contains(&f.id));
}

#[tokio::test]
async fn a_removal_during_a_pending_revoke_waits_for_it_and_then_removes() {
    let f = Flaky::new();
    let shell = f.shell();
    let gate = f.api.gate_revoke();
    let (signed_out, removed, ()) = tokio::join!(
        shell.sign_out(&f.id),
        async {
            until(|| f.api.revokes().len() == 1).await;
            shell.remove_instance(&f.id).await
        },
        async {
            until(|| f.api.revokes().len() == 1).await;
            for _ in 0..100 {
                tokio::task::yield_now().await;
            }
            assert!(
                f.tokens.inner.get(&f.id).unwrap().is_some(),
                "the token is kept while the revoke is pending"
            );
            assert!(shell.instances().iter().any(|i| i.id == f.id));
            gate.store(true, Ordering::SeqCst);
        }
    );
    signed_out.unwrap();
    removed.unwrap();
    assert_eq!(f.api.revokes().len(), 1);
    assert!(shell.instances().is_empty());
    assert!(f.tokens.inner.get(&f.id).unwrap().is_none());
    assert!(!signouts_file(f.dir.path()).contains(&f.id));
}

#[tokio::test]
async fn a_removal_with_an_unconfirmed_entry_and_a_failing_revoke_keeps_everything() {
    let f = Flaky::new();
    write_unrevoked_entry(&f);
    f.api.set_revoke(Err(ApiError::Network));
    let shell = f.shell();
    assert_eq!(shell.remove_instance(&f.id).await, Err(ShellError::SignOut));
    assert!(shell.instances().iter().any(|i| i.id == f.id));
    assert!(f.tokens.inner.get(&f.id).unwrap().is_some());
    assert!(signouts_file(f.dir.path()).contains(&f.id));
}

#[tokio::test]
async fn a_removal_with_an_unconfirmed_entry_revokes_before_deleting_the_token() {
    let f = Flaky::new();
    write_unrevoked_entry(&f);
    let shell = f.shell();
    shell.remove_instance(&f.id).await.unwrap();
    assert_eq!(
        f.api.revokes(),
        vec![("https://work.example".to_owned(), "pat".to_owned())],
        "the token was still in the keychain when it was revoked"
    );
    assert!(shell.instances().is_empty());
    assert!(f.tokens.inner.get(&f.id).unwrap().is_none());
    assert!(!signouts_file(f.dir.path()).contains(&f.id));
}

/// A keychain whose first read (when armed) waits, after reading, until the other thread says the
/// login finished, or a short time passes: the interleaving of the token-selection race.
struct RaceTokens {
    inner: MemoryTokenStore,
    sets: Mutex<Vec<String>>,
    armed: AtomicBool,
    read_started: AtomicBool,
    login_done: AtomicBool,
}

#[derive(Clone)]
struct SharedRace(Arc<RaceTokens>);

impl TokenStore for SharedRace {
    fn set(&self, id: &str, t: &Secret) -> Result<(), TokenError> {
        self.0.sets.lock().unwrap().push(t.expose().to_owned());
        self.0.inner.set(id, t)
    }
    fn get(&self, id: &str) -> Result<Option<Secret>, TokenError> {
        let read = self.0.inner.get(id)?;
        if self.0.armed.swap(false, Ordering::SeqCst) {
            self.0.read_started.store(true, Ordering::SeqCst);
            for _ in 0..300 {
                if self.0.login_done.load(Ordering::SeqCst) {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
        Ok(read)
    }
    fn delete(&self, id: &str) -> Result<(), TokenError> {
        self.0.inner.delete(id)
    }
}

#[test]
fn a_login_completing_between_the_token_read_and_the_fence_leaves_no_live_unrevoked_token() {
    let rt = || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    };
    let dir = tempfile::tempdir().unwrap();
    let mut store = InstanceStore::open(dir.path().join("instances.json")).unwrap();
    let id = store.add("Work", "https://work.example", 1).unwrap().id;
    let api = FakeApi::new();
    let host = FakeHost::default();
    let race = Arc::new(RaceTokens {
        inner: MemoryTokenStore::new(),
        sets: Mutex::new(Vec::new()),
        armed: AtomicBool::new(false),
        read_started: AtomicBool::new(false),
        login_done: AtomicBool::new(false),
    });
    race.inner.set(&id, &Secret::new("pat-A".into())).unwrap();
    let shell = Shell::new(
        api.clone(),
        SharedRace(Arc::clone(&race)),
        host.clone(),
        store,
        dir.path().to_path_buf(),
        SHELL_VERSION,
        Box::new(|| 1000),
    );
    rt().block_on(shell.start_sign_in(&id)).unwrap();
    let link = auth_link(&last_state(&host));
    race.armed.store(true, Ordering::SeqCst);
    std::thread::scope(|s| {
        let signing_out = s.spawn(|| rt().block_on(shell.sign_out(&id)));
        for _ in 0..1000 {
            if race.read_started.load(Ordering::SeqCst) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert!(race.read_started.load(Ordering::SeqCst));
        // The login completes while the sign-out holds token A and has not fenced yet.
        let _ = rt().block_on(shell.handle_deep_link(&link));
        race.login_done.store(true, Ordering::SeqCst);
        let _ = signing_out.join().unwrap();
    });
    let revoked: Vec<String> = api.revokes().into_iter().map(|(_, t)| t).collect();
    let unrevoked: Vec<String> = race
        .sets
        .lock()
        .unwrap()
        .iter()
        .filter(|t| !revoked.contains(t))
        .cloned()
        .collect();
    assert!(
        unrevoked.is_empty(),
        "a token was installed and never revoked: {unrevoked:?}"
    );
    assert!(race.inner.get(&id).unwrap().is_none());
}

mod local;
mod moved;
mod repoint;
mod runner;
mod setup;
mod signin;
mod start;
mod window;

//! `auth login` end to end (plan D7, D15, E4): the API origin (`http://127.0.0.1:<port>`) and the
//! browser origin (`http://localhost:<port>`) differ, as they do in development. The fake
//! browser is a reqwest client with a cookie jar that resolves `localhost` to the listener; it
//! follows the authorization URL the CLI produced. Needs `WRAPT_TEST_DATABASE_URL`.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use reqwest::redirect::Policy;
use serde_json::{Value, json};
use support::{Out, TestServer, env_for, run};
use tokio::task::JoinHandle;
use url::Url;
use wrapt_cli::{Browser, Env, Io, MemoryStore, TokenStore};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Plan {
    /// Sign in and press Allow.
    Allow,
    /// Sign in and press Deny.
    Deny,
    /// Post the consent from the API origin instead of the browser's origin.
    WrongOrigin,
    /// Allow, but the callback carries another state.
    WrongState,
    /// Do nothing at all.
    Nothing,
}

/// What the fake browser saw.
#[derive(Debug, Default, Clone)]
struct Trace {
    steps: Vec<String>,
    consent_status: Option<u16>,
    callback_status: Option<u16>,
}

struct FakeBrowser {
    addr: std::net::SocketAddr,
    plan: Plan,
    opened: Mutex<Vec<String>>,
    task: Mutex<Option<JoinHandle<Trace>>>,
}

impl FakeBrowser {
    fn new(server: &TestServer, plan: Plan) -> Arc<Self> {
        Arc::new(Self {
            addr: server.addr,
            plan,
            opened: Mutex::new(Vec::new()),
            task: Mutex::new(None),
        })
    }

    fn opened(&self) -> Vec<String> {
        self.opened.lock().unwrap().clone()
    }

    async fn trace(&self) -> Option<Trace> {
        let handle = self.task.lock().unwrap().take()?;
        Some(handle.await.unwrap())
    }

    /// Drives the browser's side on `url` (also used directly by the `--no-browser` test).
    fn start(&self, url: &str) {
        let (addr, plan, url) = (self.addr, self.plan, url.to_owned());
        let handle = tokio::spawn(async move { drive(addr, plan, &url).await });
        *self.task.lock().unwrap() = Some(handle);
    }
}

impl Browser for FakeBrowser {
    fn open(&self, url: &str) -> Result<(), String> {
        self.opened.lock().unwrap().push(url.to_owned());
        self.start(url);
        Ok(())
    }
}

fn unescape(text: &str) -> String {
    text.replace("&quot;", "\"")
        .replace("&#x27;", "'")
        .replace("&#39;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

/// The value of `name="..."` (or `data-x="..."`) in `html`.
fn attr(html: &str, name: &str) -> String {
    let marker = format!("{name}=\"");
    let start = html
        .find(&marker)
        .unwrap_or_else(|| panic!("no {name} in {html}"))
        + marker.len();
    let end = start + html[start..].find('"').unwrap();
    unescape(&html[start..end])
}

fn location(res: &reqwest::Response) -> String {
    res.headers()
        .get("location")
        .unwrap_or_else(|| panic!("no Location in {}", res.status()))
        .to_str()
        .unwrap()
        .to_owned()
}

async fn drive(addr: std::net::SocketAddr, plan: Plan, authorization_url: &str) -> Trace {
    let mut trace = Trace::default();
    if plan == Plan::Nothing {
        return trace;
    }
    let url = Url::parse(authorization_url).unwrap();
    assert_eq!(
        url.host_str(),
        Some("localhost"),
        "the browser uses the public origin"
    );
    let origin = format!("http://localhost:{}", url.port().unwrap());
    let browser = reqwest::Client::builder()
        .cookie_store(true)
        .redirect(Policy::none())
        .resolve("localhost", addr)
        .build()
        .unwrap();

    // 1. Without a session the authorization page sends the browser to the sign-in page.
    let res = browser.get(url.as_str()).send().await.unwrap();
    assert!(res.status().is_redirection(), "{}", res.status());
    let login = location(&res);
    assert!(login.starts_with("/auth/login?return="), "{login}");
    trace.steps.push(format!("redirect {login}"));

    // 2. The sign-in page of the SPA takes the same `return`; the form it posts is the real
    // password sign-in, so the test reads `return` from the redirect.
    let ret = Url::parse(&format!("{origin}{login}"))
        .unwrap()
        .query_pairs()
        .find(|(k, _)| k == "return")
        .map(|(_, v)| v.into_owned())
        .expect("a return path");
    trace.steps.push("sign-in page".to_owned());

    // 3. Password sign-in as Tom, with the browser's real Origin.
    let tom = &wrapt_identity::FIXTURE_PEOPLE[1];
    let body = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("email", &tom.email)
        .append_pair("password", &tom.password)
        .append_pair("return", &ret)
        .finish();
    let res = browser
        .post(format!("{origin}/auth/password/sign-in"))
        .header("Origin", &origin)
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(body)
        .send()
        .await
        .unwrap();
    assert!(res.status().is_redirection(), "sign-in: {}", res.status());
    let back = location(&res);
    trace.steps.push(format!("signed in, back to {back}"));

    // 4. The consent page.
    let res = browser.get(format!("{origin}{back}")).send().await.unwrap();
    assert_eq!(res.status(), 200, "the consent page");
    let html = res.text().await.unwrap();
    assert!(html.contains("Allow the Wrapt CLI"), "{html}");
    let csrf = attr(&html, "data-csrf");
    let state = attr(&html, "data-state");
    let redirect_uri = attr(&html, "data-redirect-uri");
    let code_challenge = attr(&html, "data-code-challenge");
    trace.steps.push("consent page".to_owned());

    // 5. What the page's script posts.
    let consent_origin = if plan == Plan::WrongOrigin {
        format!("http://127.0.0.1:{}", url.port().unwrap())
    } else {
        origin.clone()
    };
    let decision = if plan == Plan::Deny { "deny" } else { "allow" };
    let res = browser
        .post(format!("{origin}/auth/cli/authorize"))
        .header("Origin", &consent_origin)
        .header("X-CSRF-Token", &csrf)
        .header("Content-Type", "application/json")
        .body(
            json!({
                "state": state,
                "redirect_uri": redirect_uri,
                "code_challenge": code_challenge,
                "decision": decision,
            })
            .to_string(),
        )
        .send()
        .await
        .unwrap();
    trace.consent_status = Some(res.status().as_u16());
    if res.status() != 200 {
        return trace;
    }
    let doc: Value = serde_json::from_slice(&res.bytes().await.unwrap()).unwrap();
    let mut callback = Url::parse(doc["redirect"].as_str().unwrap()).unwrap();
    assert_eq!(callback.host_str(), Some("127.0.0.1"));
    if plan == Plan::WrongState {
        let pairs: Vec<(String, String)> = callback
            .query_pairs()
            .map(|(k, v)| {
                if k == "state" {
                    (k.into_owned(), "someone-elses-state-0123456789".to_owned())
                } else {
                    (k.into_owned(), v.into_owned())
                }
            })
            .collect();
        callback.query_pairs_mut().clear().extend_pairs(pairs);
    }

    // 6. The browser lands on the CLI's loopback.
    let res = browser.get(callback.as_str()).send().await.unwrap();
    trace.callback_status = Some(res.status().as_u16());
    trace
}

fn env_with(server: &TestServer, browser: &Arc<FakeBrowser>, timeout: Duration) -> Env {
    let b: Arc<dyn Browser> = browser.clone();
    env_for(server, None)
        .with_browser(b)
        .with_login_timeout(timeout)
}

const LONG: Duration = Duration::from_secs(30);

#[tokio::test]
async fn the_full_login_stores_a_token_that_whoami_uses() {
    let server = TestServer::start().await;
    let browser = FakeBrowser::new(&server, Plan::Allow);
    let store = MemoryStore::new();

    let out = run(
        &["--format", "json", "auth", "login"],
        env_with(&server, &browser, LONG),
        &store,
    )
    .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(
        out.json(),
        json!({"server": server.url(), "signed_in": true})
    );

    // The browser was sent to the public origin; the loopback redirect is on 127.0.0.1.
    let opened = browser.opened();
    assert_eq!(opened.len(), 1);
    let url = Url::parse(&opened[0]).unwrap();
    assert_eq!(url.origin().ascii_serialization(), server.public_origin());
    assert_eq!(url.path(), "/auth/cli/authorize");
    let q: std::collections::BTreeMap<_, _> = url.query_pairs().into_owned().collect();
    assert_eq!(q["code_challenge_method"], "S256");
    assert!(q["redirect_uri"].starts_with("http://127.0.0.1:"), "{q:?}");
    assert_eq!(q["code_challenge"].len(), 43);

    let trace = browser.trace().await.unwrap();
    assert_eq!(trace.consent_status, Some(200), "{trace:?}");
    assert_eq!(trace.callback_status, Some(200), "{trace:?}");

    // The token landed under the API origin, and `whoami` finds it there.
    assert_eq!(store.origins(), [server.url()]);
    let token = store.get(&server.url()).unwrap().unwrap();
    assert!(
        token.expose().starts_with("hrn_pat_"),
        "a personal access token"
    );
    assert!(!out.stdout.contains(token.expose()) && !out.stderr.contains(token.expose()));
    assert!(!format!("{trace:?}").contains(token.expose()));

    let out = run(
        &["--format", "json", "whoami"],
        env_for(&server, None),
        &store,
    )
    .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(out.json()["kind"], "pat");
    assert_eq!(out.json()["user"]["id"], support::TOM.as_uuid().to_string());

    // `status` says so without showing it.
    let out = run(
        &["--format", "json", "auth", "status"],
        env_for(&server, None),
        &store,
    )
    .await;
    assert_eq!(
        out.json(),
        json!({"server": server.url(), "signed_in": true, "source": "keychain"})
    );
    assert!(!out.stdout.contains(token.expose()));

    // `logout` deletes it, once.
    let out = run(
        &["--format", "json", "auth", "logout"],
        env_for(&server, None),
        &store,
    )
    .await;
    assert_eq!(
        out.json(),
        json!({"server": server.url(), "signed_out": true})
    );
    assert!(store.origins().is_empty());
    let out = run(
        &["--format", "json", "auth", "logout"],
        env_for(&server, None),
        &store,
    )
    .await;
    assert_eq!(out.json()["signed_out"], false);
    let out = run(&["whoami"], env_for(&server, None), &store).await;
    assert_eq!(out.code, 3, "{out:?}");
    server.shutdown().await;
}

#[tokio::test]
async fn the_top_level_alias_and_the_table_message() {
    let server = TestServer::start().await;
    let browser = FakeBrowser::new(&server, Plan::Allow);
    let store = MemoryStore::new();
    let out = run(
        &["--format", "table", "login"],
        env_with(&server, &browser, LONG),
        &store,
    )
    .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(out.stdout, format!("Signed in to {}.\n", server.url()));
    assert_eq!(store.origins(), [server.url()]);
    server.shutdown().await;
}

#[tokio::test]
async fn no_browser_prints_the_url_and_waits() {
    let server = TestServer::start().await;
    let browser = FakeBrowser::new(&server, Plan::Allow);
    let store = Arc::new(MemoryStore::new());
    let (io, captured) = Io::capture();
    let env = env_with(&server, &browser, LONG);
    let cli = {
        let store = store.clone();
        tokio::spawn(async move {
            wrapt_cli::run_code(
                ["harness", "auth", "login", "--no-browser"],
                env,
                io,
                store.as_ref(),
            )
            .await
        })
    };
    // The URL appears on stdout; the "browser" is this test.
    let mut printed = String::new();
    for _ in 0..200 {
        printed = captured.stdout();
        if printed.contains("http") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let url = printed
        .lines()
        .find(|l| l.starts_with("http"))
        .expect("a URL on stdout")
        .to_owned();
    assert!(browser.opened().is_empty(), "the browser was not opened");
    browser.start(&url);
    assert_eq!(cli.await.unwrap(), 0, "{}", captured.stderr());
    assert!(
        captured.stdout().contains("\"signed_in\": true"),
        "{}",
        captured.stdout()
    );
    assert_eq!(store.origins(), [server.url()]);
    server.shutdown().await;
}

async fn failed(plan: Plan, timeout: Duration) -> (Out, MemoryStore, Arc<FakeBrowser>, TestServer) {
    let server = TestServer::start().await;
    let browser = FakeBrowser::new(&server, plan);
    let store = MemoryStore::new();
    let out = run(
        &["auth", "login"],
        env_with(&server, &browser, timeout),
        &store,
    )
    .await;
    (out, store, browser, server)
}

#[tokio::test]
async fn a_denial_exits_3_and_stores_nothing() {
    let (out, store, browser, server) = failed(Plan::Deny, LONG).await;
    assert_eq!(out.code, 3, "{out:?}");
    assert_eq!(out.error()["code"], "login_denied");
    assert!(store.origins().is_empty());
    let trace = browser.trace().await.unwrap();
    assert_eq!(trace.consent_status, Some(200));
    server.shutdown().await;
}

#[tokio::test]
async fn a_callback_with_the_wrong_state_exits_3_and_stores_nothing() {
    let (out, store, browser, server) = failed(Plan::WrongState, LONG).await;
    assert_eq!(out.code, 3, "{out:?}");
    assert_eq!(out.error()["code"], "login_failed");
    assert!(store.origins().is_empty());
    // The browser is told the sign-in is not this command's.
    assert_eq!(browser.trace().await.unwrap().callback_status, Some(400));
    server.shutdown().await;
}

#[tokio::test]
async fn a_consent_post_from_the_api_origin_is_refused() {
    let (out, store, browser, server) = failed(Plan::WrongOrigin, Duration::from_secs(2)).await;
    let trace = browser.trace().await.unwrap();
    let status = trace.consent_status.unwrap();
    assert!(
        (400..500).contains(&status),
        "refused, not served: {trace:?}"
    );
    // No code was issued, so the CLI never hears back.
    assert_eq!(out.code, 3, "{out:?}");
    assert_eq!(out.error()["code"], "login_timeout");
    assert!(store.origins().is_empty());
    let issued: i64 = sqlx::query_scalar("SELECT count(*) FROM identity.cli_login")
        .fetch_one(server.test.admin())
        .await
        .unwrap();
    assert_eq!(issued, 0);
    server.shutdown().await;
}

#[tokio::test]
async fn a_timeout_exits_3_and_stores_nothing() {
    let (out, store, _browser, server) = failed(Plan::Nothing, Duration::from_millis(300)).await;
    assert_eq!(out.code, 3, "{out:?}");
    assert_eq!(out.error()["code"], "login_timeout");
    assert!(store.origins().is_empty());
    server.shutdown().await;
}

#[tokio::test]
async fn a_server_without_login_or_without_a_listener_exits_1() {
    let store = MemoryStore::new();
    let env = Env::empty().with_var("WRAPT_URL", "http://127.0.0.1:1");
    let out = run(&["auth", "login", "--no-browser"], env, &store).await;
    assert_eq!(out.code, 1, "{out:?}");
    assert_eq!(out.error()["code"], "network_error");
    assert!(store.origins().is_empty());

    // A server that answers, but is not Wrapt.
    let server = TestServer::start().await;
    let store = MemoryStore::new();
    // A listener that answers 404 to everything has no metadata document.
    let dead = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead_url = format!("http://127.0.0.1:{}", dead.local_addr().unwrap().port());
    let serve = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = dead.accept().await else {
                return;
            };
            tokio::spawn(async move {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                let mut buf = [0_u8; 1024];
                let _ = stream.read(&mut buf).await;
                let _ = stream
                    .write_all(
                        b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    )
                    .await;
            });
        }
    });
    let env = Env::empty().with_var("WRAPT_URL", &dead_url);
    let out = run(&["auth", "login", "--no-browser"], env, &store).await;
    assert_eq!(out.code, 1, "{out:?}");
    assert_eq!(out.error()["code"], "login_unavailable");
    serve.abort();
    server.shutdown().await;
}

#[tokio::test]
async fn login_without_a_keychain_fails_before_the_browser_opens() {
    let server = TestServer::start().await;
    let browser = FakeBrowser::new(&server, Plan::Allow);
    let store = wrapt_cli::UnavailableStore(wrapt_cli::exit::CliError::failure(
        "this platform has no keychain support; set WRAPT_TOKEN instead",
    ));
    let out = run(
        &["auth", "login"],
        env_with(&server, &browser, LONG),
        &store,
    )
    .await;
    assert_eq!(out.code, 1, "{out:?}");
    assert!(
        out.error()["message"]
            .as_str()
            .unwrap()
            .contains("WRAPT_TOKEN")
    );
    assert!(browser.opened().is_empty());
    // Reading is fine: WRAPT_TOKEN keeps working.
    let pat = server.pat(None).await;
    let out = run(&["whoami"], env_for(&server, Some(&pat.token)), &store).await;
    assert_eq!(out.code, 0, "{out:?}");
    server.shutdown().await;
}

// ---- the real keychain (plan D16) ----

/// Linux (CI) uses the kernel keyring and can run this; on macOS it would write to the user's
/// login keychain, so it is run by hand with `--ignored`.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "writes to the login keychain; run by hand"
)]
fn the_keyring_store_round_trips_a_value() {
    use wrapt_cli::{KeyringStore, Secret};

    let service = format!("wrapt-cli-test-{}", uuid::Uuid::now_v7());
    let store = KeyringStore::with_service(&service).unwrap();
    let origin = "http://127.0.0.1:65000";
    assert!(store.get(origin).unwrap().is_none());
    assert!(!store.delete(origin).unwrap());
    store
        .set(origin, &Secret::new("hrn_pat_fictional-keychain-value"))
        .unwrap();
    assert_eq!(
        store.get(origin).unwrap().unwrap().expose(),
        "hrn_pat_fictional-keychain-value"
    );
    store.set(origin, &Secret::new("hrn_pat_replaced")).unwrap();
    assert_eq!(
        store.get(origin).unwrap().unwrap().expose(),
        "hrn_pat_replaced"
    );
    assert!(store.delete(origin).unwrap());
    assert!(store.get(origin).unwrap().is_none());
}

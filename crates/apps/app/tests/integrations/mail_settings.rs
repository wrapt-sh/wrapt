//! OS6j (plan tasks 5 and 6): instance mail settings through the assembled app. The effective
//! source (config, settings, off), the admin routes (status, save, test), the vault, the audit
//! rows, the setup step. Mail is never really sent: a capture transport stands in for `[mail]`,
//! and a local fake SMTP server receives what the saved settings build. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, header};
use futures_core::future::BoxFuture;
use serde_json::{Value, json};
use sqlx::query_scalar;
use support::integrations::{Session, master_key, session};
use support::spec::Spec;
use support::{
    MAYA, TOM, TestApp, app_pool, body_json, config, grant_platform_roles, http_app,
    load_fixture_people, send,
};
use wrapt_app::{Overrides, ProcessRole, build_with};
use wrapt_core::principal::Role;
use wrapt_http::HttpApp;
use wrapt_mail::{OutgoingEmail, Transport, TransportError, TransportReceipt};
use wrapt_testkit::TestDb;

const MAIL: &str = "/api/v1/admin/mail";
const TEST: &str = "/api/v1/admin/mail:test";
const OPTIONS: &str = "/auth/options";
/// Fictional test passwords (not credentials).
const OTHER_PASSWORD: &str = "another-pass-0b8e4d71"; // gitleaks:allow
const ROTATED_PASSWORD: &str = "rotated-pass-5c19aa03"; // gitleaks:allow
const STEPS: &str = "/api/v1/admin/instance/steps";
const SETTING: &str = "/api/v1/admin/settings/system.mail_delivery";

const PASSWORD: &str = "planted-smtp-pass-7f3a91c2"; // gitleaks:allow
const MAYA_EMAIL: &str = "maya@wrapt.example";

// ------------------------------------------------------------------ fakes

/// A transport that records recipients and answers a scripted result (`0` sent, `1` auth, `2`
/// connection, `3` tls, `4` rejected, `5` mailbox-level transient, `6` hangs).
#[derive(Default)]
struct Capture {
    to: Mutex<Vec<String>>,
    mode: AtomicU8,
}

impl Transport for Capture {
    fn send<'a>(
        &'a self,
        email: &'a OutgoingEmail,
    ) -> BoxFuture<'a, Result<TransportReceipt, TransportError>> {
        self.to.lock().unwrap().push(email.to.address().to_owned());
        let result = match self.mode.load(Ordering::SeqCst) {
            0 => Ok(TransportReceipt {
                provider_message_id: None,
            }),
            1 => Err(permanent(wrapt_mail_api::codes::AUTH)),
            2 => Err(permanent(wrapt_mail_api::codes::CONNECTION)),
            3 => Err(permanent(wrapt_mail_api::codes::TLS)),
            4 => Err(permanent(wrapt_mail_api::codes::SMTP_REJECTED)),
            5 => Err(permanent(wrapt_mail_api::codes::INVALID_MESSAGE)),
            _ => {
                return Box::pin(async {
                    tokio::time::sleep(Duration::from_secs(30)).await;
                    Ok(TransportReceipt {
                        provider_message_id: None,
                    })
                });
            }
        };
        Box::pin(std::future::ready(result))
    }
}

fn permanent(code: &'static str) -> TransportError {
    TransportError::Permanent {
        code,
        smtp_status: None,
    }
}

/// A minimal SMTP server on a free port: it greets, accepts every command, and records each
/// `RCPT TO` address.
struct FakeSmtp {
    port: u16,
    to: Arc<Mutex<Vec<String>>>,
}

impl FakeSmtp {
    async fn start() -> Self {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let to = Arc::new(Mutex::new(Vec::new()));
        let seen = to.clone();
        tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                let seen = seen.clone();
                tokio::spawn(async move {
                    let (read, mut write) = stream.into_split();
                    let mut read = BufReader::new(read);
                    let _ = write.write_all(b"220 fake.example ESMTP\r\n").await;
                    let mut data = false;
                    let mut line = String::new();
                    loop {
                        line.clear();
                        if read.read_line(&mut line).await.unwrap_or(0) == 0 {
                            return;
                        }
                        if data {
                            if line == ".\r\n" {
                                data = false;
                                let _ = write.write_all(b"250 queued\r\n").await;
                            }
                            continue;
                        }
                        let upper = line.to_ascii_uppercase();
                        let reply: &[u8] = if upper.starts_with("EHLO") || upper.starts_with("HELO")
                        {
                            b"250 fake.example\r\n"
                        } else if upper.starts_with("DATA") {
                            data = true;
                            b"354 go ahead\r\n"
                        } else if upper.starts_with("QUIT") {
                            let _ = write.write_all(b"221 bye\r\n").await;
                            return;
                        } else {
                            if upper.starts_with("RCPT TO:") {
                                let address = line[8..]
                                    .trim()
                                    .trim_start_matches('<')
                                    .trim_end_matches('>')
                                    .to_owned();
                                seen.lock().unwrap().push(address);
                            }
                            b"250 ok\r\n"
                        };
                        let _ = write.write_all(reply).await;
                    }
                });
            }
        });
        Self { port, to }
    }

    async fn wait(&self, count: usize) -> Vec<String> {
        for _ in 0..300 {
            if self.to.lock().unwrap().len() >= count {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        self.to.lock().unwrap().clone()
    }
}

// ------------------------------------------------------------------ the world

struct Opts {
    /// `[mail]` enabled with this transport (the file configuration); `None`: mail disabled.
    file: Option<Arc<Capture>>,
    vault: bool,
    extra: Vec<(&'static str, String)>,
}

impl Default for Opts {
    fn default() -> Self {
        Self {
            file: None,
            vault: true,
            extra: Vec::new(),
        }
    }
}

struct World {
    t: TestApp,
    app: HttpApp,
    spec: Spec,
    maya: Session,
    tom: Session,
}

async fn world(opts: Opts) -> World {
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let key = master_key();
    let mut settings: Vec<(&str, String)> = Vec::new();
    if opts.file.is_none() {
        settings.push(("WRAPT__MAIL__TRANSPORT", "disabled".to_owned()));
    }
    if opts.vault {
        settings.push(("WRAPT__INTEGRATIONS__LOCAL_MASTER_KEY", key));
    }
    settings.extend(opts.extra.iter().cloned());
    let pairs: Vec<(&str, &str)> = settings.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let cfg = config(&test, &pairs);
    let clock = wrapt_testkit::manual_clock();
    let dyn_clock: Arc<dyn wrapt_core::time::Clock> = clock.clone();
    let transport: Option<Arc<dyn Transport>> = opts.file.map(|c| c as _);
    let app = Box::pin(build_with(
        cfg,
        ProcessRole::Server,
        Overrides {
            db: Some(app_pool(&test).await),
            clock: Some(dyn_clock),
            mail_transport: transport,
            ..Overrides::default()
        },
    ))
    .await
    .unwrap();
    let t = TestApp { test, app, clock };
    load_fixture_people(&t).await;
    let http = http_app(&t);
    let spec = Spec::new(&wrapt_app::http::document(&t.app).unwrap());
    let maya = session(&t, &http, MAYA).await;
    let tom = session(&t, &http, TOM).await;
    World {
        t,
        app: http,
        spec,
        maya,
        tom,
    }
}

impl World {
    async fn call_with(
        &self,
        who: Option<&Session>,
        verb: &str,
        uri: &str,
        body: Option<&Value>,
        bearer: Option<&str>,
    ) -> (u16, Value, axum::http::HeaderMap) {
        let mut b = Request::builder().method(verb).uri(uri);
        if let Some(who) = who {
            b = b.header(header::COOKIE, &who.cookie);
            if verb != "GET" {
                b = b
                    .header(header::ORIGIN, support::APP_ORIGIN)
                    .header("x-csrf-token", &who.csrf);
            }
        }
        if let Some(token) = bearer {
            b = b.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        if verb != "GET" {
            b = b.header("Idempotency-Key", uuid::Uuid::now_v7().to_string());
        }
        let req = match body {
            Some(json) => b
                .header(header::CONTENT_TYPE, "application/merge-patch+json")
                .body(Body::from(json.to_string()))
                .unwrap(),
            None => b.body(Body::empty()).unwrap(),
        };
        let res = send(&self.app, req, None).await;
        let status = res.status().as_u16();
        let headers = res.headers().clone();
        (status, body_json(res).await, headers)
    }

    async fn call(
        &self,
        who: Option<&Session>,
        verb: &str,
        uri: &str,
        body: Option<&Value>,
    ) -> (u16, Value) {
        let (status, body, _) = self.call_with(who, verb, uri, body, None).await;
        (status, body)
    }

    /// As [`call`](Self::call) as Maya, asserting `status` and the live OpenAPI schema.
    async fn admin(&self, verb: &str, uri: &str, body: Option<&Value>, status: u16) -> Value {
        let (got, value, headers) = self
            .call_with(Some(&self.maya), verb, uri, body, None)
            .await;
        assert_eq!(got, status, "{verb} {uri}: {value}");
        let content = header_of_map(&headers);
        self.spec.check(verb, uri, status, &content, &value);
        value
    }

    async fn status(&self) -> Value {
        self.admin("GET", MAIL, None, 200).await
    }

    async fn mail_on(&self) -> bool {
        let (status, options) = self.call(None, "GET", OPTIONS, None).await;
        assert_eq!(status, 200, "{options}");
        options["mail"].as_bool().unwrap()
    }

    async fn count(&self, sql: &str) -> i64 {
        query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
            .fetch_one(self.t.test.admin())
            .await
            .unwrap()
    }

    async fn secrets(&self) -> i64 {
        self.count("SELECT count(*) FROM integrations.connection WHERE provider = 'mail_secret'")
            .await
    }

    async fn pat(&self) -> String {
        let cx = support::session_cx(&self.t, MAYA, Role::Admin, 0);
        self.t
            .app
            .platform
            .identity
            .tokens()
            .create(
                &cx,
                wrapt_identity::CreatePat {
                    name: "Mail test".into(),
                    scopes: Some(vec!["harness:admin".parse().unwrap()]),
                    expires_in_days: Some(1),
                },
            )
            .await
            .unwrap()
            .token
    }

    /// Everything the stores hold about the mail setting, as one text.
    async fn dump(&self) -> String {
        let mut out = String::new();
        for sql in [
            "SELECT coalesce(string_agg(row_to_json(x)::text, ' '), '') FROM settings.value x",
            "SELECT coalesce(string_agg(row_to_json(x)::text, ' '), '') FROM audit.entry x",
            "SELECT coalesce(string_agg(row_to_json(x)::text, ' '), '') FROM integrations.connection x",
        ] {
            out.push_str(&self.count_text(sql).await);
        }
        out
    }

    async fn count_text(&self, sql: &str) -> String {
        query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
            .fetch_one(self.t.test.admin())
            .await
            .unwrap()
    }
}

fn header_of_map(headers: &axum::http::HeaderMap) -> String {
    headers[header::CONTENT_TYPE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned()
}

fn smtp_save(version: i64, port: u16) -> Value {
    json!({
        "expected_version": version,
        "transport": "smtp",
        "from_address": "mail@wrapt.example",
        "from_name": "Wrapt Mail",
        "smtp": {"host": "127.0.0.1", "port": port, "tls": "none"},
    })
}

fn tls_save(version: i64) -> Value {
    json!({
        "expected_version": version,
        "transport": "smtp",
        "from_address": "mail@wrapt.example",
        "smtp": {"host": "smtp.example", "port": 587, "tls": "starttls", "username": "relay"},
        "smtp_password": PASSWORD,
    })
}

async fn audit(w: &World, action: &str) -> Vec<(String, String, Value)> {
    sqlx::query_as::<_, (String, String, Value)>(
        "SELECT category, outcome, details FROM audit.entry WHERE action = $1",
    )
    .bind(action)
    .fetch_all(w.t.test.admin())
    .await
    .unwrap()
}

// ------------------------------------------------------------------ source

#[tokio::test]
async fn nothing_configured_stays_off() {
    let w = world(Opts::default()).await;
    let s = w.status().await;
    assert_eq!(s["source"], "off", "{s}");
    assert_eq!(s["transport"], "off");
    assert!(s["config"].is_null());
    assert_eq!(s["vault"]["available"], true);
    assert_eq!(
        s["vault"]["env_var"],
        "WRAPT__INTEGRATIONS__LOCAL_MASTER_KEY"
    );
    assert!(!w.mail_on().await);
    assert!(!w.t.app.platform.mail.is_enabled());
    // Reading creates nothing.
    assert_eq!(
        w.count("SELECT count(*) FROM settings.value WHERE key = 'system.mail_delivery'")
            .await,
        0
    );
    assert_eq!(w.secrets().await, 0);
}

#[tokio::test]
async fn config_wins_over_settings_and_every_write_is_409() {
    let capture = Arc::new(Capture::default());
    let w = world(Opts {
        file: Some(capture),
        ..Opts::default()
    })
    .await;
    let s = w.status().await;
    assert_eq!(s["source"], "config", "{s}");
    assert_eq!(s["config"]["transport"], "smtp");
    assert_eq!(s["config"]["host"], "127.0.0.1");
    assert!(w.mail_on().await);

    // Even a saved setting (planted straight into the table) does not take over.
    sqlx::query(
        "INSERT INTO settings.value (key, value, version, updated_at) VALUES \
         ('system.mail_delivery', '{\"transport\":\"smtp\",\"from_address\":\"x@wrapt.example\",\"smtp\":{\"host\":\"other.example\"}}', 2, now())",
    )
    .execute(w.t.test.admin())
    .await
    .unwrap();
    w.t.app.platform.settings.reload().await.unwrap();
    let s = w.status().await;
    assert_eq!(s["source"], "config");
    assert_eq!(s["config"]["host"], "127.0.0.1");

    for (verb, uri, body) in [
        ("PATCH", MAIL, Some(smtp_save(2, 2525))),
        ("POST", TEST, None),
    ] {
        let body = body.as_ref();
        let (status, problem) = w.call(Some(&w.maya), verb, uri, body).await;
        if uri == TEST {
            // The test sends through whatever is effective; the config is read-only, not refused.
            assert_eq!(status, 200, "{problem}");
        } else {
            assert_eq!(status, 409, "{problem}");
            assert_eq!(problem["code"], "mail_set_in_config");
        }
    }
}

#[tokio::test]
async fn a_saved_configuration_is_live_after_a_restart() {
    let w = world(Opts::default()).await;
    // A row saved by an earlier process; this process loads it and refreshes at boot.
    sqlx::query(
        "INSERT INTO settings.value (key, value, version, updated_at) VALUES \
         ('system.mail_delivery', '{\"transport\":\"ses\",\"from_address\":\"x@wrapt.example\",\"ses\":{\"region\":\"eu-west-1\"}}', 5, now())",
    )
    .execute(w.t.test.admin())
    .await
    .unwrap();
    let platform = &w.t.app.platform;
    platform.settings.load().await.unwrap();
    wrapt_app::mail_settings::refresh_now(platform).await;
    assert!(platform.mail.is_enabled());
    assert_eq!(platform.mail.snapshot().generation(), 5);
    assert!(w.mail_on().await);
    assert_eq!(w.status().await["source"], "settings");
}

#[tokio::test]
async fn the_generic_settings_routes_refuse_the_key_with_a_neutral_code() {
    let w = world(Opts::default()).await;
    let (status, problem) = w
        .call(
            Some(&w.maya),
            "PATCH",
            SETTING,
            Some(&json!({"value": {"transport": "off"}})),
        )
        .await;
    assert_eq!(status, 409, "{problem}");
    assert_eq!(problem["code"], "conflict");
    let (status, problem) = w
        .call(
            Some(&w.maya),
            "PATCH",
            SETTING,
            Some(&json!({"value": null})),
        )
        .await;
    assert_eq!(status, 409, "{problem}");
    assert_eq!(problem["code"], "conflict");
}

// ------------------------------------------------------------------ status

#[tokio::test]
async fn get_never_returns_a_secret_and_a_member_gets_404() {
    let w = world(Opts::default()).await;
    w.admin("PATCH", MAIL, Some(&tls_save(1)), 200).await;
    let (status, body) = w.call(Some(&w.maya), "GET", MAIL, None).await;
    assert_eq!(status, 200);
    let text = body.to_string();
    assert!(!text.contains(PASSWORD), "{text}");
    assert_eq!(body["smtp"]["password_set"], true);
    assert_eq!(body["smtp"]["username"], "relay");
    assert!(!text.contains("password_ref"), "{text}");
    assert_eq!(body["source"], "settings");
    // A member sees nothing, for every verb.
    for (verb, uri, body) in [
        ("GET", MAIL, None),
        ("PATCH", MAIL, Some(tls_save(1))),
        ("POST", TEST, None),
    ] {
        let (status, _) = w.call(Some(&w.tom), verb, uri, body.as_ref()).await;
        assert_eq!(status, 404, "{verb} {uri}");
    }
    let (status, _) = w.call(None, "GET", MAIL, None).await;
    assert_eq!(status, 401);
}

// ------------------------------------------------------------------ save

#[tokio::test]
async fn a_save_needs_a_fresh_sign_in_and_refuses_a_token() {
    let w = world(Opts::default()).await;
    let pat = w.pat().await;
    for uri_body in [
        (MAIL, "PATCH", Some(smtp_save(1, 2525))),
        (TEST, "POST", None),
    ] {
        let (uri, verb, body) = uri_body;
        let (status, problem, _) = w
            .call_with(None, verb, uri, body.as_ref(), Some(&pat))
            .await;
        assert_eq!(status, 403, "{uri}: {problem}");
        assert_eq!(problem["code"], "step_up_required");
    }
    w.t.clock.advance(jiff::SignedDuration::from_secs(16 * 60));
    // Reading is fine; changing is not.
    w.admin("GET", MAIL, None, 200).await;
    for (verb, uri, body) in [
        ("PATCH", MAIL, Some(smtp_save(1, 2525))),
        ("POST", TEST, None),
    ] {
        let (status, problem) = w.call(Some(&w.maya), verb, uri, body.as_ref()).await;
        assert_eq!(status, 403, "{uri}: {problem}");
        assert_eq!(problem["code"], "step_up_required");
    }
    assert!(!w.mail_on().await);
}

#[tokio::test]
async fn a_save_validates_the_final_state_like_the_file_configuration() {
    let w = world(Opts::default()).await;
    let bad = |patch: Value| {
        let mut base = json!({"expected_version": 1});
        for (k, v) in patch.as_object().unwrap() {
            base[k] = v.clone();
        }
        base
    };
    // Missing sender and host.
    let problem = w
        .admin("PATCH", MAIL, Some(&bad(json!({"transport": "smtp"}))), 422)
        .await;
    let pointers: Vec<&str> = problem["errors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["pointer"].as_str().unwrap())
        .collect();
    assert!(pointers.contains(&"/from_address"), "{problem}");
    // A username without a password, in the request or the vault.
    let problem = w
        .admin(
            "PATCH",
            MAIL,
            Some(&bad(json!({
                "transport": "smtp", "from_address": "a@wrapt.example",
                "smtp": {"host": "smtp.example", "tls": "starttls", "username": "relay"},
            }))),
            422,
        )
        .await;
    assert!(
        problem["errors"].to_string().contains("/smtp/password"),
        "{problem}"
    );
    // tls none is a development-only mode; this app runs in development, but credentials
    // never go over it.
    let problem = w
        .admin(
            "PATCH",
            MAIL,
            Some(&bad(json!({
                "transport": "smtp", "from_address": "a@wrapt.example",
                "smtp": {"host": "smtp.example", "tls": "none", "username": "relay"},
                "smtp_password": PASSWORD,
            }))),
            422,
        )
        .await;
    assert!(
        problem["errors"].to_string().contains("/smtp/tls"),
        "{problem}"
    );
    assert!(!problem.to_string().contains(PASSWORD));
    // A password and its removal together.
    w.admin(
        "PATCH",
        MAIL,
        Some(&bad(
            json!({"smtp_password": "x", "clear_smtp_password": true}),
        )),
        422,
    )
    .await;
    // A malformed sender, an SES role that is not an ARN.
    w.admin(
        "PATCH",
        MAIL,
        Some(&bad(
            json!({"transport": "ses", "from_address": "not an address",
            "ses": {"region": "us-east-2"}}),
        )),
        422,
    )
    .await;
    w.admin(
        "PATCH",
        MAIL,
        Some(&bad(
            json!({"transport": "ses", "from_address": "a@wrapt.example",
            "ses": {"region": "us-east-2", "role_arn": "not-an-arn-but-twenty-chars"}}),
        )),
        422,
    )
    .await;
    // Nothing was stored by any refusal, and no secret was written.
    assert_eq!(w.status().await["version"], 1);
    assert_eq!(w.secrets().await, 0);
    assert!(!w.mail_on().await);
}

#[tokio::test]
async fn settings_only_builds_smtp_and_ses_and_follows_a_save_and_a_disable_at_once() {
    let w = world(Opts::default()).await;
    assert!(!w.mail_on().await);
    let s = w.admin("PATCH", MAIL, Some(&smtp_save(1, 2525)), 200).await;
    assert_eq!(s["source"], "settings", "{s}");
    assert_eq!(s["transport"], "smtp");
    assert_eq!(s["from_name"], "Wrapt Mail");
    assert_eq!(s["version"], 2);
    // No restart: the reset and sign-up paths see mail at once.
    assert!(w.mail_on().await);
    let snapshot = w.t.app.platform.mail.snapshot();
    assert_eq!(
        snapshot.config().from.as_deref(),
        Some("\"Wrapt Mail\" <mail@wrapt.example>")
    );
    assert_eq!(snapshot.generation(), 2);

    // SES: no static keys, region and optional role only.
    let s = w
        .admin(
            "PATCH",
            MAIL,
            Some(&json!({"expected_version": 2, "transport": "ses",
                "ses": {"region": "eu-west-1"}})),
            200,
        )
        .await;
    assert_eq!(s["transport"], "ses");
    assert_eq!(s["ses"]["region"], "eu-west-1");
    assert!(w.mail_on().await);
    assert_eq!(
        w.t.app.platform.mail.snapshot().config().transport,
        wrapt_mail::TransportKind::Ses
    );

    // Disabling turns it off with no restart.
    let s = w
        .admin(
            "PATCH",
            MAIL,
            Some(&json!({"expected_version": 3, "transport": "off"})),
            200,
        )
        .await;
    assert_eq!(s["source"], "off");
    assert!(!w.mail_on().await);
    assert!(!w.t.app.platform.mail.is_enabled());
}

#[tokio::test]
async fn a_stale_save_is_refused_and_leaves_no_orphan_secret() {
    let w = world(Opts::default()).await;
    w.admin("PATCH", MAIL, Some(&tls_save(1)), 200).await;
    assert_eq!(w.secrets().await, 1);
    let live = w.t.app.platform.mail.snapshot().generation();
    // A second save against version 1 is stale: the new password is stored first, then the
    // version check refuses, and the new reference is removed again.
    let mut stale = tls_save(1);
    stale["smtp_password"] = json!(OTHER_PASSWORD);
    let (status, problem) = w.call(Some(&w.maya), "PATCH", MAIL, Some(&stale)).await;
    assert_eq!(status, 412, "{problem}");
    assert_eq!(problem["code"], "version_conflict");
    assert_eq!(w.secrets().await, 1, "no orphan");
    assert_eq!(w.t.app.platform.mail.snapshot().generation(), live);
    assert_eq!(w.status().await["version"], 2);
    assert!(!w.dump().await.contains(OTHER_PASSWORD));
}

#[tokio::test]
async fn the_password_lives_only_in_the_vault_a_secret_only_change_advances_the_version_and_clear_works()
 {
    let w = world(Opts::default()).await;
    let s = w.admin("PATCH", MAIL, Some(&tls_save(1)), 200).await;
    assert_eq!(s["version"], 2);
    assert_eq!(s["smtp"]["password_set"], true);
    assert_eq!(w.secrets().await, 1);
    let dump = w.dump().await;
    assert!(!dump.contains(PASSWORD), "no row holds the password");
    // The mail state has it (the transport needs it); nothing else does.
    assert_eq!(
        w.t.app
            .platform
            .mail
            .snapshot()
            .config()
            .smtp
            .as_ref()
            .and_then(|s| s.password.as_ref())
            .map(wrapt_config::Secret::expose),
        Some(PASSWORD)
    );
    let first_ref = w.count_text("SELECT value->'smtp'->>'password_ref' FROM settings.value WHERE key = 'system.mail_delivery'").await;

    // A new password alone: same fields, a new reference, the version advances, the old
    // reference is gone.
    let s = w
        .admin(
            "PATCH",
            MAIL,
            Some(&json!({"expected_version": 2, "smtp_password": ROTATED_PASSWORD})),
            200,
        )
        .await;
    assert_eq!(s["version"], 3);
    assert_eq!(w.secrets().await, 1, "the old reference was deleted");
    let second_ref = w.count_text("SELECT value->'smtp'->>'password_ref' FROM settings.value WHERE key = 'system.mail_delivery'").await;
    assert_ne!(first_ref, second_ref);
    assert_eq!(
        w.t.app
            .platform
            .mail
            .snapshot()
            .config()
            .smtp
            .as_ref()
            .and_then(|s| s.password.as_ref())
            .map(wrapt_config::Secret::expose),
        Some(ROTATED_PASSWORD)
    );

    // Clearing the password while a username remains is refused (final state invalid) ...
    w.admin(
        "PATCH",
        MAIL,
        Some(&json!({"expected_version": 3, "clear_smtp_password": true})),
        422,
    )
    .await;
    assert_eq!(w.secrets().await, 1);
    // ... and clearing both works: the secret is deleted and the setting forgets it.
    let s = w
        .admin(
            "PATCH",
            MAIL,
            Some(&json!({"expected_version": 3, "clear_smtp_password": true,
                "smtp": {"username": null}})),
            200,
        )
        .await;
    assert_eq!(s["smtp"]["password_set"], false);
    assert!(s["smtp"]["username"].is_null());
    assert_eq!(w.secrets().await, 0);
    let dump = w.dump().await;
    assert!(!dump.contains(ROTATED_PASSWORD) && !dump.contains(PASSWORD));
    assert!(
        !w.t.app
            .platform
            .mail
            .snapshot()
            .config()
            .smtp
            .as_ref()
            .unwrap()
            .password
            .is_some()
    );
}

#[tokio::test]
async fn a_save_on_a_stale_cache_never_republishes_a_deleted_password_reference() {
    let w = world(Opts::default()).await;
    w.admin("PATCH", MAIL, Some(&tls_save(1)), 200).await;
    // Another process rotates the password: the row advances to version 3 under a new
    // reference and the old secret is deleted, while this process's cache stays at version 2.
    w.count_text(
        "WITH u AS (UPDATE settings.value SET version = 3, \
         value = jsonb_set(value, '{smtp,password_ref}', '\"0123456789abcdef0123456789abcdef\"') \
         WHERE key = 'system.mail_delivery' RETURNING 1), \
         d AS (DELETE FROM integrations.connection WHERE provider = 'mail_secret' RETURNING 1) \
         SELECT 'ok'",
    )
    .await;
    assert_eq!(w.secrets().await, 0);
    // A non-password change with the new version must keep the database's reference.
    w.admin(
        "PATCH",
        MAIL,
        Some(&json!({"expected_version": 3, "from_name": "Renamed"})),
        200,
    )
    .await;
    let stored = w.count_text("SELECT value->'smtp'->>'password_ref' FROM settings.value WHERE key = 'system.mail_delivery'").await;
    assert_eq!(
        stored, "0123456789abcdef0123456789abcdef",
        "the deleted reference came back"
    );
}

#[tokio::test]
async fn without_an_encryption_key_a_secret_is_refused_and_the_status_says_so() {
    let w = world(Opts {
        vault: false,
        ..Opts::default()
    })
    .await;
    let s = w.status().await;
    assert_eq!(s["vault"]["available"], false);
    assert_eq!(
        s["vault"]["env_var"],
        "WRAPT__INTEGRATIONS__LOCAL_MASTER_KEY"
    );
    let (status, problem) = w
        .call(Some(&w.maya), "PATCH", MAIL, Some(&tls_save(1)))
        .await;
    assert_eq!(status, 409, "{problem}");
    assert_eq!(problem["code"], "vault_unavailable");
    assert!(!problem.to_string().contains(PASSWORD));
    assert_eq!(w.status().await["version"], 1);
    // A relay without credentials needs no vault.
    let s = w.admin("PATCH", MAIL, Some(&smtp_save(1, 2525)), 200).await;
    assert_eq!(s["source"], "settings");
}

#[tokio::test]
async fn audit_rows_exist_for_save_secret_set_clear_and_test_and_hold_no_secret_or_address() {
    let w = world(Opts::default()).await;
    let smtp = FakeSmtp::start().await;
    w.admin("PATCH", MAIL, Some(&tls_save(1)), 200).await;
    w.admin(
        "PATCH",
        MAIL,
        Some(&json!({"expected_version": 2, "clear_smtp_password": true,
            "smtp": {"username": null, "host": "127.0.0.1", "port": smtp.port, "tls": "none"}})),
        200,
    )
    .await;
    w.admin("POST", TEST, None, 200).await;
    assert_eq!(audit(&w, "settings.value.updated").await.len(), 2);
    assert_eq!(audit(&w, "integrations.mail_secret_set").await.len(), 1);
    assert_eq!(audit(&w, "integrations.mail_secret_delete").await.len(), 1);
    let tested = audit(&w, "mail.delivery_tested").await;
    assert_eq!(tested.len(), 1);
    assert_eq!(tested[0].0, "security");
    assert_eq!(tested[0].1, "success");
    assert_eq!(tested[0].2["code"], Value::Null);
    let dump = w.dump().await;
    assert!(!dump.contains(PASSWORD));
    assert!(
        !tested[0].2.to_string().contains("wrapt.example"),
        "the test row holds no address"
    );
}

// ------------------------------------------------------------------ the test message

#[tokio::test]
async fn the_test_goes_only_to_the_signed_in_admin_whatever_the_request_says() {
    let capture = Arc::new(Capture::default());
    let w = world(Opts {
        file: Some(capture.clone()),
        ..Opts::default()
    })
    .await;
    let body = json!({"to": "victim@elsewhere.example", "recipient": "victim@elsewhere.example"});
    let (status, out) = w
        .call(
            Some(&w.maya),
            "POST",
            &format!("{TEST}?to=victim@elsewhere.example&recipient=victim@elsewhere.example"),
            Some(&body),
        )
        .await;
    assert_eq!(status, 200, "{out}");
    assert_eq!(out, json!({"ok": true}));
    assert_eq!(*capture.to.lock().unwrap(), [MAYA_EMAIL]);
    assert!(!out.to_string().contains("wrapt.example"));
    w.spec.check("POST", TEST, 200, "application/json", &out);
}

#[tokio::test]
async fn the_test_sends_the_saved_settings_to_a_real_relay() {
    let w = world(Opts::default()).await;
    let smtp = FakeSmtp::start().await;
    // Off: the closed code mail_off.
    let out = w.admin("POST", TEST, None, 200).await;
    assert_eq!(out, json!({"ok": false, "code": "mail_off"}));
    w.admin("PATCH", MAIL, Some(&smtp_save(1, smtp.port)), 200)
        .await;
    // Advance past the throttle of the first call.
    w.t.clock.advance(jiff::SignedDuration::from_secs(30));
    let out = w.admin("POST", TEST, None, 200).await;
    assert_eq!(out, json!({"ok": true}));
    assert_eq!(smtp.wait(1).await, [MAYA_EMAIL]);
}

#[tokio::test]
async fn each_closed_failure_code_is_mapped_and_leaks_nothing() {
    let capture = Arc::new(Capture::default());
    let w = world(Opts {
        file: Some(capture.clone()),
        ..Opts::default()
    })
    .await;
    for (mode, code) in [
        (1, "auth_failed"),
        (2, "connection_refused"),
        (3, "tls"),
        (4, "rejected"),
        (5, "unknown"),
    ] {
        capture.mode.store(mode, Ordering::SeqCst);
        w.t.clock.advance(jiff::SignedDuration::from_secs(30));
        let out = w.admin("POST", TEST, None, 200).await;
        assert_eq!(out, json!({"ok": false, "code": code}), "mode {mode}");
    }
    let failed = audit(&w, "mail.delivery_tested").await;
    assert_eq!(failed.len(), 5);
    assert!(failed.iter().all(|(_, outcome, _)| outcome == "failed"));
    let codes: Vec<&str> = failed
        .iter()
        .map(|(_, _, d)| d["code"].as_str().unwrap())
        .collect();
    assert!(codes.contains(&"auth_failed"));
    assert!(
        !failed
            .iter()
            .any(|(_, _, d)| d.to_string().contains("wrapt.example"))
    );
}

#[tokio::test]
async fn a_stalled_provider_answers_code_timeout_not_a_generic_503() {
    let capture = Arc::new(Capture::default());
    capture.mode.store(6, Ordering::SeqCst);
    let w = world(Opts {
        file: Some(capture),
        // The handler cap of the whole stack; the route deadline is four fifths of it.
        extra: vec![("WRAPT__HTTP__HANDLER_TIMEOUT_MS", "2500".to_owned())],
        ..Opts::default()
    })
    .await;
    let out = w.admin("POST", TEST, None, 200).await;
    assert_eq!(out, json!({"ok": false, "code": "timeout"}));
}

#[tokio::test]
async fn the_test_is_throttled_per_admin() {
    let capture = Arc::new(Capture::default());
    let w = world(Opts {
        file: Some(capture),
        ..Opts::default()
    })
    .await;
    w.admin("POST", TEST, None, 200).await;
    // The second call within 20 seconds is refused, with Retry-After.
    let (status, problem, headers) = w.call_with(Some(&w.maya), "POST", TEST, None, None).await;
    assert_eq!(status, 429, "{problem}");
    assert_eq!(problem["code"], "rate_limited");
    let retry: u64 = headers["retry-after"].to_str().unwrap().parse().unwrap();
    assert!((1..=20).contains(&retry), "{retry}");
    // Ten in an hour: spaced by 21 seconds the first ten pass and the eleventh is refused.
    for i in 1..10 {
        w.t.clock.advance(jiff::SignedDuration::from_secs(21));
        let (status, out) = w.call(Some(&w.maya), "POST", TEST, None).await;
        assert_eq!(status, 200, "call {}: {out}", i + 1);
    }
    w.t.clock.advance(jiff::SignedDuration::from_secs(21));
    let (status, _, headers) = w.call_with(Some(&w.maya), "POST", TEST, None, None).await;
    assert_eq!(status, 429);
    let retry: u64 = headers["retry-after"].to_str().unwrap().parse().unwrap();
    assert!(retry > 20, "the hourly limit waits longer: {retry}");
    // The hour passes: allowed again.
    w.t.clock.advance(jiff::SignedDuration::from_secs(3600));
    let again = session(&w.t, &w.app, MAYA).await;
    let (status, _) = w.call(Some(&again), "POST", TEST, None).await;
    assert_eq!(status, 200);
}

// ------------------------------------------------------------------ the setup step

fn step<'a>(list: &'a Value, id: &str) -> Option<&'a Value> {
    list["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == id)
}

#[tokio::test]
async fn the_mail_step_is_optional_done_after_a_save_and_when_the_file_sets_it() {
    let w = world(Opts::default()).await;
    let list = w.admin("GET", STEPS, None, 200).await;
    let mail = step(&list, "mail").expect("the mail step is always listed");
    assert_eq!(mail["required"], false, "{mail}");
    assert_eq!(mail["state"], "todo");
    let ids: Vec<&str> = list["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["id"].as_str().unwrap())
        .collect();
    let at = |id: &str| ids.iter().position(|i| *i == id).unwrap();
    assert!(at("runner") < at("mail"), "{ids:?}");

    // Dismissible.
    let (status, out) = w
        .call(
            Some(&w.maya),
            "POST",
            &format!("{STEPS}/mail:dismiss"),
            Some(&json!({})),
        )
        .await;
    assert_eq!(status, 200, "{out}");
    assert_eq!(out["state"], "dismissed");
    w.call(
        Some(&w.maya),
        "POST",
        &format!("{STEPS}/mail:reopen"),
        Some(&json!({})),
    )
    .await;

    // Done after a save, naming the source.
    w.admin("PATCH", MAIL, Some(&smtp_save(1, 2525)), 200).await;
    let list = w.admin("GET", STEPS, None, 200).await;
    let mail = step(&list, "mail").unwrap();
    assert_eq!(mail["state"], "done", "{mail}");
    assert!(
        mail["detail"].as_str().unwrap().contains("settings"),
        "{mail}"
    );

    // And done when `[mail]` sets it.
    let w = world(Opts {
        file: Some(Arc::new(Capture::default())),
        ..Opts::default()
    })
    .await;
    let list = w.admin("GET", STEPS, None, 200).await;
    let mail = step(&list, "mail").unwrap();
    assert_eq!(mail["state"], "done", "{mail}");
    assert!(
        mail["detail"]
            .as_str()
            .unwrap()
            .contains("server configuration"),
        "{mail}"
    );
}

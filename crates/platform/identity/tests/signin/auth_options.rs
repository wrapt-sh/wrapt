//! `GET /auth/options` (OS6g T1, plan D3): the one public JSON read the SPA's sign-in pages make.
//! Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::{Arc, Mutex};

use futures_core::future::BoxFuture;
use http::StatusCode;
use serde_json::{Value, json};
use support::generic::multi_with;
use support::password::{password_config, password_env};
use support::web::{Resp, get, google_env, send};
use support::{MAYA, admin_cx, fixture, fixture_with, seeds};
use wrapt_core::principal::Role;
use wrapt_identity::password::{PasswordResetNotifier, ResetNotice};
use wrapt_identity::{
    InstanceNameSource, SignupMode, SignupNotice, SignupNotifier, UpdateSignupPolicy,
};

fn json_of(r: &Resp) -> Value {
    serde_json::from_str(&r.body).unwrap_or_else(|_| panic!("not JSON: {r:?}"))
}

struct Mailer(Mutex<u32>);

impl SignupNotifier for Mailer {
    fn notify<'a>(&'a self, _: &'a SignupNotice) -> BoxFuture<'a, ()> {
        *self.0.lock().unwrap() += 1;
        Box::pin(async {})
    }
}

struct Resetter;

impl PasswordResetNotifier for Resetter {
    fn notify<'a>(&'a self, _: &'a ResetNotice) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
}

struct Named(&'static str);

impl InstanceNameSource for Named {
    fn instance_name(&self) -> BoxFuture<'_, Option<String>> {
        let name = self.0.to_owned();
        Box::pin(async move { Some(name) })
    }
}

#[tokio::test]
async fn a_fresh_instance_reports_pending_with_nothing_enabled() {
    let f = fixture().await;
    let router = f.identity.router();
    let r = send(&router, get("/auth/options", None)).await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    assert!(r.header("cache-control").contains("no-store"));
    assert!(r.header("content-type").starts_with("application/json"));
    assert_eq!(
        json_of(&r),
        json!({
            "instance_name": "Wrapt",
            "setup": "pending",
            "admin_exists": false,
            "password": false,
            "local": false,
            "local_sign_in": false,
            "passkey": false,
            "magic_link": false,
            "providers": [],
            "signup": "invite",
            "signup_email": false,
            "mail": false
        })
    );
}

#[tokio::test]
async fn setup_is_complete_once_an_admin_is_seeded_and_the_password_flag_follows_the_config() {
    let (f, router) = password_env().await;
    let r = send(&router, get("/auth/options", None)).await;
    let body = json_of(&r);
    assert_eq!(body["setup"], "complete");
    assert_eq!(body["admin_exists"], true);
    assert_eq!(body["password"], true);
    // No notifier: no mail, no emailed sign-up.
    assert_eq!(body["mail"], false);
    assert_eq!(body["signup_email"], false);
    drop(f);
}

#[tokio::test]
async fn the_options_answer_without_a_session_and_carry_no_secret() {
    let env = google_env("http://localhost:5173").await;
    let r = send(&env.router, get("/auth/options", None)).await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    let body = json_of(&r);
    let providers = body["providers"].as_array().unwrap();
    assert_eq!(providers.len(), 1, "{body}");
    assert_eq!(providers[0]["slug"], "google");
    assert_eq!(providers[0]["preset"], "google");
    assert_eq!(providers[0]["start_path"], "/auth/google");
    assert!(!providers[0]["display_name"].as_str().unwrap().is_empty());
    for forbidden in ["secret", "client_id", "domains", "count", "issuer"] {
        assert!(
            !r.body.contains(forbidden),
            "{forbidden} leaked: {}",
            r.body
        );
    }
}

#[tokio::test]
async fn providers_come_in_display_order_with_their_start_paths_and_only_when_enabled() {
    let m = multi_with(true, |c| {
        c.password.enabled = true;
    })
    .await;
    let issuer = support::fake_issuer::FakeIssuer::start().await;
    m.provider("acme", &issuer, true).await;
    let off = m.provider("zeta", &issuer, true).await;
    m.f.identity
        .set_auth_provider_enabled(&m.admin(), off, false, None)
        .await
        .unwrap();
    let body = json_of(&send(&m.router, get("/auth/options", None)).await);
    let slugs: Vec<&str> = body["providers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["slug"].as_str().unwrap())
        .collect();
    assert_eq!(slugs, ["google", "acme"], "{body}");
    let acme = &body["providers"][1];
    assert_eq!(acme["start_path"], "/auth/oidc/acme");
    assert!(
        acme.get("preset").is_none(),
        "no preset key for a custom provider: {acme}"
    );
    assert_eq!(body["password"], true);
}

#[tokio::test]
async fn signup_mode_and_the_emailed_path_follow_mail_and_password_exactly() {
    let (f, router) = password_env().await;
    f.identity
        .set_signup_notifier(Arc::new(Mailer(Mutex::default())));
    f.identity
        .set_signup_policy(
            &admin_cx(&f, MAYA, 60),
            UpdateSignupPolicy {
                mode: Some(SignupMode::Domain),
                domains: Some(vec!["mail.example".to_owned()]),
                domain_role: Some(Role::Member),
            },
            None,
        )
        .await
        .unwrap();
    let r = send(&router, get("/auth/options", None)).await;
    let body = json_of(&r);
    assert_eq!(body["signup"], "domain");
    assert_eq!(body["signup_email"], true, "mail and password are both on");
    assert_eq!(body["mail"], true);
    assert!(
        !r.body.contains("mail.example"),
        "no domain list: {}",
        r.body
    );
}

#[tokio::test]
async fn the_emailed_signup_needs_password_sign_in_even_with_mail() {
    // Mail on, password off, Google on: signup_email is false.
    let env = google_env("http://localhost:5173").await;
    env.f
        .identity
        .set_signup_notifier(Arc::new(Mailer(Mutex::default())));
    let body = json_of(&send(&env.router, get("/auth/options", None)).await);
    assert_eq!(body["signup_email"], false, "{body}");
    assert_eq!(body["mail"], true);
}

#[tokio::test]
async fn a_reset_notifier_alone_turns_mail_on() {
    let f = fixture_with(password_config(), vec![]).await;
    f.identity.seed_users(&seeds()).await.unwrap();
    f.identity.set_password_reset_notifier(Arc::new(Resetter));
    let body = json_of(&send(&f.identity.router(), get("/auth/options", None)).await);
    assert_eq!(body["mail"], true);
    assert_eq!(body["signup_email"], false);
}

#[tokio::test]
async fn the_instance_name_comes_from_the_installed_source() {
    let f = fixture().await;
    f.identity
        .set_instance_name_source(Arc::new(Named("Acme Labs")));
    let body = json_of(&send(&f.identity.router(), get("/auth/options", None)).await);
    assert_eq!(body["instance_name"], "Acme Labs");
}

#[tokio::test]
async fn passkey_is_true_only_when_the_method_is_on_and_the_origin_usable() {
    // Flag on, row present, https origin: on.
    let f = support::passkey::env().await;
    let router = f.identity.router();
    let body = json_of(&send(&router, get("/auth/options", None)).await);
    assert_eq!(body["passkey"], true, "{body}");

    // Flag on, no row: off.
    let f = fixture_with(support::passkey::enabled_config(), vec![]).await;
    let router = f.identity.router();
    let body = json_of(&send(&router, get("/auth/options", None)).await);
    assert_eq!(body["passkey"], false, "{body}");

    // Row present, flag off: off.
    let mut c = support::passkey::enabled_config();
    c.passkey.enabled = false;
    let f = fixture_with(c, vec![]).await;
    support::passkey::enable_method(&f).await;
    let router = f.identity.router();
    let body = json_of(&send(&router, get("/auth/options", None)).await);
    assert_eq!(body["passkey"], false, "{body}");

    // On, but the origin is an IP address: off.
    let mut c = wrapt_identity::IdentityConfig::new(url::Url::parse("https://192.0.2.7").unwrap());
    c.workspace_domains = vec!["wrapt.example".to_owned()];
    c.passkey.enabled = true;
    let f = fixture_with(c, vec![]).await;
    support::passkey::enable_method(&f).await;
    let router = f.identity.router();
    let body = json_of(&send(&router, get("/auth/options", None)).await);
    assert_eq!(body["passkey"], false, "{body}");
}

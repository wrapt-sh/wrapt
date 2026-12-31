//! The reconnect list of a moved server (OV4g plan D6, task 8, reviews M7 and M8): a move from a
//! source with sign-in providers, OAuth apps, webhooks and Calendar push to a default fresh
//! target, with the list built from the bundle's origin inventory, the post-move provider test
//! through the normal callback, and the runners' follow state.

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_config::Secret;
use wrapt_core::principal::Role;
use wrapt_core::time::Timestamp;
use wrapt_identity::NewAuthProvider;
use wrapt_identity::provider_check::{CheckStatus, ProviderCallback, ProviderCheck};
use wrapt_integrations_api::dto::{ConnectionId, OriginBinding, OriginBindingKind};
use wrapt_relocation::reconnect::DoneItem;
use wrapt_relocation_api::{InventoryBinding, InventorySignIn, OriginInventoryV1};

use wrapt_app::relocation::reconnect::{
    ComposeInput, MoveReconnectItem, ReconnectFix, ReconnectKind, ReconnectState, compose,
};

use crate::idp::{CLIENT_ID, CLIENT_SECRET, Idp};
use crate::mv::pg_bin;
use crate::rig::Rig;
use crate::support::{MAYA, TOM, body_json, body_text, send, session_cx};

const OLD: &str = "https://laptop.example:8080";
const NEW: &str = "https://wrapt.example";
const RECONNECT: &str = "/api/v1/admin/move/reconnect";

// ------------------------------------------------------------------ the composition

fn inventory() -> OriginInventoryV1 {
    OriginInventoryV1 {
        sign_in: vec![
            InventorySignIn {
                id: "0193f1c2-0000-7000-8000-0000000000a1".into(),
                kind: "oidc".into(),
                slug: "acme".into(),
                name: "Acme".into(),
                callback_path: "/auth/oidc/acme/callback".into(),
                configured: true,
                tested_at_new_origin: true,
            },
            InventorySignIn {
                id: "0193f1c2-0000-7000-8000-0000000000a2".into(),
                kind: "oidc".into(),
                slug: "beta".into(),
                name: "Beta".into(),
                callback_path: "/auth/oidc/beta/callback".into(),
                configured: true,
                tested_at_new_origin: false,
            },
            InventorySignIn {
                id: "0193f1c2-0000-7000-8000-0000000000a3".into(),
                kind: "oidc".into(),
                slug: "off".into(),
                name: "Switched off".into(),
                callback_path: "/auth/oidc/off/callback".into(),
                configured: false,
                tested_at_new_origin: false,
            },
        ],
        integrations: vec![
            binding(
                "google",
                "Google",
                "oauth_redirect",
                "/api/v1/integrations/oauth/callback",
            ),
            binding(
                "digitalocean",
                "DigitalOcean",
                "oauth_redirect",
                "/api/v1/integrations/oauth/callback",
            ),
            webhook("github", "GitHub", HOOK_A),
            webhook("stripe", "Stripe", HOOK_B),
            binding("google", "Google", "push", "/v1/google/{token}"),
        ],
    }
}

const HOOK_A: &str = "0193f1c2-0000-7000-8000-0000000000b1";
const HOOK_B: &str = "0193f1c2-0000-7000-8000-0000000000b2";

fn binding(provider: &str, name: &str, kind: &str, path: &str) -> InventoryBinding {
    InventoryBinding {
        provider: provider.into(),
        name: name.into(),
        kind: kind.into(),
        path: path.into(),
        connections: 1,
        configured: true,
        connection: None,
    }
}

fn webhook(provider: &str, name: &str, connection: &str) -> InventoryBinding {
    InventoryBinding {
        connection: Some(connection.into()),
        ..binding(
            provider,
            name,
            "webhook",
            &format!("/v1/{provider}/{{token}}"),
        )
    }
}

fn here_provider(slug: &str, id: u128) -> ProviderCallback {
    ProviderCallback {
        id: Uuid::from_u128(id),
        kind: wrapt_identity::ProviderKind::Oidc,
        slug: slug.into(),
        display_name: slug.into(),
        callback_path: format!("/auth/oidc/{slug}/callback"),
        enabled: true,
    }
}

fn here_binding(
    provider: &str,
    kind: OriginBindingKind,
    configured: bool,
    hook: Option<&str>,
) -> OriginBinding {
    OriginBinding {
        provider: provider.into(),
        name: provider.into(),
        kind,
        configured,
        connections: 1,
        connection: hook.map(|h| ConnectionId::from_uuid(h.parse().unwrap())),
        path: String::new(),
        webhook_path: hook.map(|h| format!("/v1/{provider}/token-{}", &h[h.len() - 2..])),
    }
}

fn items(
    providers: &[ProviderCallback],
    checks: &[ProviderCheck],
    bindings: &[OriginBinding],
    done: &[DoneItem],
) -> Vec<MoveReconnectItem> {
    compose(&ComposeInput {
        old_origin: OLD,
        new_origin: NEW,
        inventory: &inventory(),
        providers,
        checks,
        bindings,
        done,
    })
}

fn find<'a>(all: &'a [MoveReconnectItem], key: &str) -> &'a MoveReconnectItem {
    all.iter()
        .find(|i| i.key == key)
        .unwrap_or_else(|| panic!("{key} is not in {all:?}"))
}

#[test]
fn a_default_fresh_target_lists_every_registration_with_its_urls_kind_and_state() {
    // The fresh target restored the database providers and has no settings file.
    let providers = [here_provider("acme", 1), here_provider("beta", 2)];
    let bindings = [
        here_binding("fake", OriginBindingKind::OauthRedirect, false, None),
        here_binding("github", OriginBindingKind::Webhook, true, Some(HOOK_A)),
        here_binding("stripe", OriginBindingKind::Webhook, true, Some(HOOK_B)),
    ];
    let all = items(&providers, &[], &bindings, &[]);
    // The unconfigured sign-in provider held no address: it is not listed.
    assert_eq!(all.len(), 7, "{all:?}");

    let acme = find(&all, "sign_in:0193f1c2-0000-7000-8000-0000000000a1");
    assert_eq!(acme.kind, ReconnectKind::SignIn);
    assert_eq!(
        acme.old_url.as_deref(),
        Some("https://laptop.example:8080/auth/oidc/acme/callback")
    );
    assert_eq!(
        acme.new_url.as_deref(),
        Some("https://wrapt.example/auth/oidc/acme/callback")
    );
    assert_eq!(
        acme.state,
        ReconnectState::Done,
        "tested at the new address during the move"
    );
    let beta = find(&all, "sign_in:0193f1c2-0000-7000-8000-0000000000a2");
    assert_eq!(
        (beta.state, beta.fix),
        (ReconnectState::NeedsFix, ReconnectFix::Test)
    );

    for provider in ["google", "digitalocean"] {
        let app = find(&all, &format!("oauth:{provider}"));
        assert_eq!(app.kind, ReconnectKind::OauthApp);
        assert_eq!(app.state, ReconnectState::NotConfiguredHere);
        assert_eq!(app.fix, ReconnectFix::Settings);
        assert_eq!(
            app.new_url.as_deref(),
            Some("https://wrapt.example/api/v1/integrations/oauth/callback")
        );
        assert_eq!(
            app.old_url.as_deref(),
            Some("https://laptop.example:8080/api/v1/integrations/oauth/callback")
        );
    }
    for (key, path) in [
        (format!("webhook:{HOOK_A}"), "/v1/github/token-b1"),
        (format!("webhook:{HOOK_B}"), "/v1/stripe/token-b2"),
    ] {
        let hook = find(&all, &key);
        assert_eq!(
            (hook.kind, hook.state, hook.fix),
            (
                ReconnectKind::Webhook,
                ReconnectState::NeedsFix,
                ReconnectFix::MarkFixed
            )
        );
        assert_eq!(hook.webhook_path.as_deref(), Some(path));
    }
    let push = find(&all, "push:google");
    assert_eq!(
        (push.kind, push.state, push.fix),
        (
            ReconnectKind::Push,
            ReconnectState::NeedsFix,
            ReconnectFix::Settings
        )
    );
}

#[test]
fn a_webhook_is_listed_even_when_the_source_had_no_app_configured_for_the_provider() {
    let mut inventory = inventory();
    for b in &mut inventory.integrations {
        b.configured = b.kind != "webhook" && b.kind != "oauth_redirect";
    }
    let bindings = [here_binding(
        "github",
        OriginBindingKind::Webhook,
        false,
        Some(HOOK_A),
    )];
    let all = compose(&ComposeInput {
        old_origin: OLD,
        new_origin: NEW,
        inventory: &inventory,
        providers: &[],
        checks: &[],
        bindings: &bindings,
        done: &[],
    });
    assert!(
        all.iter().any(|i| i.key == format!("webhook:{HOOK_A}")),
        "{all:?}"
    );
    assert!(
        all.iter().all(|i| i.kind != ReconnectKind::OauthApp),
        "an unconfigured OAuth app held nothing"
    );
}

#[test]
fn calendar_push_is_automatic_only_with_a_push_address_here() {
    let with = [here_binding("google", OriginBindingKind::Push, true, None)];
    let without = [here_binding("google", OriginBindingKind::Push, false, None)];
    assert_eq!(
        find(&items(&[], &[], &with, &[]), "push:google").state,
        ReconnectState::Automatic
    );
    assert_eq!(
        find(&items(&[], &[], &without, &[]), "push:google").state,
        ReconnectState::NeedsFix
    );
}

#[test]
fn a_target_that_configures_the_oauth_app_asks_to_mark_it_fixed_and_an_item_only_here_is_not_listed()
 {
    let bindings = [
        here_binding("google", OriginBindingKind::OauthRedirect, true, None),
        // Configured here, never on the source: not an item.
        here_binding("zoom", OriginBindingKind::OauthRedirect, true, None),
    ];
    let all = items(&[], &[], &bindings, &[]);
    let google = find(&all, "oauth:google");
    assert_eq!(
        (google.state, google.fix),
        (ReconnectState::NeedsFix, ReconnectFix::MarkFixed)
    );
    assert!(all.iter().all(|i| i.provider != "zoom"));

    let done = [DoneItem {
        item: "oauth:google".into(),
        done_by: None,
        done_at: Timestamp::from_jiff(jiff::Timestamp::UNIX_EPOCH),
    }];
    assert_eq!(
        find(&items(&[], &[], &bindings, &done), "oauth:google").state,
        ReconnectState::Done
    );
}

#[test]
fn a_passed_check_marks_a_provider_done_and_a_failed_one_shows_its_reason() {
    let providers = [here_provider("beta", 2)];
    let at = Timestamp::from_jiff(jiff::Timestamp::UNIX_EPOCH);
    let check = |status, reason: Option<&str>| ProviderCheck {
        provider_id: Uuid::from_u128(2),
        origin: NEW.into(),
        status,
        reason: reason.map(str::to_owned),
        checked_at: at,
        checked_by: None,
    };
    let key = "sign_in:0193f1c2-0000-7000-8000-0000000000a2";
    let failed = items(
        &providers,
        &[check(CheckStatus::Failed, Some("The provider refused it."))],
        &[],
        &[],
    );
    let beta = find(&failed, key);
    assert_eq!(beta.state, ReconnectState::NeedsFix);
    assert_eq!(beta.detail.as_deref(), Some("The provider refused it."));
    let passed = items(&providers, &[check(CheckStatus::Passed, None)], &[], &[]);
    assert_eq!(find(&passed, key).state, ReconnectState::Done);
    assert_eq!(find(&passed, key).detail, None);
    // A check at another origin proves nothing.
    let other = ProviderCheck {
        origin: OLD.into(),
        ..check(CheckStatus::Passed, None)
    };
    assert_eq!(
        find(&items(&providers, &[other], &[], &[]), key).state,
        ReconnectState::NeedsFix
    );
}

// ------------------------------------------------------------------ the routes, no move

#[tokio::test]
async fn an_instance_that_never_received_a_move_answers_an_empty_list_and_a_member_is_refused() {
    let w = crate::fx::World::new().await;
    let res = send(&w.http, w.maya.req("GET", RECONNECT, None), None).await;
    assert_eq!(res.status(), StatusCode::OK);
    let body = body_json(res).await;
    assert_eq!(body["moved_from"], Value::Null, "{body}");
    assert_eq!(body["items"], json!([]));
    assert_eq!(body["runners"], json!([]));

    let tom = crate::fx::browser(&w.t, &w.http, TOM).await;
    for (method, path) in [
        ("GET", RECONNECT.to_owned()),
        ("POST", format!("{RECONNECT}/oauth:google:done")),
        ("POST", format!("{RECONNECT}/sign_in:x:test")),
    ] {
        let body = (method == "POST").then(|| json!({}));
        let res = send(&w.http, tom.req(method, &path, body), None).await;
        assert_eq!(res.status(), StatusCode::FORBIDDEN, "{method} {path}");
    }
}

// ------------------------------------------------------------------ a real move

const WEBHOOK_TOKEN_GITHUB: &str = "hooktoken-github-fictional-0001";
const WEBHOOK_TOKEN_STRIPE: &str = "hooktoken-stripe-fictional-0002";
const GOOGLE_ID: &str = "google-client-id-fictional.example";
const GOOGLE_SECRET: &str = "google-client-secret-fictional";
const DO_ID: &str = "do-client-id-fictional.example";
const DO_SECRET: &str = "do-client-secret-fictional";
const SIGN_IN_ID: &str = "google-signin-id-fictional.example";
const SIGN_IN_SECRET: &str = "google-signin-secret-fictional";

fn source_settings() -> Vec<(String, String)> {
    let key = crate::mv::seat_key(9);
    [
        ("WRAPT__IDENTITY__PROVIDER_SECRET_KEY", key.as_str()),
        ("WRAPT__INTEGRATIONS__LOCAL_MASTER_KEY", key.as_str()),
        ("WRAPT__IDENTITY__GOOGLE__CLIENT_ID", SIGN_IN_ID),
        ("WRAPT__IDENTITY__GOOGLE__CLIENT_SECRET", SIGN_IN_SECRET),
        ("WRAPT__INTEGRATIONS__GOOGLE__CLIENT_ID", GOOGLE_ID),
        ("WRAPT__INTEGRATIONS__GOOGLE__CLIENT_SECRET", GOOGLE_SECRET),
        (
            "WRAPT__INTEGRATIONS__GOOGLE__PUSH_BASE_URL",
            "https://push.wrapt.example",
        ),
        ("WRAPT__INTEGRATIONS__DIGITALOCEAN__CLIENT_ID", DO_ID),
        (
            "WRAPT__INTEGRATIONS__DIGITALOCEAN__CLIENT_SECRET",
            DO_SECRET,
        ),
    ]
    .iter()
    .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
    .collect()
}

/// An enabled OIDC provider of the registry on `idp`, with its client secret sealed.
async fn provider(w: &crate::fx::World, slug: &str, idp: &Idp) -> Uuid {
    let identity = &w.t.app.platform.identity;
    let cx = session_cx(&w.t, MAYA, Role::Admin, 60);
    let id = identity
        .create_auth_provider(
            &cx,
            NewAuthProvider::oidc(slug, &format!("Acme {slug}"), &idp.issuer, CLIENT_ID),
        )
        .await
        .unwrap()
        .id
        .unwrap();
    identity
        .set_auth_provider_secret(&cx, id, Secret::new(CLIENT_SECRET), None)
        .await
        .unwrap();
    identity
        .set_auth_provider_enabled(&cx, id, true, None)
        .await
        .unwrap();
    id
}

fn query_of(url: &str, name: &str) -> String {
    url::Url::parse(url)
        .unwrap()
        .query_pairs()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.into_owned())
        .unwrap()
}

async fn seed_connection(rig: &Rig, provider: &str, token: &str) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO integrations.connection
             (id, provider, scope_kind, external_account_id, display_name, status, webhook_token,
              created_by, created_at, updated_at)
         VALUES ($1, $2, 'org', $3, $4, 'active', $5, $6, now(), now())",
    )
    .bind(id)
    .bind(provider)
    .bind(format!("acct-{provider}"))
    .bind(format!("Fictional {provider}"))
    .bind(token)
    .bind(MAYA.as_uuid())
    .execute(rig.w.t.test.admin())
    .await
    .unwrap();
    id
}

async fn seed_runner(rig: &Rig, name: &str, state: &str, detail: Option<&str>) {
    sqlx::query(
        "INSERT INTO threads.runner_pairing
             (id, profile, method, state, public_key, fingerprint, hostname, kind, backend_identity,
              account_id, account_name, created_at, link_direction, link_state, link_detail)
         VALUES ($1, $2, 'code', 'confirmed', 'pk', 'fp', 'laptop.example', 'host', 'docker',
                 $3, $2, now(), 'wrapt_dials', $4, $5)",
    )
    .bind(Uuid::now_v7())
    .bind(name)
    .bind(Uuid::now_v7())
    .bind(state)
    .bind(detail)
    .execute(rig.w.t.test.admin())
    .await
    .unwrap();
}

#[tokio::test]
async fn a_moved_server_lists_what_holds_the_old_address_and_the_post_move_test_turns_a_provider_done()
 {
    let Some(bin) = pg_bin() else { return };
    let idp = Idp::start().await;
    let settings = source_settings();
    let borrowed: Vec<(&str, &str)> = settings
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    // The target is a default fresh server: none of the source's provider settings.
    let mut rig = Rig::with(&bin, &borrowed, &[]).await;
    let origin = rig.target_origin();

    // The source: two registry providers (one is tested at the new address during the move), a
    // GitHub App and a Stripe connection with webhooks, and four paired runners.
    let acme = provider(&rig.w, "acme", &idp).await;
    let beta = provider(&rig.w, "beta", &idp).await;
    let github = seed_connection(&rig, "github", WEBHOOK_TOKEN_GITHUB).await;
    let stripe = seed_connection(&rig, "stripe", WEBHOOK_TOKEN_STRIPE).await;
    seed_runner(&rig, "runner-up", "connected", None).await;
    seed_runner(&rig, "runner-wait", "waiting", Some("moved")).await;
    seed_runner(&rig, "runner-down", "unreachable", None).await;
    seed_runner(&rig, "runner-relay", "unreachable", Some("needs_relay")).await;
    seed_runner(&rig, "runner-home", "connected", None).await;
    sqlx::query(
        "UPDATE threads.runner_pairing SET home_reserved_at = now() WHERE profile = 'runner-home'",
    )
    .execute(rig.w.t.test.admin())
    .await
    .unwrap();

    rig.connect().await;
    let redirect = format!("{origin}/auth/oidc/acme/callback");
    idp.register(&redirect);
    let (status, start) = rig
        .post(&format!("/api/v1/admin/move/providers/{acme}:test"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{start}");
    let url = start["authorize_url"].as_str().unwrap();
    let code = idp.approve(url).unwrap();
    let request = Request::builder()
        .uri(format!(
            "/auth/move/provider-test/callback?code={code}&state={}",
            query_of(url, "state")
        ))
        .body(Body::empty())
        .unwrap();
    let res = send(&rig.w.http, request, None).await;
    assert_eq!(res.status(), StatusCode::OK, "{}", body_text(res).await);

    let (status, started) = rig.post("/api/v1/admin/move:start", None).await;
    assert_eq!(status, StatusCode::OK, "{started}");
    let ready = rig.until(&["ready", "failed"]).await;
    assert_eq!(ready["attempt"]["state"], "ready", "{ready}");

    // The bundle's manifest names every registration and carries no secret, client id or token.
    let manifest: String = sqlx::query_scalar("SELECT manifest::text FROM relocation.receive")
        .fetch_one(rig.dst.t.test.admin())
        .await
        .unwrap();
    for secret in [
        WEBHOOK_TOKEN_GITHUB,
        WEBHOOK_TOKEN_STRIPE,
        GOOGLE_ID,
        GOOGLE_SECRET,
        DO_ID,
        DO_SECRET,
        SIGN_IN_ID,
        SIGN_IN_SECRET,
        CLIENT_ID,
        CLIENT_SECRET,
    ] {
        assert!(!manifest.contains(secret), "the manifest holds {secret}");
    }
    let manifest: Value = serde_json::from_str(&manifest).unwrap();
    // Google, with its app and its push address, comes with the plugins that read it.
    let google = cfg!(feature = "bundled-plugins");
    assert_eq!(
        manifest["origin_inventory"]["integrations"]
            .as_array()
            .unwrap()
            .len(),
        if google { 5 } else { 3 },
        "{manifest}"
    );

    rig.switch(true).await;
    assert_eq!(rig.dst.receive().await.0, "committed");
    rig.dst.restart_after_move().await;
    for role in ["harness_fx_widgets", "harness_fx_gadgets"] {
        for statement in [
            format!("GRANT USAGE ON SCHEMA jobs TO {role}"),
            format!("GRANT SELECT, INSERT ON jobs.job TO {role}"),
            format!(
                "GRANT INSERT ON jobs.workflow_run, jobs.workflow_step, jobs.workflow_signal TO {role}"
            ),
        ] {
            sqlx::query(sqlx::AssertSqlSafe(statement))
                .execute(rig.dst.t.test.admin())
                .await
                .unwrap();
        }
    }
    let http = rig.dst.wire.0.lock().unwrap().clone();
    // Both sign in at the new server through the real route (sessions do not move).
    let maya = crate::fx::browser(&rig.dst.t, &http, MAYA).await;
    let tom = crate::fx::browser(&rig.dst.t, &http, TOM).await;
    let call = |who: &crate::fx::Browser, method: &'static str, path: String| {
        let http = http.clone();
        let request = who.req(method, &path, (method == "POST").then(|| json!({})));
        async move {
            let res = send(&http, request, None).await;
            let status = res.status();
            (status, body_json(res).await)
        }
    };

    // The list: every registration, old and new address, kind and state.
    let (status, list) = call(&maya, "GET", RECONNECT.to_owned()).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let old = rig
        .w
        .t
        .app
        .platform
        .identity
        .config()
        .public_origin
        .as_str()
        .trim_end_matches('/')
        .to_owned();
    assert_eq!(list["moved_from"], old.as_str(), "{list}");
    assert!(list["moved_at"].is_string(), "{list}");
    let items = list["items"].as_array().unwrap();
    let item = |key: &str| -> &Value {
        items
            .iter()
            .find(|i| i["key"] == key)
            .unwrap_or_else(|| panic!("{key} is not in {list}"))
    };
    let acme_key = format!("sign_in:{acme}");
    let beta_key = format!("sign_in:{beta}");
    assert_eq!(item(&acme_key)["state"], "done", "{list}");
    assert_eq!(item(&beta_key)["state"], "needs_fix");
    assert_eq!(item(&beta_key)["fix"], "test");
    assert_eq!(
        item(&beta_key)["new_url"],
        format!("{origin}/auth/oidc/beta/callback")
    );
    // Google sign-in is configured on the source only.
    let google_sign_in = items
        .iter()
        .find(|i| i["kind"] == "sign_in" && i["provider"] == "google")
        .unwrap_or_else(|| panic!("no Google sign-in in {list}"));
    assert_eq!(google_sign_in["state"], "not_configured_here");
    for provider in ["google", "digitalocean"] {
        if provider == "google" && !google {
            continue;
        }
        let app = item(&format!("oauth:{provider}"));
        assert_eq!(app["kind"], "oauth_app");
        assert_eq!(app["state"], "not_configured_here", "{app}");
        assert_eq!(app["fix"], "settings");
        assert_eq!(
            app["new_url"],
            format!("{origin}/api/v1/integrations/oauth/callback")
        );
    }
    let hook = item(&format!("webhook:{github}"));
    assert_eq!(
        (hook["kind"].as_str(), hook["state"].as_str()),
        (Some("webhook"), Some("needs_fix"))
    );
    assert_eq!(
        hook["webhook_path"],
        format!("/v1/github/{WEBHOOK_TOKEN_GITHUB}")
    );
    assert_eq!(
        item(&format!("webhook:{stripe}"))["webhook_path"],
        format!("/v1/stripe/{WEBHOOK_TOKEN_STRIPE}")
    );
    if google {
        assert_eq!(
            item("push:google")["state"],
            "needs_fix",
            "no push address on the new server"
        );
    }

    // Runners with their mapped state.
    let runner = |name: &str| {
        list["runners"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["name"] == name)
            .unwrap_or_else(|| panic!("{name} is not in {list}"))["state"]
            .clone()
    };
    assert_eq!(runner("runner-up"), "connected");
    assert_eq!(runner("runner-wait"), "waiting");
    assert_eq!(runner("runner-down"), "unreachable");
    assert_eq!(runner("runner-relay"), "needs_relay");

    // Only the pairing reserved as Wrapt's home is this machine.
    let this_machine = |name: &str| {
        list["runners"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["name"] == name)
            .unwrap_or_else(|| panic!("{name} is not in {list}"))["this_machine"]
            .clone()
    };
    for name in ["runner-up", "runner-wait", "runner-down", "runner-relay"] {
        assert_eq!(this_machine(name), false, "{name}");
    }
    assert_eq!(this_machine("runner-home"), true);

    // The post-move test of beta, first refused by the provider: nobody is signed in, the
    // refusal is shown.
    let sessions: i64 = sqlx::query_scalar("SELECT count(*) FROM identity.session")
        .fetch_one(rig.dst.t.test.admin())
        .await
        .unwrap();
    let (status, start) = call(&maya, "POST", format!("{RECONNECT}/{beta_key}:test")).await;
    assert_eq!(status, StatusCode::OK, "{start}");
    let url = start["authorize_url"].as_str().unwrap().to_owned();
    assert_eq!(
        query_of(&url, "redirect_uri"),
        format!("{origin}/auth/oidc/beta/callback")
    );
    let code = idp.approve(&url).unwrap();
    let callback = |code: &str, url: &str| {
        Request::builder()
            .uri(format!(
                "/auth/oidc/beta/callback?code={code}&state={}",
                query_of(url, "state")
            ))
            .body(Body::empty())
            .unwrap()
    };
    let res = send(&http, callback(&code, &url), None).await;
    assert_eq!(res.status(), StatusCode::SEE_OTHER);
    assert_eq!(res.headers()[header::LOCATION], "/settings/move");
    let (_, list) = call(&maya, "GET", RECONNECT.to_owned()).await;
    let beta_item = list["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["key"] == beta_key.as_str())
        .unwrap();
    assert_eq!(beta_item["state"], "needs_fix", "{list}");
    let detail = beta_item["detail"].as_str().unwrap();
    assert!(
        detail.contains(&format!("{origin}/auth/oidc/beta/callback")),
        "{detail}"
    );

    // The provider's console learns the address; the test passes and the item is done.
    idp.register(&format!("{origin}/auth/oidc/beta/callback"));
    let (status, start) = call(&maya, "POST", format!("{RECONNECT}/{beta_key}:test")).await;
    assert_eq!(status, StatusCode::OK, "{start}");
    let url = start["authorize_url"].as_str().unwrap().to_owned();
    let code = idp.approve(&url).unwrap();
    let res = send(&http, callback(&code, &url), None).await;
    assert_eq!(res.status(), StatusCode::SEE_OTHER);
    let (_, list) = call(&maya, "GET", RECONNECT.to_owned()).await;
    let beta_item = list["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["key"] == beta_key.as_str())
        .unwrap();
    assert_eq!(beta_item["state"], "done", "{list}");
    let after: i64 = sqlx::query_scalar("SELECT count(*) FROM identity.session")
        .fetch_one(rig.dst.t.test.admin())
        .await
        .unwrap();
    assert_eq!(after, sessions, "a check signs nobody in");
    let recorded: (String, String) =
        sqlx::query_as("SELECT status, origin FROM identity.provider_check WHERE provider_id = $1")
            .bind(beta)
            .fetch_one(rig.dst.t.test.admin())
            .await
            .unwrap();
    assert_eq!(recorded, ("passed".to_owned(), origin.clone()));

    // A webhook is marked fixed: it persists and is audited.
    let key = format!("webhook:{github}");
    let (status, done) = call(&maya, "POST", format!("{RECONNECT}/{key}:done")).await;
    assert_eq!(status, StatusCode::OK, "{done}");
    assert_eq!(done["state"], "done");
    let (_, list) = call(&maya, "GET", RECONNECT.to_owned()).await;
    let marked = list["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["key"] == key.as_str())
        .unwrap();
    assert_eq!(marked["state"], "done");
    let by: Option<Uuid> =
        sqlx::query_scalar("SELECT done_by FROM relocation.reconnect_done WHERE item = $1")
            .bind(&key)
            .fetch_one(rig.dst.t.test.admin())
            .await
            .unwrap();
    assert_eq!(by, Some(MAYA.as_uuid()));
    let audited: i64 =
        sqlx::query_scalar("SELECT count(*) FROM audit.entry WHERE action = 'move.reconnect_done'")
            .fetch_one(rig.dst.t.test.admin())
            .await
            .unwrap();
    assert_eq!(audited, 1);
    // An item that is not on the list is not marked.
    let (status, _) = call(&maya, "POST", format!("{RECONNECT}/webhook:nothing:done")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // A member is refused.
    for (method, path) in [
        ("GET", RECONNECT.to_owned()),
        ("POST", format!("{RECONNECT}/{key}:done")),
        ("POST", format!("{RECONNECT}/{beta_key}:test")),
    ] {
        let (status, body) = call(&tom, method, path.clone()).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}: {body}");
    }
}

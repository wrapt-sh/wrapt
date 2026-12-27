//! The DigitalOcean connector through the composed app and a fake DigitalOcean on loopback
//! (OV4d B2 and B3): the engine's rule that only an admin connects an organization account, the
//! whole consent, and the ownership checks of `Platform::cloud_servers()` over the stored
//! connections. Needs `WRAPT_TEST_DATABASE_URL`. DigitalOcean is never contacted: every URL
//! points at the fake.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use crate::support;

use support::integrations::{Api, borrowed, master_key};
use support::{MAYA, TOM, session_cx};
use url::Url;
use wrapt_core::Ctx;
use wrapt_core::principal::Role;
use wrapt_integrations::CallbackParams;
use wrapt_integrations_api::domain::{CallCtx, CloudError};
use wrapt_integrations_api::dto::{Connection, ScopeKind};
use wrapt_integrations_api::{IntegrationsError, OAuthStart};
use wrapt_integrations_digitalocean::fake::FakeDigitalOcean;

struct World {
    api: Api,
    fake: FakeDigitalOcean,
}

async fn world() -> World {
    let fake = FakeDigitalOcean::start().await;
    let settings: Vec<(String, String)> = [
        ("WRAPT__INTEGRATIONS__LOCAL_MASTER_KEY", master_key()),
        (
            "WRAPT__INTEGRATIONS__DIGITALOCEAN__CLIENT_ID",
            fake.client_id().to_owned(),
        ),
        (
            "WRAPT__INTEGRATIONS__DIGITALOCEAN__CLIENT_SECRET",
            fake.client_secret().to_owned(),
        ),
        (
            "WRAPT__INTEGRATIONS__DIGITALOCEAN__AUTH_URL",
            fake.auth_url().to_string(),
        ),
        (
            "WRAPT__INTEGRATIONS__DIGITALOCEAN__TOKEN_URL",
            fake.token_url().to_string(),
        ),
        (
            "WRAPT__INTEGRATIONS__DIGITALOCEAN__REVOKE_URL",
            fake.revoke_url().to_string(),
        ),
        (
            "WRAPT__INTEGRATIONS__DIGITALOCEAN__API_BASE_URL",
            fake.api_base_url().to_string(),
        ),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v))
    .collect();
    let api = Api::new(&borrowed(&settings)).await;
    World { api, fake }
}

fn admin(w: &World) -> Ctx {
    session_cx(&w.api.t, MAYA, Role::Admin, 0)
}

fn member(w: &World) -> Ctx {
    session_cx(&w.api.t, TOM, Role::Member, 0)
}

async fn start(w: &World, cx: &Ctx, scope: ScopeKind) -> Result<OAuthStart, IntegrationsError> {
    w.api
        .t
        .app
        .platform
        .integrations
        .oauth_start(cx, "digitalocean", scope, None)
        .await
}

/// Starts a consent, approves it at the fake and completes the callback.
async fn connect(w: &World, cx: &Ctx, scope: ScopeKind) -> Connection {
    let started = start(w, cx, scope).await.expect("started");
    let back = w
        .fake
        .approve_consent(&Url::parse(&started.authorize_url).unwrap());
    let query = |name: &str| {
        back.query_pairs()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.into_owned())
    };
    w.api
        .t
        .app
        .platform
        .integrations
        .oauth_complete(
            cx,
            CallbackParams {
                state: query("state"),
                code: query("code"),
                error: None,
            },
        )
        .await
        .expect("connected")
}

#[tokio::test]
async fn only_an_admin_connects_an_organization_account() {
    let w = world().await;
    assert_eq!(
        start(&w, &member(&w), ScopeKind::Org).await.unwrap_err(),
        IntegrationsError::Forbidden,
        "a member cannot start an org connection of DigitalOcean"
    );
    let started = start(&w, &admin(&w), ScopeKind::Org)
        .await
        .expect("an admin may");
    let url = Url::parse(&started.authorize_url).unwrap();
    assert_eq!(url.path(), "/v1/oauth/authorize");
    let q: Vec<_> = url.query_pairs().collect();
    assert!(q.iter().any(|(k, v)| k == "scope" && v == "read write"));
    assert!(
        q.iter()
            .any(|(k, v)| k == "code_challenge_method" && v == "S256")
    );
    start(&w, &member(&w), ScopeKind::User)
        .await
        .expect("a member may connect their own account");
}

#[tokio::test]
async fn the_consent_makes_a_labelled_connection_with_a_token_pair() {
    let w = world().await;
    let conn = connect(&w, &admin(&w), ScopeKind::Org).await;
    assert_eq!(conn.provider, "digitalocean");
    assert_eq!(conn.scope_kind, ScopeKind::Org);
    assert_eq!(conn.display_name, "Example Team (ops@example.com)");
    assert_eq!(conn.external_account_id, w.fake.team_uuid());
    let stored: Vec<(String, bool)> =
        sqlx::query_as("SELECT kind, active FROM integrations.credential WHERE connection_id = $1")
            .bind(conn.id.as_uuid())
            .fetch_all(w.api.t.test.admin())
            .await
            .unwrap();
    for kind in ["oauth", "oauth_refresh"] {
        assert!(
            stored.iter().any(|(k, active)| k == kind && *active),
            "an active {kind} credential is stored: {stored:?}"
        );
    }
}

#[tokio::test]
async fn cloud_servers_see_only_what_the_caller_may_use() {
    let w = world().await;
    let cloud = w.api.t.app.platform.cloud_servers();
    let org = connect(&w, &admin(&w), ScopeKind::Org).await;
    let tom_own = connect(&w, &member(&w), ScopeKind::User).await;

    // Maya (an admin) is offered the company's account, not Tom's own.
    let maya_sees = cloud
        .usable(&CallCtx::Person(MAYA), "digitalocean")
        .await
        .unwrap();
    assert_eq!(maya_sees.len(), 1);
    assert_eq!(maya_sees[0].id, org.id);
    assert_eq!(maya_sees[0].label, "Example Team (ops@example.com)");
    // Tom is offered the company's account and his own.
    let tom_sees = cloud
        .usable(&CallCtx::Person(TOM), "digitalocean")
        .await
        .unwrap();
    let ids: Vec<_> = tom_sees.iter().map(|c| c.id).collect();
    assert!(ids.contains(&org.id) && ids.contains(&tom_own.id));

    // An admin cannot use another person's own account, and neither can the system without a
    // server row naming it.
    assert_eq!(
        cloud.may_use(&CallCtx::Person(MAYA), tom_own.id).await,
        Err(CloudError::NotYours)
    );
    assert_eq!(
        cloud
            .may_use(&CallCtx::System { connection: org.id }, tom_own.id)
            .await,
        Err(CloudError::NotYours)
    );
    cloud
        .may_use(
            &CallCtx::System {
                connection: tom_own.id,
            },
            tom_own.id,
        )
        .await
        .expect("a server row names it");
    // A real call through the stored token works.
    let choices = cloud
        .choices(&CallCtx::Person(TOM), tom_own.id)
        .await
        .expect("choices");
    assert!(!choices.sizes.is_empty());
}

#[tokio::test]
async fn without_an_app_the_provider_is_listed_unconfigured_and_cloud_servers_offer_nothing() {
    let key = master_key();
    let api = Api::new(&[("WRAPT__INTEGRATIONS__LOCAL_MASTER_KEY", key.as_str())]).await;
    let platform = &api.t.app.platform;
    assert!(platform.cloud_servers().providers().is_empty());
    assert_eq!(
        platform
            .cloud_servers()
            .usable(&CallCtx::Person(MAYA), "digitalocean")
            .await
            .unwrap_err(),
        CloudError::Unconfigured
    );
    assert!(!platform.integrations.provider_configured("digitalocean"));
    let cx = session_cx(&api.t, MAYA, Role::Admin, 0);
    let refused = platform
        .integrations
        .oauth_start(&cx, "digitalocean", ScopeKind::Org, None)
        .await
        .unwrap_err();
    assert_eq!(refused, IntegrationsError::ProviderNotConfigured);
}

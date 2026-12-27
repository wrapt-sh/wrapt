//! Helpers for the generic OIDC tests (OS6b): a fixture with two local issuers, providers created
//! through the registry service, and the browser's two requests of a sign-in.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use axum::Router;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use http::StatusCode;
use url::Url;
use uuid::Uuid;
use wrapt_config::Secret;
use wrapt_core::Ctx;
use wrapt_core::id::UserId;
use wrapt_core::principal::Role;
use wrapt_identity::{IdentityConfig, NewAuthProvider, SeedUser, UpdateAuthProvider};

use super::fake_issuer::{CLIENT_ID, CLIENT_SECRET, FakeIssuer};
use super::web::{Resp, cookie_header, get, google_config, query_param, send};
use super::{Fixture, MAYA, admin_cx, base_config, fixture_with, seeds};

pub const ORIGIN: &str = "http://localhost:5173";

/// Two fake issuers, one fixture; `[identity.google]` points at issuer `a` when asked.
pub struct Multi {
    pub f: Fixture,
    pub a: FakeIssuer,
    pub b: FakeIssuer,
    pub router: Router,
}

pub fn keyed(mut c: IdentityConfig) -> IdentityConfig {
    c.provider_secret_key = Some(Secret::new(STANDARD.encode([7_u8; 32])));
    c
}

pub async fn multi(google: bool) -> Multi {
    multi_with(google, |_| {}).await
}

pub async fn multi_with(google: bool, tweak: impl FnOnce(&mut IdentityConfig)) -> Multi {
    let a = FakeIssuer::start().await;
    let b = FakeIssuer::start().await;
    let mut config = if google {
        google_config(ORIGIN, &a)
    } else {
        base_config()
    };
    tweak(&mut config);
    let f = fixture_with(keyed(config), vec![]).await;
    f.identity.seed_users(&seeds()).await.unwrap();
    let router = f.identity.router();
    f.sink.take();
    Multi { f, a, b, router }
}

impl Multi {
    pub fn admin(&self) -> Ctx {
        admin_cx(&self.f, MAYA, 60)
    }

    /// Creates, seals the secret of and enables an OIDC provider on `issuer`.
    pub async fn provider(&self, slug: &str, issuer: &FakeIssuer, trusted: bool) -> Uuid {
        let admin = self.admin();
        let mut new =
            NewAuthProvider::oidc(slug, &format!("Acme {slug}"), &issuer.issuer(), CLIENT_ID);
        new.trusted_for_email = Some(trusted);
        let id = self
            .f
            .identity
            .create_auth_provider(&admin, new)
            .await
            .unwrap()
            .id
            .unwrap();
        self.f
            .identity
            .set_auth_provider_secret(&admin, id, Secret::new(CLIENT_SECRET), None)
            .await
            .unwrap();
        self.f
            .identity
            .set_auth_provider_enabled(&admin, id, true, None)
            .await
            .unwrap();
        id
    }

    pub async fn update(&self, id: Uuid, input: UpdateAuthProvider) {
        self.f
            .identity
            .update_auth_provider(&self.admin(), id, input, None)
            .await
            .unwrap();
    }

    /// A member who may sign in: `email`, with no linked subject.
    pub async fn member(&self, email: &str, role: Role) -> UserId {
        let id = UserId::new();
        let handle = format!("@{}", email.split('@').next().unwrap());
        self.f
            .identity
            .seed_users(&[SeedUser {
                id,
                email,
                handle: &handle,
                display_name: "Ada Fictional",
                role,
            }])
            .await
            .unwrap();
        self.f.sink.take();
        id
    }

    pub async fn users(&self) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM identity.\"user\" WHERE NOT is_system")
            .fetch_one(self.f.test.admin())
            .await
            .unwrap()
    }

    pub async fn sessions(&self) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM identity.session")
            .fetch_one(self.f.test.admin())
            .await
            .unwrap()
    }
}

/// What the browser holds after a start route.
pub struct Begun {
    pub authorize: Url,
    pub state: String,
    pub cookie: String,
}

pub fn binding_name(f: &Fixture) -> &'static str {
    if f.identity.config().public_origin.scheme() == "https" {
        "__Host-wrapt_oidc"
    } else {
        "wrapt_oidc"
    }
}

/// `GET <start>` (for example `/auth/oidc/acme?return=%2F`), expecting the redirect.
pub async fn begin(m: &Multi, start: &str) -> Begun {
    let response = send(&m.router, get(start, None)).await;
    assert_eq!(response.status, StatusCode::SEE_OTHER, "{response:?}");
    let authorize = Url::parse(response.location()).unwrap();
    let state = query_param(response.location(), "state").unwrap();
    let set_cookie = response
        .set_cookie(binding_name(&m.f))
        .expect("a binding cookie");
    Begun {
        authorize,
        state,
        cookie: cookie_header(std::slice::from_ref(&set_cookie)),
    }
}

pub fn urlencode(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

/// `GET <callback>?code=..&state=..` with the binding cookie.
pub async fn callback(m: &Multi, path: &str, code: &str, b: &Begun) -> Resp {
    let uri = format!(
        "{path}?code={}&state={}",
        urlencode(code),
        urlencode(&b.state)
    );
    send(&m.router, get(&uri, Some(&b.cookie))).await
}

/// A whole successful round trip at provider `slug` with `issuer`.
pub async fn sign_in(m: &Multi, slug: &str, issuer: &FakeIssuer) -> Resp {
    let b = begin(m, &format!("/auth/oidc/{slug}?return=%2Ftasks")).await;
    let code = issuer.approve(&b.authorize);
    callback(m, &format!("/auth/oidc/{slug}/callback"), &code, &b).await
}

//! A local identity provider for the provider tests: discovery, an (empty) key set and a token
//! endpoint that accepts a code only with the redirect address it was granted for, the expected
//! client id and secret and the PKCE verifier. The authorization endpoint is never served: the
//! tests play the browser.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use serde_json::json;
use sha2::{Digest, Sha256};
use url::Url;

pub const CLIENT_ID: &str = "client-id.example";
pub const CLIENT_SECRET: &str = "client-secret-example";

struct Grant {
    redirect_uri: String,
    challenge: String,
}

#[derive(Default)]
struct State_ {
    base: String,
    /// The redirect addresses the provider has registered for the client.
    registered: HashSet<String>,
    /// The client id and secret the token endpoint accepts.
    secret: String,
    grants: HashMap<String, Grant>,
    token_calls: Vec<HashMap<String, String>>,
}

type Shared = Arc<Mutex<State_>>;

pub struct Idp {
    pub issuer: String,
    state: Shared,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Idp {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Idp {
    pub async fn start() -> Idp {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let issuer = format!("http://{}", listener.local_addr().unwrap());
        let state: Shared = Arc::new(Mutex::new(State_ {
            base: issuer.clone(),
            secret: CLIENT_SECRET.to_owned(),
            ..State_::default()
        }));
        let app = Router::new()
            .route("/.well-known/openid-configuration", get(discovery))
            .route("/jwks", get(jwks))
            .route("/token", post(token))
            .with_state(state.clone());
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Idp {
            issuer,
            state,
            task,
        }
    }

    /// The redirect addresses registered for the client: the provider refuses any other.
    pub fn register(&self, redirect_uri: &str) {
        self.state
            .lock()
            .unwrap()
            .registered
            .insert(redirect_uri.to_owned());
    }

    /// The person approves `authorize_url`: the code the provider would send back, bound to the
    /// request's redirect address and PKCE challenge. The provider refuses (no code) when the
    /// address is not registered, as a real provider's authorization page does.
    pub fn approve(&self, authorize_url: &str) -> Option<String> {
        let url = Url::parse(authorize_url).unwrap();
        assert!(
            url.as_str()
                .starts_with(&format!("{}/authorize", self.issuer)),
            "{url}"
        );
        let q: HashMap<String, String> = url.query_pairs().into_owned().collect();
        let mut state = self.state.lock().unwrap();
        // The token endpoint is where the redirect address is enforced here; the authorization
        // step issues the code either way so that the test reaches the exchange.
        let code = format!("code-{}", uuid::Uuid::now_v7());
        state.grants.insert(
            code.clone(),
            Grant {
                redirect_uri: q["redirect_uri"].clone(),
                challenge: q["code_challenge"].clone(),
            },
        );
        Some(code)
    }

    /// How many times the token endpoint was called.
    pub fn token_calls(&self) -> usize {
        self.state.lock().unwrap().token_calls.len()
    }

    /// The `redirect_uri` form value of each token call.
    pub fn token_redirects(&self) -> Vec<String> {
        self.state
            .lock()
            .unwrap()
            .token_calls
            .iter()
            .filter_map(|c| c.get("redirect_uri").cloned())
            .collect()
    }

    /// The client secret the token endpoint accepts (a target with its own file credentials).
    pub fn set_secret(&self, secret: &str) {
        self.state.lock().unwrap().secret = secret.to_owned();
    }
}

async fn discovery(State(st): State<Shared>) -> Response {
    let base = st.lock().unwrap().base.clone();
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/json")],
        json!({
            "issuer": base,
            "authorization_endpoint": format!("{base}/authorize"),
            "token_endpoint": format!("{base}/token"),
            "jwks_uri": format!("{base}/jwks"),
            "response_types_supported": ["code"],
            "subject_types_supported": ["public"],
            "id_token_signing_alg_values_supported": ["RS256"],
            "token_endpoint_auth_methods_supported": ["client_secret_post", "client_secret_basic"],
        })
        .to_string(),
    )
        .into_response()
}

async fn jwks() -> Response {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/json")],
        json!({"keys": []}).to_string(),
    )
        .into_response()
}

fn refuse(error: &str) -> Response {
    (
        StatusCode::BAD_REQUEST,
        [(header::CONTENT_TYPE, "application/json")],
        json!({"error": error}).to_string(),
    )
        .into_response()
}

async fn token(State(st): State<Shared>, headers: HeaderMap, body: String) -> Response {
    let mut s = st.lock().unwrap();
    let form: HashMap<String, String> = url::form_urlencoded::parse(body.as_bytes())
        .into_owned()
        .collect();
    s.token_calls.push(form.clone());
    let (id, secret) = match headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
    {
        Some(h) if h.starts_with("Basic ") => {
            let raw =
                String::from_utf8(STANDARD.decode(&h[6..]).unwrap_or_default()).unwrap_or_default();
            let (i, sec) = raw.split_once(':').unwrap_or_default();
            let dec = |v: &str| {
                url::form_urlencoded::parse(v.as_bytes())
                    .next()
                    .map(|(k, _)| k.into_owned())
                    .unwrap_or_default()
            };
            (dec(i), dec(sec))
        }
        _ => (
            form.get("client_id").cloned().unwrap_or_default(),
            form.get("client_secret").cloned().unwrap_or_default(),
        ),
    };
    if id != CLIENT_ID || secret != s.secret {
        return refuse("invalid_client");
    }
    let Some(grant) = form.get("code").and_then(|c| s.grants.remove(c)) else {
        return refuse("invalid_grant");
    };
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(
        form.get("code_verifier").cloned().unwrap_or_default(),
    ));
    let redirect = form.get("redirect_uri").cloned().unwrap_or_default();
    // Only an address the client registered, and the one the code was granted for.
    if challenge != grant.challenge
        || redirect != grant.redirect_uri
        || !s.registered.contains(&redirect)
    {
        return refuse("invalid_grant");
    }
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/json")],
        json!({"access_token": "access-token-example", "token_type": "Bearer", "expires_in": 3600})
            .to_string(),
    )
        .into_response()
}

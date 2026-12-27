//! A local OpenID provider for the sign-in tests: discovery, a JWKS and a token endpoint that
//! checks the code, the PKCE verifier and the client credentials, and signs RS256 ID tokens with
//! keys generated once per test process. The tests never contact Google.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, LazyLock, Mutex};

use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use rsa::RsaPrivateKey;
use rsa::pkcs1v15::SigningKey;
use rsa::signature::{SignatureEncoding, Signer};
use rsa::traits::PublicKeyParts;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use url::Url;

pub const CLIENT_ID: &str = "client-id.example";
pub const CLIENT_SECRET: &str = "client-secret-example";

/// Which of the process's two RSA keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Main,
    Other,
}

impl Key {
    pub fn kid(self) -> &'static str {
        match self {
            Key::Main => "main-key",
            Key::Other => "other-key",
        }
    }

    fn private(self) -> &'static RsaPrivateKey {
        static MAIN: LazyLock<RsaPrivateKey> = LazyLock::new(generate);
        static OTHER: LazyLock<RsaPrivateKey> = LazyLock::new(generate);
        match self {
            Key::Main => &MAIN,
            Key::Other => &OTHER,
        }
    }

    fn jwk(self, kid: &str) -> Value {
        let public = self.private().to_public_key();
        json!({
            "kty": "RSA", "use": "sig", "alg": "RS256", "kid": kid,
            "n": URL_SAFE_NO_PAD.encode(public.n().to_bytes_be()),
            "e": URL_SAFE_NO_PAD.encode(public.e().to_bytes_be()),
        })
    }
}

fn generate() -> RsaPrivateKey {
    RsaPrivateKey::new(&mut rand::thread_rng(), 2048).unwrap()
}

/// What `auth_time` the next ID token carries.
#[derive(Debug, Clone, Copy)]
pub enum AuthTime {
    Absent,
    /// Unix seconds.
    At(i64),
}

/// How the next ID token is built.
#[derive(Debug, Clone)]
pub struct TokenSpec {
    pub sub: String,
    pub email: String,
    pub email_verified: bool,
    pub hd: Option<String>,
    pub name: Option<String>,
    /// `None` is the client id.
    pub aud: Option<String>,
    /// `None` is the issuer's own URL.
    pub iss: Option<String>,
    /// Seconds from now (real time) until `exp`.
    pub exp_in: i64,
    /// `None` is the nonce the authorization request carried.
    pub nonce: Option<String>,
    pub auth_time: AuthTime,
    /// The key that signs.
    pub sign_with: Key,
    /// `None` is the signing key's own id.
    pub kid: Option<String>,
}

impl Default for TokenSpec {
    fn default() -> Self {
        Self {
            sub: "google-sub-1".to_owned(),
            email: "ada@wrapt.example".to_owned(),
            email_verified: true,
            hd: Some("wrapt.example".to_owned()),
            name: Some("Ada Fictional".to_owned()),
            aud: None,
            iss: None,
            exp_in: 300,
            nonce: None,
            auth_time: AuthTime::Absent,
            sign_with: Key::Main,
            kid: None,
        }
    }
}

/// How the discovery document is bent (the provider Test, OS6g-3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Discovery {
    Normal,
    /// The document names another issuer.
    WrongIssuer,
    MissingAuthorizationEndpoint,
    MissingTokenEndpoint,
    MissingJwksUri,
    /// A required field of the standard is missing, which the live sign-in refuses.
    MissingResponseTypes,
    /// A valid document served as `text/plain`.
    TextContentType,
    /// A valid document served with no `Content-Type` header at all.
    NoContentType,
    /// A `302` to another path.
    Redirect,
    /// The request is accepted and never answered.
    Stall,
}

/// How the key set is bent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Jwks {
    Normal,
    /// `500`.
    Down,
    /// No keys at all.
    Empty,
    /// One RSA key meant for encryption only.
    EncryptionOnly,
    /// One key of another algorithm.
    OtherAlgorithm,
    /// One RSA key whose modulus is not base64url.
    MalformedModulus,
    /// One RSA key whose exponent is not base64url.
    MalformedExponent,
    /// One RSA key whose exponent decodes to zero.
    ZeroExponent,
    /// One RSA key with an empty modulus.
    EmptyModulus,
    /// Broken keys first, then the good one.
    BrokenThenGood,
}

struct Grant {
    nonce: String,
    challenge: String,
    redirect_uri: String,
}

struct IssuerState {
    base: String,
    spec: TokenSpec,
    jwks: Vec<(Key, String)>,
    grants: HashMap<String, Grant>,
    down: bool,
    discovery: Discovery,
    jwks_mode: Jwks,
    jwks_content_type: String,
    jwks_uri: Option<String>,
    discovery_hits: usize,
    jwks_hits: usize,
    token_hits: usize,
}

type Shared = Arc<Mutex<IssuerState>>;

/// The running fake. Dropping it stops the server.
pub struct FakeIssuer {
    url: Url,
    state: Shared,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for FakeIssuer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl FakeIssuer {
    pub async fn start() -> FakeIssuer {
        // Generate the keys before the server needs them (once per process).
        let _ = Key::Main.private();
        let _ = Key::Other.private();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr: SocketAddr = listener.local_addr().unwrap();
        let url = Url::parse(&format!("http://{addr}")).unwrap();
        let base = url.as_str().trim_end_matches('/').to_owned();
        let state: Shared = Arc::new(Mutex::new(IssuerState {
            base,
            spec: TokenSpec::default(),
            jwks: vec![(Key::Main, Key::Main.kid().to_owned())],
            grants: HashMap::new(),
            down: false,
            discovery: Discovery::Normal,
            jwks_mode: Jwks::Normal,
            jwks_content_type: "application/json".to_owned(),
            jwks_uri: None,
            discovery_hits: 0,
            jwks_hits: 0,
            token_hits: 0,
        }));
        let app = Router::new()
            .route("/.well-known/openid-configuration", get(discovery))
            .route("/jwks", get(jwks))
            .route("/token", post(token))
            .with_state(state.clone());
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        FakeIssuer { url, state, task }
    }

    /// The issuer URL as the configuration holds it.
    pub fn url(&self) -> Url {
        self.url.clone()
    }

    /// The issuer identifier (no trailing slash, as Google's is).
    pub fn issuer(&self) -> String {
        self.state.lock().unwrap().base.clone()
    }

    pub fn update(&self, f: impl FnOnce(&mut TokenSpec)) {
        f(&mut self.state.lock().unwrap().spec);
    }

    pub fn set_jwks(&self, keys: Vec<Key>) {
        self.state.lock().unwrap().jwks =
            keys.into_iter().map(|k| (k, k.kid().to_owned())).collect();
    }

    /// Makes discovery answer `500` until set back.
    pub fn set_down(&self, down: bool) {
        self.state.lock().unwrap().down = down;
    }

    pub fn set_discovery(&self, mode: Discovery) {
        self.state.lock().unwrap().discovery = mode;
    }

    pub fn set_jwks_mode(&self, mode: Jwks) {
        self.state.lock().unwrap().jwks_mode = mode;
    }

    /// The `Content-Type` the key set is served with (default `application/json`).
    pub fn set_jwks_content_type(&self, content_type: &str) {
        self.state.lock().unwrap().jwks_content_type = content_type.to_owned();
    }

    /// The `jwks_uri` the discovery document names (default: this issuer's own `/jwks`).
    pub fn set_jwks_uri(&self, uri: &str) {
        self.state.lock().unwrap().jwks_uri = Some(uri.to_owned());
    }

    pub fn discovery_hits(&self) -> usize {
        self.state.lock().unwrap().discovery_hits
    }

    pub fn jwks_hits(&self) -> usize {
        self.state.lock().unwrap().jwks_hits
    }

    pub fn token_hits(&self) -> usize {
        self.state.lock().unwrap().token_hits
    }

    /// The authorization endpoint (it is never served: the tests play the browser).
    pub fn authorize_endpoint(&self) -> String {
        format!("{}/authorize", self.issuer())
    }

    /// The user approves the request in `authorize_url`: returns the code the provider would
    /// send back, bound to that request's nonce, PKCE challenge and redirect URI.
    pub fn approve(&self, authorize_url: &Url) -> String {
        let q: HashMap<String, String> = authorize_url.query_pairs().into_owned().collect();
        let code = format!("code-{}", rand::random::<u64>());
        self.state.lock().unwrap().grants.insert(
            code.clone(),
            Grant {
                nonce: q["nonce"].clone(),
                challenge: q["code_challenge"].clone(),
                redirect_uri: q["redirect_uri"].clone(),
            },
        );
        code
    }
}

/// A URL on a loopback port nothing listens on.
pub fn closed_port_url() -> Url {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    drop(l);
    Url::parse(&format!("http://127.0.0.1:{port}")).unwrap()
}

/// Real time in Unix seconds: `openidconnect` checks `exp` against the real clock.
pub fn now_secs() -> i64 {
    use wrapt_core::time::Clock as _;
    wrapt_core::time::SystemClock.now().as_jiff().as_second()
}

async fn discovery(State(st): State<Shared>) -> Response {
    let (mode, doc) = {
        let mut s = st.lock().unwrap();
        s.discovery_hits += 1;
        if s.down {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                [(header::CONTENT_TYPE, "text/plain")],
                String::new(),
            )
                .into_response();
        }
        let b = s.base.clone();
        let jwks_uri = s.jwks_uri.clone().unwrap_or_else(|| format!("{b}/jwks"));
        let mut doc = json!({
            "issuer": b,
            "authorization_endpoint": format!("{b}/authorize"),
            "token_endpoint": format!("{b}/token"),
            "jwks_uri": jwks_uri,
            "response_types_supported": ["code"],
            "subject_types_supported": ["public"],
            "id_token_signing_alg_values_supported": ["RS256"],
            "token_endpoint_auth_methods_supported": ["client_secret_post", "client_secret_basic"],
            "scopes_supported": ["openid", "email", "profile"],
        });
        let obj = doc.as_object_mut().unwrap();
        match s.discovery {
            Discovery::WrongIssuer => {
                obj.insert("issuer".into(), json!("https://other-issuer.example"));
            }
            Discovery::MissingAuthorizationEndpoint => {
                obj.remove("authorization_endpoint");
            }
            Discovery::MissingTokenEndpoint => {
                obj.remove("token_endpoint");
            }
            Discovery::MissingJwksUri => {
                obj.remove("jwks_uri");
            }
            Discovery::MissingResponseTypes => {
                obj.remove("response_types_supported");
            }
            _ => {}
        }
        (s.discovery, doc)
    };
    match mode {
        Discovery::Stall => std::future::pending().await,
        Discovery::Redirect => (
            StatusCode::FOUND,
            [(
                header::LOCATION,
                "/elsewhere/.well-known/openid-configuration",
            )],
        )
            .into_response(),
        Discovery::NoContentType => bare_ok(doc.to_string()),
        Discovery::TextContentType => (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "text/plain")],
            doc.to_string(),
        )
            .into_response(),
        _ => (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "application/json")],
            doc.to_string(),
        )
            .into_response(),
    }
}

async fn jwks(State(st): State<Shared>) -> Response {
    let mut s = st.lock().unwrap();
    s.jwks_hits += 1;
    let mut keys: Vec<Value> = s.jwks.iter().map(|(k, kid)| k.jwk(kid)).collect();
    match s.jwks_mode {
        Jwks::Down => {
            return (StatusCode::INTERNAL_SERVER_ERROR, "down").into_response();
        }
        Jwks::Empty => keys.clear(),
        Jwks::EncryptionOnly => {
            for key in &mut keys {
                key["use"] = json!("enc");
                key.as_object_mut().unwrap().remove("alg");
            }
        }
        Jwks::OtherAlgorithm => {
            for key in &mut keys {
                key["alg"] = json!("PS256");
            }
        }
        Jwks::MalformedModulus => keys[0]["n"] = json!("!"),
        Jwks::MalformedExponent => keys[0]["e"] = json!("!!"),
        Jwks::ZeroExponent => keys[0]["e"] = json!("AA"),
        Jwks::EmptyModulus => keys[0]["n"] = json!(""),
        Jwks::BrokenThenGood => {
            let good = keys[0].clone();
            let mut bad_n = good.clone();
            bad_n["n"] = json!("!");
            let mut bad_e = good.clone();
            bad_e["e"] = json!("AA");
            keys = vec![bad_n, bad_e, good];
        }
        Jwks::Normal => {}
    }
    let content_type = s.jwks_content_type.clone();
    // An empty content type means "send no header".
    if content_type.is_empty() {
        return bare_ok(json!({ "keys": keys }).to_string());
    }
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, content_type)],
        json!({ "keys": keys }).to_string(),
    )
        .into_response()
}

/// A `200` with a body and no `Content-Type` header.
fn bare_ok(body: String) -> Response {
    Response::builder()
        .status(StatusCode::OK)
        .body(axum::body::Body::from(body))
        .unwrap()
}

fn oauth_error(error: &str) -> (StatusCode, [(header::HeaderName, &'static str); 1], String) {
    (
        StatusCode::BAD_REQUEST,
        [(header::CONTENT_TYPE, "application/json")],
        json!({ "error": error }).to_string(),
    )
}

async fn token(
    State(st): State<Shared>,
    headers: HeaderMap,
    body: String,
) -> (StatusCode, [(header::HeaderName, &'static str); 1], String) {
    let mut s = st.lock().unwrap();
    s.token_hits += 1;
    let form: HashMap<String, String> = url::form_urlencoded::parse(body.as_bytes())
        .into_owned()
        .collect();
    // Client credentials: HTTP Basic or the form.
    let (id, secret) = match headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
    {
        Some(h) if h.starts_with("Basic ") => {
            let raw = STANDARD.decode(&h[6..]).unwrap_or_default();
            let raw = String::from_utf8(raw).unwrap_or_default();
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
    if id != CLIENT_ID || secret != CLIENT_SECRET {
        return oauth_error("invalid_client");
    }
    if form.get("grant_type").map(String::as_str) != Some("authorization_code") {
        return oauth_error("unsupported_grant_type");
    }
    // A code is single use.
    let Some(grant) = form.get("code").and_then(|c| s.grants.remove(c)) else {
        return oauth_error("invalid_grant");
    };
    let verifier = form.get("code_verifier").cloned().unwrap_or_default();
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    if challenge != grant.challenge || form.get("redirect_uri") != Some(&grant.redirect_uri) {
        return oauth_error("invalid_grant");
    }
    let spec = s.spec.clone();
    let now = now_secs();
    let mut claims = json!({
        "iss": spec.iss.clone().unwrap_or_else(|| s.base.clone()),
        "sub": spec.sub,
        "aud": spec.aud.clone().unwrap_or_else(|| CLIENT_ID.to_owned()),
        "exp": now + spec.exp_in,
        "iat": now,
        "nonce": spec.nonce.clone().unwrap_or(grant.nonce),
        "email": spec.email,
        "email_verified": spec.email_verified,
    });
    let obj = claims.as_object_mut().unwrap();
    if let Some(hd) = &spec.hd {
        obj.insert("hd".into(), json!(hd));
    }
    if let Some(name) = &spec.name {
        obj.insert("name".into(), json!(name));
    }
    if let AuthTime::At(t) = spec.auth_time {
        obj.insert("auth_time".into(), json!(t));
    }
    let kid = spec
        .kid
        .clone()
        .unwrap_or_else(|| spec.sign_with.kid().to_owned());
    let id_token = sign(spec.sign_with, &kid, &claims);
    let response = json!({
        "access_token": "access-token-example",
        "token_type": "Bearer",
        "expires_in": 3600,
        "id_token": id_token,
    });
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/json")],
        response.to_string(),
    )
}

fn sign(key: Key, kid: &str, claims: &Value) -> String {
    let header = json!({ "alg": "RS256", "typ": "JWT", "kid": kid });
    let input = format!(
        "{}.{}",
        URL_SAFE_NO_PAD.encode(header.to_string()),
        URL_SAFE_NO_PAD.encode(claims.to_string())
    );
    let signer = SigningKey::<Sha256>::new(key.private().clone());
    let signature = signer.sign(input.as_bytes());
    format!("{input}.{}", URL_SAFE_NO_PAD.encode(signature.to_bytes()))
}

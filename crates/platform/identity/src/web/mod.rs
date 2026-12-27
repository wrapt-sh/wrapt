//! The `/auth/*` router (plan D11): sign-in pages, Google OIDC, the development sign-in and
//! sign-out. KR10 mounts [`Identity::router`] at the root of the public listener.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{ConnectInfo, DefaultBodyLimit, Request, State};
use axum::middleware::{self, Next};
use axum::response::Response;
use axum::routing::{get, post};
use http::request::Parts;
use http::{HeaderMap, HeaderValue, StatusCode, header};
use serde_json::Value;
use subtle::ConstantTimeEq as _;
use wrapt_core::time::Timestamp;

use crate::providers::{AuthProvider, Preset, ProviderKind};
use crate::{Authentication, Identity, IdentityError, Listener, Refusal};

mod cli;
mod desktop;
mod html;
mod invite;
mod link;
mod local;
mod magic_link;
pub(crate) mod oidc;
mod oidc_flow;
mod options;
mod passkey;
mod password;
mod reset;
mod ret;
mod setup;
mod signup;

pub use desktop::DESKTOP_DEEP_LINKS;
pub(crate) use link::sweep as sweep_link_logins;
pub(crate) use oidc::Provider;

/// The built web app's entry page, installed by the composition root when `[web] dir` is set
/// (OS6g, plan D1 and D2). It answers with the static site's `index.html` and the site's own
/// security headers.
pub trait SpaShell: Send + Sync {
    /// The entry page response; `None` when the site cannot serve it right now.
    fn index(&self) -> futures_core::future::BoxFuture<'_, Option<Response>>;
}

/// Where the instance name is read from (the settings store), installed by the composition root.
pub trait InstanceNameSource: Send + Sync {
    /// The current name; `None` falls back to "Wrapt".
    fn instance_name(&self) -> futures_core::future::BoxFuture<'_, Option<String>>;
}

/// The router's long-lived state, shared by every clone of an [`Identity`].
#[derive(Debug, Default)]
pub(crate) struct Shared {
    pub(crate) provider: Provider,
}

/// The largest request body any `/auth` route reads.
const BODY_LIMIT: usize = 16 * 1024;

impl Identity {
    /// The `/auth/*` routes:
    ///
    /// * `GET /auth/login`: the sign-in page (or a redirect to Google when it is the only method);
    /// * `GET /auth/google` and `GET /auth/callback`: Google OIDC with PKCE;
    /// * `GET /auth/oidc/{slug}` and `GET /auth/oidc/{slug}/callback`: any other OIDC provider of
    ///   the registry (OS6b);
    /// * `POST /auth/invite/preview`, `POST /auth/invite/start` and `GET /auth/invite/retry`: the
    ///   invite sign-in (ADR-0109); `POST /auth/invite/password` and `GET /auth/invite/accept` are
    ///   the password path and the page that lists every method (OS6d);
    /// * `POST /auth/password/sign-in` and `POST /auth/password/step-up`: email and password
    ///   (`404` unless `[identity.password] enabled`; OS6a);
    /// * `POST /auth/passkey/authenticate/{start,finish}`, `/auth/passkey/register/{start,finish}` and
    ///   `/auth/passkey/step-up/{start,finish}`: the passkey ceremonies (`404` unless the method is
    ///   on; OS6h);
    /// * `POST /auth/password/reset-request`, `GET` and `POST /auth/password/reset`: the password
    ///   reset (the token travels in the URL fragment; OS6a);
    /// * `POST /auth/magic-link/step-up` (OS6g-5): the email link for the signed-in person's own
    ///   address, for a step-up; needs the session's CSRF token;
    /// * `POST /auth/magic-link/request`, `GET` and `POST /auth/magic-link/confirm`: the emailed
    ///   sign-in link (the token travels in the URL fragment, the link works only in the browser
    ///   that asked; `404` unless the method is enabled and mail is on; OS6i);
    /// * `GET /setup`, `POST /auth/setup/exchange`, `GET /auth/setup/session` and `POST /auth/setup/admin`: the first-admin
    ///   setup link (the token travels in the URL fragment; `404` once setup is complete; OS6c);
    /// * `POST /auth/setup/owner` and `POST /auth/local/sign-in`: the local owner and the sign-in
    ///   of this computer (proven-local requests only; OV1b D6 and D7);
    /// * `POST /auth/signup/request`, `GET` and `POST /auth/signup/confirm`: the emailed sign-up
    ///   (the token travels in the URL fragment; `403 signup_closed` when the mode offers no self
    ///   sign-up; OS6d);
    /// * `POST /auth/logout`: ends the session (CSRF token and origin required);
    /// * `GET /.well-known/oauth-authorization-server`, `GET` and `POST /auth/cli/authorize` and
    ///   `POST /api/v1/auth/token`: the CLI loopback login (ADR-0012 plan D7);
    /// * `GET` and `POST /auth/desktop/authorize`, `POST /auth/desktop/token` and
    ///   `POST /auth/desktop/session`: the desktop sign-in through the system browser (OS3g).
    ///
    /// Every response carries `Cache-Control: no-store`, `Referrer-Policy: no-referrer` and
    /// `X-Content-Type-Options: nosniff`; pages carry a Content-Security-Policy with a fresh
    /// nonce. Serve it with `ConnectInfo<SocketAddr>` so sessions record the client address.
    pub fn router(&self) -> Router {
        Router::new()
            .route("/auth/login", get(login))
            .route("/auth/options", get(options::options))
            .route("/auth/google", get(oidc_flow::google_start))
            .route("/auth/callback", get(oidc_flow::google_callback))
            .route("/auth/oidc/{slug}", get(oidc_flow::oidc_start))
            .route("/auth/oidc/{slug}/callback", get(oidc_flow::oidc_callback))
            .route("/auth/invite/preview", post(invite::preview))
            .route("/auth/invite/start", post(invite::start))
            .route("/auth/invite/retry", get(invite::retry))
            .route("/auth/invite/password", post(invite::password))
            .route("/auth/invite/accept", get(invite::accept_page))
            .route("/auth/password/sign-in", post(password::sign_in))
            .route("/auth/password/step-up", post(password::step_up))
            .route(
                "/auth/passkey/authenticate/start",
                post(passkey::authenticate_start),
            )
            .route(
                "/auth/passkey/authenticate/finish",
                post(passkey::authenticate_finish),
            )
            .route(
                "/auth/passkey/register/start",
                post(passkey::register_start),
            )
            .route(
                "/auth/passkey/register/finish",
                post(passkey::register_finish),
            )
            .route("/auth/passkey/step-up/start", post(passkey::step_up_start))
            .route(
                "/auth/passkey/step-up/finish",
                post(passkey::step_up_finish),
            )
            .route("/auth/password/reset-request", post(reset::request))
            .route(
                "/auth/password/reset",
                get(reset::page).post(reset::complete),
            )
            .route("/auth/magic-link/request", post(magic_link::request))
            .route("/auth/magic-link/step-up", post(magic_link::step_up))
            .route(
                "/auth/magic-link/confirm",
                get(magic_link::page).post(magic_link::confirm),
            )
            .route("/setup", get(setup::page).fallback(setup::wrong_method))
            .route(
                "/auth/setup/exchange",
                post(setup::exchange).fallback(setup::wrong_method),
            )
            .route(
                "/auth/setup/session",
                get(setup::session).fallback(setup::wrong_method),
            )
            .route(
                "/auth/setup/admin",
                post(setup::admin).fallback(setup::wrong_method),
            )
            .route(
                "/auth/setup/owner",
                post(setup::owner).fallback(setup::wrong_method),
            )
            .route("/auth/local/sign-in", post(local::sign_in))
            .route("/auth/signup/request", post(signup::request))
            .route(
                "/auth/signup/confirm",
                get(signup::page).post(signup::confirm),
            )
            .route("/auth/logout", post(logout))
            .route(
                "/.well-known/oauth-authorization-server",
                get(cli::metadata),
            )
            .route(
                "/auth/cli/authorize",
                get(cli::authorize_page).post(cli::authorize),
            )
            .route("/api/v1/auth/token", post(cli::token))
            .route(
                "/auth/desktop/authorize",
                get(desktop::authorize_page).post(desktop::authorize),
            )
            .route("/auth/desktop/token", post(desktop::token))
            .route("/auth/desktop/session", post(desktop::session))
            .layer(DefaultBodyLimit::max(BODY_LIMIT))
            .layer(middleware::from_fn(security_headers))
            .with_state(self.clone())
    }

    fn secure(&self) -> bool {
        self.config().public_origin.scheme() == "https"
    }

    /// Whether a state-changing request comes from the app's own origin: `Origin` equals the
    /// public origin, or (with no usable `Origin`) the browser says `Sec-Fetch-Site: same-origin`.
    ///
    /// `Origin: null` counts as no usable `Origin`: a browser submitting a form of these pages
    /// sends `null`, because they are served with `Referrer-Policy: no-referrer` (Fetch: a
    /// request that is not CORS serializes its origin as `null` under that policy). Fetch metadata
    /// is set by the browser and cannot be forged by a page, so it decides then, as it does when
    /// the header is absent.
    fn same_origin(&self, headers: &HeaderMap) -> bool {
        let fetch_metadata_same_origin =
            || headers.get("sec-fetch-site").and_then(|v| v.to_str().ok()) == Some("same-origin");
        match headers.get(header::ORIGIN).map(HeaderValue::to_str) {
            Some(Ok("null")) | None => fetch_metadata_same_origin(),
            Some(origin) => origin.ok() == Some(self.origin_string().as_str()),
        }
    }

    /// A `return` value from a request, validated (plan D11).
    pub(crate) fn return_path(&self, raw: Option<&str>) -> String {
        ret::validate(&self.config().public_origin, raw.unwrap_or_default())
    }

    /// The cookie that carries a setup session (OS6c).
    fn setup_cookie_name(&self) -> &'static str {
        if self.secure() {
            "__Host-wrapt_setup"
        } else {
            "wrapt_setup"
        }
    }

    /// The setup cookie: `Strict`, `HttpOnly`, an hour; `Max-Age=0` and an empty value clear it.
    fn setup_cookie(&self, value: &str, max_age: u32) -> String {
        let secure = if self.secure() { "; Secure" } else { "" };
        format!(
            "{}={value}; HttpOnly; SameSite=Strict; Path=/; Max-Age={max_age}{secure}",
            self.setup_cookie_name()
        )
    }

    /// The cookie that binds a magic link to the browser that asked for it (OS6i).
    fn magic_cookie_name(&self) -> &'static str {
        if self.secure() {
            "__Host-wrapt_magic"
        } else {
            "wrapt_magic"
        }
    }

    /// The binding cookie: `Lax` so the confirm page can tell the person at once that it is
    /// missing, `HttpOnly`, 20 minutes; `Max-Age=0` and an empty value clear it.
    fn magic_cookie(&self, value: &str, max_age: u32) -> String {
        let secure = if self.secure() { "; Secure" } else { "" };
        format!(
            "{}={value}; HttpOnly; SameSite=Lax; Path=/; Max-Age={max_age}{secure}",
            self.magic_cookie_name()
        )
    }

    fn oidc_cookie_name(&self) -> &'static str {
        if self.secure() {
            "__Host-wrapt_oidc"
        } else {
            "wrapt_oidc"
        }
    }

    /// The binding cookie; `Max-Age=0` and an empty value clear it.
    fn oidc_cookie(&self, value: &str, max_age: u32) -> String {
        let secure = if self.secure() { "; Secure" } else { "" };
        format!(
            "{}={value}; HttpOnly; SameSite=Lax; Path=/; Max-Age={max_age}{secure}",
            self.oidc_cookie_name()
        )
    }
}

/// Adds the headers every response carries.
async fn security_headers(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    for (name, value) in [
        (header::CACHE_CONTROL, "no-store"),
        (header::REFERRER_POLICY, "no-referrer"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    response
}

// --- request helpers ------------------------------------------------------------------------

/// The first value of every query parameter, decoded.
fn query_map(parts: &Parts) -> HashMap<String, String> {
    form_map(parts.uri.query().unwrap_or_default().as_bytes())
}

/// The first value of every urlencoded field, decoded.
fn form_map(bytes: &[u8]) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for (key, value) in url::form_urlencoded::parse(bytes) {
        map.entry(key.into_owned())
            .or_insert_with(|| value.into_owned());
    }
    map
}

/// The value of the cookie `name` in `headers`.
fn cookie_value<'h>(headers: &'h HeaderMap, name: &str) -> Option<&'h str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find_map(|(n, v)| (n == name).then_some(v))
}

fn peer_ip(parts: &Parts) -> Option<IpAddr> {
    parts
        .extensions
        .get::<ConnectInfo<SocketAddr>>()
        .map(|c| c.0.ip())
}

fn user_agent(parts: &Parts) -> Option<&str> {
    parts
        .headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
}

fn urlencode(text: &str) -> String {
    url::form_urlencoded::byte_serialize(text.as_bytes()).collect()
}

/// A `303 See Other` to `location`.
fn redirect(location: &str) -> Response {
    let mut response = Response::new(axum::body::Body::empty());
    *response.status_mut() = StatusCode::SEE_OTHER;
    if let Ok(value) = HeaderValue::from_str(location) {
        response.headers_mut().insert(header::LOCATION, value);
    } else {
        response
            .headers_mut()
            .insert(header::LOCATION, HeaderValue::from_static("/"));
    }
    response
}

/// A `302 Found` to `location`: unlike a `303` of a form post, a browser keeps the fragment.
fn found(location: &str) -> Response {
    let mut response = redirect(location);
    *response.status_mut() = StatusCode::FOUND;
    response
}

/// Adds a `Set-Cookie` header.
#[allow(clippy::needless_pass_by_value)] // the values are references
fn add_cookie(mut response: Response, cookies: impl SetCookies) -> Response {
    for cookie in cookies.values() {
        if let Ok(value) = HeaderValue::from_str(cookie) {
            response.headers_mut().append(header::SET_COOKIE, value);
        }
    }
    response
}

/// One `Set-Cookie` value or several (the cookies that clear the pre-rename session names).
pub(super) trait SetCookies {
    fn values(&self) -> &[String];
}

impl SetCookies for &String {
    fn values(&self) -> &[String] {
        std::slice::from_ref(*self)
    }
}

impl SetCookies for &Vec<String> {
    fn values(&self) -> &[String] {
        self
    }
}

pub(super) fn json_response(status: StatusCode, body: &Value) -> Response {
    let mut response = Response::new(Body::from(body.to_string()));
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

// --- pages ----------------------------------------------------------------------------------

/// The page for a Google route on a deployment with no Google configuration: names the
/// variables, never values.
fn not_configured() -> Response {
    html::page(
        StatusCode::SERVICE_UNAVAILABLE,
        "Sign-in is not configured",
        "<p>Google sign-in is not configured.</p>\
         <p>Set <code>WRAPT__IDENTITY__GOOGLE__CLIENT_ID</code> and \
         <code>WRAPT__IDENTITY__GOOGLE__CLIENT_SECRET</code> in the server's environment, \
         then restart it.</p>",
    )
}

/// The sign-in page of a deployment where no way of signing in is enabled (OS6b): names no vendor.
fn no_sign_in_method() -> Response {
    html::page(
        StatusCode::SERVICE_UNAVAILABLE,
        "Sign-in is not configured",
        "<p>No sign-in method is enabled.</p>\
         <p>An administrator turns one on in the server's configuration or in the sign-in \
         settings, then reloads this page.</p>",
    )
}

/// A page explaining a failed sign-in. `message` is static text: nothing from the request.
fn error_page(status: StatusCode, message: &str) -> Response {
    html::page(
        status,
        "Sign-in failed",
        &format!(
            "<p>{}</p><a class=\"button\" href=\"/auth/login\">Back to sign-in</a>",
            html::escape(message)
        ),
    )
}

// --- handlers -------------------------------------------------------------------------------

/// Whether the query asks for a step-up sign-in: `step_up=1` or `step_up=true`.
fn wants_step_up(query: &HashMap<String, String>) -> bool {
    matches!(query.get("step_up").map(String::as_str), Some("1" | "true"))
}

/// Where a sign-in provider starts: Google keeps its own route (OS6b).
fn start_path(provider: &AuthProvider) -> String {
    if provider.preset == Some(Preset::Google) {
        "/auth/google".to_owned()
    } else {
        format!("/auth/oidc/{}", provider.slug)
    }
}

/// `start_path` with the query of a login: `step_up=1` when asked, then `return`.
fn start_url(provider: &AuthProvider, ret: &str, step_up: bool) -> String {
    let step = if step_up { "step_up=1&" } else { "" };
    format!("{}?{step}return={}", start_path(provider), urlencode(ret))
}

/// Whether setup is pending and no admin exists yet. A failed read counts as no.
async fn setup_open(identity: &Identity) -> bool {
    let instance = identity.instance();
    matches!(
        instance.state().await,
        Ok(crate::setup::SetupState::Pending)
    ) && matches!(instance.has_admin().await, Ok(false))
}

async fn login(State(identity): State<Identity>, parts: Parts) -> Response {
    let query = query_map(&parts);
    let ret = identity.return_path(query.get("return").map(String::as_str));
    // A fresh instance has no sign-in page: every entry leads to setup (OV1b D2).
    let unset = setup_open(&identity).await;
    if unset {
        return found("/setup");
    }
    // With the SPA served, the sign-in page is the SPA's, except the step-up form, which keeps
    // its server rendering (OS6g D1).
    if identity.spa_shell().is_some() && !wants_step_up(&query) {
        let location = if query.contains_key("return") && ret != "/" {
            format!("/login?return={}", urlencode(&ret))
        } else {
            "/login".to_owned()
        };
        return found(&location);
    }
    // A person with a passkey confirms on the SPA's page; `method=other` is its "use another way"
    // link and keeps the server's confirmation below (OS6h P16).
    if identity.spa_shell().is_some()
        && wants_step_up(&query)
        && query.get("method").map(String::as_str) != Some("other")
        && let Some(redirect) = passkey::confirm_redirect(&identity, &parts, &ret).await
    {
        return redirect;
    }
    let providers = match identity.effective_providers().await {
        Ok(providers) => providers,
        Err(e) => {
            tracing::warn!(code = ?wrapt_core::HasErrorCode::error_code(&e), "identity: the sign-in providers could not be read");
            return error_page(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Something went wrong. Try again.",
            );
        }
    };
    let external: Vec<&AuthProvider> = providers
        .iter()
        .filter(|p| p.enabled && p.kind == ProviderKind::Oidc)
        .collect();
    let password = providers
        .iter()
        .any(|p| p.enabled && p.kind == ProviderKind::Password);
    let magic = providers
        .iter()
        .any(|p| p.enabled && p.kind == ProviderKind::MagicLink);
    let step_up = wants_step_up(&query);
    let mut passkey_person = None;
    let mut pending_magic = None;
    if step_up {
        // A `local` session on a proven-local request confirms with one click (OV1b D7).
        if let Some(page) = local::step_up_page(&identity, &parts, &ret).await {
            return page;
        }
        // A password session re-enters its password; it never goes through an external provider.
        if let Some(page) = password::step_up_form(
            &identity,
            &parts,
            &ret,
            query.get("method").map(String::as_str) != Some("other"),
        )
        .await
        {
            return page;
        }
        // An external session goes back to the provider it signed in with, which signs in afresh
        // (`max_age=0`, `prompt=login`) (OS6b, ADR-0120 section 3).
        if let Some(provider) = oidc_flow::session_provider(&identity, &parts, &external).await {
            return redirect(&start_url(provider, &ret, true));
        }
        // A person whose passkey is their only way to confirm gets a page for it, whatever the
        // instance has enabled (OS6g-4): its list would be empty or a dead end for them.
        passkey_person = passkey::step_up_person(&identity, &parts, &providers).await;
        if let Some(person) = &passkey_person
            && !person.alternatives
        {
            return password::passkey_only_page(&ret, &person.csrf);
        }
        // A pending person gets the email link's button where the list would have an address
        // form (OS6g-5); one whose session was itself signed in by email link is not sent to
        // Google first, so a person who cannot use the instance's Google is not stranded.
        if magic {
            pending_magic = magic_link::pending_session(&identity, &parts).await;
        }
        if let Some(pending) = &pending_magic
            && pending.by_link
            && passkey_person.is_none()
        {
            return html::page(
                StatusCode::OK,
                "Confirm it is you",
                &magic_link::step_up_form(&ret, &pending.csrf),
            );
        }
        // Otherwise Google when it is on, as before. A person with a passkey and alternatives
        // gets the list with the passkey button instead of a redirect (OS6g-4).
        if passkey_person.is_none()
            && let Some(google) = external.iter().find(|p| p.preset == Some(Preset::Google))
        {
            return redirect(&start_url(google, &ret, true));
        }
    }
    // This computer signs its owner in without a form (OV1b D7).
    let local_sign_in = local::available(&identity, &parts).await;
    match (external.as_slice(), password || magic || local_sign_in) {
        ([only], false) if passkey_person.is_none() => redirect(&start_url(only, &ret, step_up)),
        ([], false) => no_sign_in_method(),
        _ => {
            let mut body = String::new();
            // The registry's order: providers by `display_order`, the password form where its
            // row sorts.
            for provider in &providers {
                if !provider.enabled {
                    continue;
                }
                match provider.kind {
                    ProviderKind::Oidc => body.push_str(&format!(
                        "<a class=\"button\" href=\"{}\">Sign in with {}</a>",
                        html::escape(&start_url(provider, &ret, false)),
                        html::escape(&provider.display_name)
                    )),
                    ProviderKind::Password => {
                        body.push_str(&password::sign_in_form(&ret));
                        // Without the SPA nothing else offers a reset: a person who has no
                        // password yet (a new development instance) asks for the link here.
                        if identity.spa_shell().is_none() {
                            body.push_str(&password::forgot_form());
                        }
                    }
                    // The passkey sign-in is the SPA's button; this page has no form for it.
                    ProviderKind::Passkey => {}
                    ProviderKind::MagicLink => match &pending_magic {
                        Some(pending) => {
                            body.push_str(&magic_link::step_up_form(&ret, &pending.csrf));
                        }
                        None => body.push_str(&magic_link::request_form(&ret)),
                    },
                }
            }
            if local_sign_in {
                body.push_str(&local::sign_in_form(&ret));
            }
            // A person with a passkey and other ways to sign in again gets the passkey button
            // beside them (OS6g-4).
            if let Some(person) = &passkey_person {
                body.push_str(&password::passkey_button(&person.csrf, &ret, "list"));
                return html::page_with_script(
                    StatusCode::OK,
                    "Sign in to Wrapt",
                    &body,
                    password::STEP_UP_PASSKEY_SCRIPT,
                );
            }
            html::page(StatusCode::OK, "Sign in to Wrapt", &body)
        }
    }
}

async fn logout(State(identity): State<Identity>, parts: Parts, body: Bytes) -> Response {
    // Only the session cookie decides: a stray `Authorization` header cannot change the outcome.
    let resolved = identity
        .resolve(&wrapt_core::auth::Credentials {
            listener: Listener::Public,
            session: identity
                .session_cookie_value(&parts.headers)
                .map(str::to_owned),
            authorization: None,
            client_ip: peer_ip(&parts),
            sandbox: None,
        })
        .await;
    match resolved {
        Ok(Authentication::Session { session, .. }) => {
            let sent = parts
                .headers
                .get("x-csrf-token")
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned)
                .or_else(|| form_map(&body).get("csrf").cloned());
            let token_ok =
                sent.is_some_and(|t| bool::from(t.as_bytes().ct_eq(session.csrf_token.as_bytes())));
            if !token_ok || !identity.same_origin(&parts.headers) {
                return error_page(StatusCode::FORBIDDEN, "The request was refused.");
            }
        }
        // No cookie, or one that does not resolve: there is nothing to protect; clear it.
        Ok(_) => {}
        // The session could not be judged: neither revoke it nor clear its cookie.
        Err(e) => {
            tracing::warn!(code = ?wrapt_core::HasErrorCode::error_code(&e), "identity: sign-out could not resolve the session");
            return match e {
                IdentityError::ServiceUnavailable(_) | IdentityError::Db(_) => error_page(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "The service is unavailable. Try again.",
                ),
                _ => error_page(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Something went wrong. Try again.",
                ),
            };
        }
    }
    match identity.sign_out(&parts.headers).await {
        Ok(clear) => add_cookie(
            add_cookie(redirect("/auth/login"), &clear),
            &identity.clear_legacy_session_cookies(),
        ),
        Err(e) => {
            tracing::warn!(code = ?wrapt_core::HasErrorCode::error_code(&e), "identity: sign-out failed");
            error_page(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Something went wrong. Try again.",
            )
        }
    }
}

/// A refused sign-in or a failure, as a page.
fn failure(error: &IdentityError) -> Response {
    match error {
        // The two sign-up refusals (OS6d) are not invite-family: the server explains them itself.
        // This page is reached only from a provider sign-in, and approving a provider request mails
        // nothing, so it never promises an email.
        IdentityError::SignInRefused(Refusal::SignupClosed) => html::page(
            StatusCode::FORBIDDEN,
            "Sign-up is closed",
            "<p>This Wrapt accepts new people by invitation only.</p><p>Ask an admin for an invite.</p>\
             <a class=\"button\" href=\"/auth/login\">Back to sign-in</a>",
        ),
        IdentityError::SignInRefused(Refusal::SignupPending) => html::page(
            StatusCode::ACCEPTED,
            "Your request is waiting for approval",
            "<p>An administrator reviews each request. Nothing more is needed from you.</p>\
             <p>Sign in again once you have been told it is approved.</p>\
             <a class=\"button\" href=\"/auth/login\">Back to sign-in</a>",
        ),
        IdentityError::SignInRefused(reason) => error_page(
            StatusCode::FORBIDDEN,
            &format!("Sign-in refused: {reason}."),
        ),
        IdentityError::Unauthenticated | IdentityError::Invalid(_) => {
            error_page(StatusCode::FORBIDDEN, "This account cannot sign in.")
        }
        _ => error_page(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Something went wrong. Try again.",
        ),
    }
}

/// `now` as Unix seconds.
fn secs(at: Timestamp) -> i64 {
    at.as_jiff().as_second()
}

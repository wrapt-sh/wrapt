//! The HTTP calls to an instance, behind a trait so glue tests can use a fake. No Tauri types.
//!
//! No call carries credentials of the user, follows redirects or reads more than a small body.

use std::time::Duration;

use serde::Deserialize;

use crate::origin::{Origin, is_safe_path};
use crate::pkce::Secret;
use crate::version::{VersionError, VersionInfo, parse_body};

const TIMEOUT: Duration = Duration::from_secs(10);
const VERSION_LIMIT: usize = 4 * 1024;
const TOKEN_LIMIT: usize = 16 * 1024;
const OPTIONS_LIMIT: usize = 16 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ApiError {
    #[error("the instance could not be reached")]
    Network,
    #[error("the instance answered with status {0}")]
    Status(u16),
    #[error("the instance's answer is too large")]
    TooLarge,
    #[error("the instance's answer is not what Wrapt sends")]
    Malformed,
    #[error("{0}")]
    Version(#[from] VersionError),
    #[error("the sign-in was refused or has expired; start it again")]
    InvalidGrant,
    #[error("the instance refused the request")]
    Rejected,
}

/// What `POST /auth/desktop/token` returns. `Debug` hides the ticket and the token.
#[derive(Debug, Deserialize)]
pub struct TokenGrant {
    pub ticket: Secret,
    #[serde(default)]
    pub access_token: Option<Secret>,
    #[serde(default)]
    pub token_expires_in: Option<i64>,
    #[serde(default)]
    pub scope: Option<String>,
}

/// What `GET /auth/options` says that the shell uses (OV3): whether this request is proven to
/// come from the computer the instance runs on, whether this computer signs in without a form
/// (local mode), and whether setup is still pending.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AuthOptions {
    pub local: bool,
    pub local_sign_in: bool,
    pub setup_pending: bool,
}

/// Reads the body of `GET /auth/options`.
///
/// # Errors
/// [`ApiError::Malformed`] unless it is a JSON object with a boolean `local` and a string
/// `setup`.
pub fn parse_options(body: &[u8]) -> Result<AuthOptions, ApiError> {
    #[derive(Deserialize)]
    struct Body {
        local: bool,
        #[serde(default)]
        local_sign_in: bool,
        setup: String,
    }
    let body: Body = serde_json::from_slice(body).map_err(|_| ApiError::Malformed)?;
    Ok(AuthOptions {
        local: body.local,
        local_sign_in: body.local_sign_in,
        setup_pending: body.setup == "pending",
    })
}

/// The calls the shell makes. Implemented by [`HttpApi`]; glue tests use a fake.
pub trait InstanceApi: Send + Sync {
    /// `GET <origin>/api/v1/version`.
    fn fetch_version(
        &self,
        origin: &Origin,
    ) -> impl Future<Output = Result<VersionInfo, ApiError>> + Send;

    /// `GET <origin>/auth/options`: anonymous, no cookie and no `Origin` header, so a local
    /// instance can prove the request comes from this computer (OV3).
    fn fetch_options(
        &self,
        origin: &Origin,
    ) -> impl Future<Output = Result<AuthOptions, ApiError>> + Send;

    /// `GET <origin>/auth/options`, read for the moved answer (OV4g): `Some` when the address
    /// answers `410 moved` with a `moved_to` the app accepts; `None` for anything else, a failure
    /// included. A moved server answers every `/auth` and `/api` request this way except the
    /// version and health reads.
    fn fetch_moved(
        &self,
        origin: &Origin,
    ) -> impl Future<Output = Option<crate::moved::MovedFacts>> + Send {
        let _ = origin;
        async { None }
    }

    /// `POST <origin>/api/v1/me/tokens:revokeCurrent` with the token as bearer (OS3i-2): the
    /// server revokes the very token that asks. `Ok` for any 2xx; every other status is
    /// `Err(ApiError::Status(code))` (the caller treats 401, an already revoked token, as done).
    fn revoke_current(
        &self,
        origin: &Origin,
        token: &Secret,
    ) -> impl Future<Output = Result<(), ApiError>> + Send;

    /// `POST <origin>/auth/desktop/token`.
    fn exchange_code(
        &self,
        origin: &Origin,
        code: &Secret,
        verifier: &Secret,
        redirect_uri: &str,
    ) -> impl Future<Output = Result<TokenGrant, ApiError>> + Send;
}

/// The real client: rustls, 10 s timeout, no redirects, no cookies.
#[derive(Debug, Clone)]
pub struct HttpApi {
    client: reqwest::Client,
}

impl HttpApi {
    /// # Errors
    /// [`ApiError::Network`] when the client cannot be built.
    pub fn new(user_agent: &str) -> Result<Self, ApiError> {
        let client = reqwest::Client::builder()
            .user_agent(user_agent)
            .timeout(TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| ApiError::Network)?;
        Ok(Self { client })
    }
}

async fn read_limited(mut response: reqwest::Response, limit: usize) -> Result<Vec<u8>, ApiError> {
    if response.content_length().is_some_and(|n| n > limit as u64) {
        return Err(ApiError::TooLarge);
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| ApiError::Network)? {
        if body.len() + chunk.len() > limit {
            return Err(ApiError::TooLarge);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// The form body of the token request (OS3g): no client credentials.
#[must_use]
pub fn token_request_body(code: &Secret, verifier: &Secret, redirect_uri: &str) -> String {
    url::form_urlencoded::Serializer::new(String::new())
        .append_pair("grant_type", "authorization_code")
        .append_pair("code", code.expose())
        .append_pair("code_verifier", verifier.expose())
        .append_pair("redirect_uri", redirect_uri)
        .finish()
}

impl InstanceApi for HttpApi {
    async fn fetch_version(&self, origin: &Origin) -> Result<VersionInfo, ApiError> {
        let response = self
            .client
            .get(format!("{}/api/v1/version", origin.as_str()))
            // A server before the rename rejects nothing here, and one after it sends the
            // callbacks only to a client that asks (a pre-rename shell rejects unknown fields).
            .header("x-wrapt-capabilities", "desktop-callbacks")
            .send()
            .await
            .map_err(|_| ApiError::Network)?;
        let status = response.status();
        if status.as_u16() != 200 {
            return Err(ApiError::Status(status.as_u16()));
        }
        let body = read_limited(response, VERSION_LIMIT).await?;
        Ok(parse_body(&body)?)
    }

    async fn fetch_options(&self, origin: &Origin) -> Result<AuthOptions, ApiError> {
        let response = self
            .client
            .get(format!("{}/auth/options", origin.as_str()))
            .send()
            .await
            .map_err(|_| ApiError::Network)?;
        let status = response.status();
        if status.as_u16() != 200 {
            return Err(ApiError::Status(status.as_u16()));
        }
        parse_options(&read_limited(response, OPTIONS_LIMIT).await?)
    }

    async fn fetch_moved(&self, origin: &Origin) -> Option<crate::moved::MovedFacts> {
        let response = self
            .client
            .get(format!("{}/auth/options", origin.as_str()))
            .send()
            .await
            .ok()?;
        let status = response.status().as_u16();
        if status != 410 {
            return None;
        }
        let body = read_limited(response, OPTIONS_LIMIT).await.ok()?;
        crate::moved::from_problem(status, &body)
    }

    async fn revoke_current(&self, origin: &Origin, token: &Secret) -> Result<(), ApiError> {
        // No redirects (the client's policy) and no body to read: the status says it all.
        let response = self
            .client
            .post(format!(
                "{}/api/v1/me/tokens:revokeCurrent",
                origin.as_str()
            ))
            .bearer_auth(token.expose())
            .header("content-length", "0")
            .send()
            .await
            .map_err(|_| ApiError::Network)?;
        let status = response.status();
        if status.is_success() {
            Ok(())
        } else {
            Err(ApiError::Status(status.as_u16()))
        }
    }

    async fn exchange_code(
        &self,
        origin: &Origin,
        code: &Secret,
        verifier: &Secret,
        redirect_uri: &str,
    ) -> Result<TokenGrant, ApiError> {
        let response = self
            .client
            .post(format!("{}/auth/desktop/token", origin.as_str()))
            .header("content-type", "application/x-www-form-urlencoded")
            .body(token_request_body(code, verifier, redirect_uri))
            .send()
            .await
            .map_err(|_| ApiError::Network)?;
        let status = response.status();
        if status.is_redirection() {
            return Err(ApiError::Status(status.as_u16()));
        }
        let body = read_limited(response, TOKEN_LIMIT).await?;
        if status.as_u16() == 200 {
            return serde_json::from_slice(&body).map_err(|_| ApiError::Malformed);
        }
        #[derive(Deserialize)]
        struct OauthError {
            error: String,
        }
        match serde_json::from_slice::<OauthError>(&body) {
            Ok(e) if status.as_u16() == 400 && e.error == "invalid_grant" => {
                Err(ApiError::InvalidGrant)
            }
            _ => Err(ApiError::Rejected),
        }
    }
}

// --- the session redemption script ---

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ScriptError {
    #[error("the destination is not a safe path")]
    Destination,
}

/// A JS string literal that is also safe inside HTML and has no raw line terminator.
fn js_literal(text: &str) -> String {
    let json = serde_json::to_string(text).unwrap_or_else(|_| "\"\"".to_owned());
    json.replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('&', "\\u0026")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}

/// The script the shell evaluates in the initiating window to redeem a ticket: a same-origin
/// `POST /auth/desktop/session` with `{ticket, binding}` (the page's `Origin` is the instance, which
/// the server requires), then a navigation to `destination`, or to the server's `redirect` when
/// there is none. Either must be a same-origin path: the script checks it again at run time.
///
/// The ticket and the binding appear once each, as JSON string literals.
///
/// # Errors
/// [`ScriptError::Destination`] when `destination` is not a safe path.
pub fn session_script(
    ticket: &Secret,
    binding: &Secret,
    destination: Option<&str>,
) -> Result<String, ScriptError> {
    let dest = match destination {
        None => "null".to_owned(),
        Some(d) if is_safe_path(d) => js_literal(d),
        Some(_) => return Err(ScriptError::Destination),
    };
    Ok(format!(
        "(async()=>{{const d={dest};try{{\
const r=await fetch('/auth/desktop/session',{{method:'POST',credentials:'same-origin',\
headers:{{'Content-Type':'application/json'}},\
body:JSON.stringify({{ticket:{t},binding:{b}}})}});\
if(!r.ok){{throw new Error('refused')}}\
const j=await r.json();const p=d!==null?d:j.redirect;\
if(typeof p!=='string'||p.charAt(0)!=='/'||p.charAt(1)==='/'||p.charAt(1)==='\\\\'){{throw new Error('bad redirect')}}\
location.assign(p)}}catch(e){{}}}})();",
        t = js_literal(ticket.expose()),
        b = js_literal(binding.expose()),
    ))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::mpsc;
    use std::thread;

    /// A canned HTTP answer served once; returns the origin and the raw request received.
    fn serve(response: Vec<u8>) -> (Origin, mpsc::Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            sock.set_read_timeout(Some(std::time::Duration::from_secs(5)))
                .unwrap();
            let mut buf = Vec::new();
            let mut chunk = [0u8; 1024];
            loop {
                let n = sock.read(&mut chunk).unwrap_or(0);
                buf.extend_from_slice(&chunk[..n]);
                let text = String::from_utf8_lossy(&buf).to_string();
                if let Some(end) = text.find("\r\n\r\n") {
                    let len = text[..end]
                        .lines()
                        .find_map(|l| {
                            l.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .map(|v| v.trim().parse::<usize>().unwrap())
                        })
                        .unwrap_or(0);
                    if buf.len() >= end + 4 + len {
                        break;
                    }
                }
                if n == 0 {
                    break;
                }
            }
            tx.send(String::from_utf8_lossy(&buf).to_string()).unwrap();
            let _ = sock.write_all(&response);
        });
        (
            Origin::parse(&format!("http://127.0.0.1:{port}")).unwrap(),
            rx,
        )
    }

    fn http(status: &str, headers: &str, body: &str) -> Vec<u8> {
        format!(
            "HTTP/1.1 {status}\r\n{headers}content-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        )
        .into_bytes()
    }

    fn api() -> HttpApi {
        HttpApi::new("wrapt-desktop-test").unwrap()
    }

    const VERSION_OK: &str = r#"{"server_version":"1.4.0","min_desktop_version":"0"}"#;

    #[tokio::test]
    async fn version_ok() {
        let (o, rx) = serve(http(
            "200 OK",
            "content-type: application/json\r\n",
            VERSION_OK,
        ));
        let v = api().fetch_version(&o).await.unwrap();
        assert_eq!(v.server_version, "1.4.0");
        let req = rx.recv().unwrap();
        assert!(req.starts_with("GET /api/v1/version HTTP/1.1"), "{req}");
        assert!(!req.to_ascii_lowercase().contains("authorization"));
        assert!(!req.to_ascii_lowercase().contains("cookie"));
        assert!(
            req.to_ascii_lowercase()
                .contains("x-wrapt-capabilities: desktop-callbacks"),
            "{req}"
        );
    }

    const OPTIONS_BODY: &str = r#"{"instance_name":"Wrapt","setup":"pending","admin_exists":false,"password":true,"local":true,"local_sign_in":false}"#;

    #[test]
    fn the_options_body_is_read() {
        assert_eq!(
            parse_options(OPTIONS_BODY.as_bytes()),
            Ok(AuthOptions {
                local: true,
                local_sign_in: false,
                setup_pending: true
            })
        );
        let complete = r#"{"setup":"complete","local":true,"local_sign_in":true}"#;
        assert_eq!(
            parse_options(complete.as_bytes()),
            Ok(AuthOptions {
                local: true,
                local_sign_in: true,
                setup_pending: false
            })
        );
        for bad in [
            "",
            "[]",
            r#"{"setup":"pending"}"#,
            r#"{"local":true}"#,
            r#"{"local":"yes","setup":"x"}"#,
        ] {
            assert_eq!(
                parse_options(bad.as_bytes()),
                Err(ApiError::Malformed),
                "{bad}"
            );
        }
    }

    #[tokio::test]
    async fn options_are_read_with_a_plain_request_the_server_can_prove_local() {
        let (o, rx) = serve(http(
            "200 OK",
            "content-type: application/json\r\n",
            OPTIONS_BODY,
        ));
        let options = api().fetch_options(&o).await.unwrap();
        assert!(options.local && options.setup_pending);
        let req = rx.recv().unwrap().to_ascii_lowercase();
        assert!(req.starts_with("get /auth/options http/1.1"), "{req}");
        // `identity.proven_local` needs one Host header equal to the origin, and refuses a
        // cross-site `Origin`, `Sec-Fetch-Site` or any forwarding header: none is sent here.
        assert_eq!(req.matches("\r\nhost: ").count(), 1, "{req}");
        assert!(req.contains(&format!("host: {}", o.host_port())), "{req}");
        for header in [
            "origin:",
            "sec-fetch-site:",
            "forwarded:",
            "x-forwarded-for:",
            "x-forwarded-host:",
            "x-real-ip:",
            "cookie:",
            "authorization:",
        ] {
            assert!(!req.contains(header), "{header} in {req}");
        }
    }

    #[tokio::test]
    async fn options_errors_are_errors() {
        let (o, _rx) = serve(http(
            "503 Service Unavailable",
            "",
            r#"{"error":"unavailable"}"#,
        ));
        assert_eq!(api().fetch_options(&o).await, Err(ApiError::Status(503)));
        let (o, _rx) = serve(http("302 Found", "location: http://127.0.0.1:1/x\r\n", ""));
        assert_eq!(api().fetch_options(&o).await, Err(ApiError::Status(302)));
        let (o, _rx) = serve(http("200 OK", "", "not json"));
        assert_eq!(api().fetch_options(&o).await, Err(ApiError::Malformed));
    }

    #[tokio::test]
    async fn revoke_current_posts_with_the_bearer_and_accepts_204() {
        let (o, rx) = serve(http("204 No Content", "", ""));
        api()
            .revoke_current(&o, &Secret::new("pat-1".to_owned()))
            .await
            .unwrap();
        let req = rx.recv().unwrap();
        assert!(
            req.starts_with("POST /api/v1/me/tokens:revokeCurrent HTTP/1.1"),
            "{req}"
        );
        assert!(
            req.to_ascii_lowercase()
                .contains("authorization: bearer pat-1")
        );
        assert!(!req.to_ascii_lowercase().contains("cookie"));
    }

    #[tokio::test]
    async fn revoke_current_reports_every_other_status() {
        for (status, code) in [
            ("401 Unauthorized", 401),
            ("500 Internal Server Error", 500),
            ("403 Forbidden", 403),
        ] {
            let (o, _rx) = serve(http(status, "", ""));
            assert_eq!(
                api().revoke_current(&o, &Secret::new("t".to_owned())).await,
                Err(ApiError::Status(code))
            );
        }
        let (o, _rx) = serve(http("302 Found", "location: http://127.0.0.1:1/x\r\n", ""));
        assert_eq!(
            api().revoke_current(&o, &Secret::new("t".to_owned())).await,
            Err(ApiError::Status(302)),
            "a redirect is not followed"
        );
    }

    #[tokio::test]
    async fn version_extra_fields_refused() {
        let (o, _rx) = serve(http(
            "200 OK",
            "",
            r#"{"server_version":"1","min_desktop_version":"0","x":1}"#,
        ));
        assert!(matches!(
            api().fetch_version(&o).await,
            Err(ApiError::Version(VersionError::Malformed))
        ));
    }

    #[tokio::test]
    async fn version_non_200_refused() {
        let (o, _rx) = serve(http("500 Internal Server Error", "", VERSION_OK));
        assert!(matches!(
            api().fetch_version(&o).await,
            Err(ApiError::Status(500))
        ));
        let (o, _rx) = serve(http("404 Not Found", "", "{}"));
        assert!(matches!(
            api().fetch_version(&o).await,
            Err(ApiError::Status(404))
        ));
    }

    #[tokio::test]
    async fn version_redirect_refused_not_followed() {
        let (o, _rx) = serve(http(
            "302 Found",
            "location: http://127.0.0.1:1/evil\r\n",
            "",
        ));
        assert!(matches!(
            api().fetch_version(&o).await,
            Err(ApiError::Status(302))
        ));
    }

    #[tokio::test]
    async fn version_oversize_body_refused() {
        let big = format!(
            r#"{{"server_version":"{}","min_desktop_version":"0"}}"#,
            "1".repeat(5000)
        );
        let (o, _rx) = serve(http("200 OK", "", &big));
        assert!(matches!(
            api().fetch_version(&o).await,
            Err(ApiError::TooLarge)
        ));
    }

    #[tokio::test]
    async fn unreachable_is_a_network_error() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        drop(l);
        let o = Origin::parse(&format!("http://127.0.0.1:{port}")).unwrap();
        assert!(matches!(
            api().fetch_version(&o).await,
            Err(ApiError::Network)
        ));
    }

    #[test]
    fn token_body_has_the_os3g_form_fields() {
        let body = token_request_body(
            &Secret::new("c0de".into()),
            &Secret::new("v3rifier".into()),
            "wrapt://auth",
        );
        let pairs: Vec<(String, String)> = url::form_urlencoded::parse(body.as_bytes())
            .into_owned()
            .collect();
        assert_eq!(
            pairs,
            vec![
                ("grant_type".to_owned(), "authorization_code".to_owned()),
                ("code".to_owned(), "c0de".to_owned()),
                ("code_verifier".to_owned(), "v3rifier".to_owned()),
                ("redirect_uri".to_owned(), "wrapt://auth".to_owned()),
            ]
        );
    }

    #[test]
    fn token_body_repeats_the_legacy_redirect_when_given() {
        let body = token_request_body(
            &Secret::new("c".into()),
            &Secret::new("v".into()),
            "workplace://auth", // legacy (ADR-0124): removed in WR3
        );
        assert!(
            body.ends_with("redirect_uri=workplace%3A%2F%2Fauth"),
            "{body}"
        );
    }

    #[tokio::test]
    async fn token_exchange_request_and_response() {
        let (o, rx) = serve(http(
            "200 OK",
            "content-type: application/json\r\n",
            r#"{"ticket":"tick","expires_in":60,"token_type":"bearer","access_token":"hrn_pat_x","token_expires_in":7776000,"scope":"tasks:read notes:read"}"#,
        ));
        let g = api()
            .exchange_code(
                &o,
                &Secret::new("c0de".into()),
                &Secret::new("v3rifier".into()),
                "wrapt://auth",
            )
            .await
            .unwrap();
        assert_eq!(g.ticket.expose(), "tick");
        assert_eq!(g.access_token.as_ref().unwrap().expose(), "hrn_pat_x");
        assert_eq!(g.token_expires_in, Some(7_776_000));
        assert_eq!(g.scope.as_deref(), Some("tasks:read notes:read"));
        assert!(!format!("{g:?}").contains("hrn_pat_x"));
        assert!(!format!("{g:?}").contains("tick\""));
        let req = rx.recv().unwrap();
        let lower = req.split("\r\n\r\n").next().unwrap().to_ascii_lowercase();
        assert!(
            req.starts_with("POST /auth/desktop/token HTTP/1.1"),
            "{req}"
        );
        assert!(lower.contains("content-type: application/x-www-form-urlencoded"));
        assert!(!lower.contains("authorization"));
        assert!(!lower.contains("cookie"));
        assert!(req.ends_with("grant_type=authorization_code&code=c0de&code_verifier=v3rifier&redirect_uri=wrapt%3A%2F%2Fauth"), "{req}");
    }

    #[tokio::test]
    async fn step_up_answer_has_no_token() {
        let (o, _rx) = serve(http(
            "200 OK",
            "",
            r#"{"ticket":"tick","expires_in":60,"token_type":"bearer"}"#,
        ));
        let g = api()
            .exchange_code(
                &o,
                &Secret::new("c".into()),
                &Secret::new("v".into()),
                "wrapt://auth",
            )
            .await
            .unwrap();
        assert!(g.access_token.is_none() && g.token_expires_in.is_none() && g.scope.is_none());
    }

    #[tokio::test]
    async fn invalid_grant_is_mapped() {
        let (o, _rx) = serve(http("400 Bad Request", "", r#"{"error":"invalid_grant"}"#));
        assert!(matches!(
            api()
                .exchange_code(
                    &o,
                    &Secret::new("c".into()),
                    &Secret::new("v".into()),
                    "wrapt://auth"
                )
                .await,
            Err(ApiError::InvalidGrant)
        ));
    }

    #[tokio::test]
    async fn other_oauth_errors_are_rejected_generically() {
        let (o, _rx) = serve(http(
            "400 Bad Request",
            "",
            r#"{"error":"invalid_request"}"#,
        ));
        assert!(matches!(
            api()
                .exchange_code(
                    &o,
                    &Secret::new("c".into()),
                    &Secret::new("v".into()),
                    "wrapt://auth"
                )
                .await,
            Err(ApiError::Rejected)
        ));
        let (o, _rx) = serve(http(
            "403 Forbidden",
            "",
            r#"{"error":"onboarding_required"}"#,
        ));
        assert!(matches!(
            api()
                .exchange_code(
                    &o,
                    &Secret::new("c".into()),
                    &Secret::new("v".into()),
                    "wrapt://auth"
                )
                .await,
            Err(ApiError::Rejected)
        ));
    }

    #[tokio::test]
    async fn token_redirect_is_not_followed() {
        let (o, _rx) = serve(http(
            "307 Temporary Redirect",
            "location: http://127.0.0.1:1/x\r\n",
            "",
        ));
        assert!(matches!(
            api()
                .exchange_code(
                    &o,
                    &Secret::new("c".into()),
                    &Secret::new("v".into()),
                    "wrapt://auth"
                )
                .await,
            Err(ApiError::Status(307))
        ));
    }

    #[tokio::test]
    async fn token_answer_without_ticket_is_malformed() {
        let (o, _rx) = serve(http("200 OK", "", r#"{"access_token":"x"}"#));
        assert!(matches!(
            api()
                .exchange_code(
                    &o,
                    &Secret::new("c".into()),
                    &Secret::new("v".into()),
                    "wrapt://auth"
                )
                .await,
            Err(ApiError::Malformed)
        ));
    }

    // --- the session script ---

    fn script(ticket: &str, binding: &str, dest: Option<&str>) -> Result<String, ScriptError> {
        session_script(
            &Secret::new(ticket.into()),
            &Secret::new(binding.into()),
            dest,
        )
    }

    #[test]
    fn script_posts_json_with_same_origin_credentials() {
        let s = script("tick", "bind", None).unwrap();
        assert!(s.contains("fetch('/auth/desktop/session'"));
        assert!(s.contains("method:'POST'"));
        assert!(s.contains("credentials:'same-origin'"));
        assert!(s.contains("'Content-Type':'application/json'"));
        assert!(s.contains("JSON.stringify({ticket:\"tick\",binding:\"bind\"})"));
        assert!(s.contains("r.ok"));
        assert!(s.contains("location.assign"));
        assert!(s.contains("j.redirect"));
        assert!(s.contains("const d=null;"));
    }

    #[test]
    fn script_escapes_hostile_values() {
        let evil = "a\"+alert(1)+\"\\</script>\u{2028}\n'";
        let s = script(evil, evil, Some("/x")).unwrap();
        assert!(!s.contains("</script>"));
        assert!(!s.contains('\n'));
        assert!(!s.contains('\u{2028}'));
        // The only quotes that open a ticket literal are escaped inside it.
        assert!(
            s.contains(r#"ticket:"a\"+alert(1)+\"\\\u003c/script\u003e\u2028\n'""#),
            "{s}"
        );
    }

    #[test]
    fn script_destination_must_be_a_safe_path() {
        assert!(
            script("t", "b", Some("/r/T-1?x=1#f"))
                .unwrap()
                .contains(r#"const d="/r/T-1?x=1#f";"#)
        );
        for bad in [
            "//evil.example",
            "https://evil.example",
            "x",
            "/a/../b",
            "/\\evil",
        ] {
            assert_eq!(
                script("t", "b", Some(bad)),
                Err(ScriptError::Destination),
                "{bad}"
            );
        }
    }

    #[test]
    fn script_validates_the_redirect_at_run_time() {
        let s = script("t", "b", None).unwrap();
        assert!(s.contains("typeof p!=='string'"));
        assert!(s.contains("p.charAt(0)!=='/'"));
        assert!(s.contains("p.charAt(1)==='/'"));
        assert!(s.contains(r"p.charAt(1)==='\\'"));
    }

    #[test]
    fn script_never_logs_or_exposes_secrets_beyond_the_body() {
        let s = script("TICKETVALUE", "BINDINGVALUE", None).unwrap();
        assert_eq!(s.matches("TICKETVALUE").count(), 1);
        assert_eq!(s.matches("BINDINGVALUE").count(), 1);
        assert!(!s.contains("console."));
    }
}

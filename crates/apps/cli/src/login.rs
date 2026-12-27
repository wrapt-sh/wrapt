//! `auth login`: RFC 8252 loopback with PKCE against the server's CLI consent page (ADR-0009,
//! plan D7). The browser belongs to the public origin named by the server's metadata document;
//! the code is exchanged with the API base the CLI was given.

use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use url::Url;

use crate::config::{Browser, Server};
use crate::exit::CliError;
use crate::http::{plain_client, send};
use crate::store::Secret;

/// How long one connection on the loopback port may take to send its request line.
const CONNECTION_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_REQUEST_BYTES: usize = 16 * 1024;

fn random_b64(bytes: usize) -> Result<String, CliError> {
    let mut buf = vec![0_u8; bytes];
    getrandom::fill(&mut buf)
        .map_err(|e| CliError::failure(format!("no source of randomness: {e}")))?;
    Ok(URL_SAFE_NO_PAD.encode(buf))
}

/// The S256 challenge of a verifier.
#[must_use]
pub fn challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

/// What the loopback received.
#[derive(Debug)]
enum Callback {
    Code(Secret),
    Denied(String),
    WrongState,
}

/// The authorization request: the URL for the browser and the secrets to finish with.
struct Pending {
    url: Url,
    redirect_uri: String,
    verifier: Secret,
    state: String,
}

fn failure(exit: u8, code: &str, message: &str, hint: Option<&str>) -> CliError {
    CliError::with_exit(exit, code, message, hint)
}

async fn discover(server: &Server) -> Result<(Url, String), CliError> {
    let client = plain_client()?;
    let url = server.join("/.well-known/oauth-authorization-server")?;
    let (status, body) = send(client.get(url)).await?;
    let doc: Option<Value> = serde_json::from_slice(&body).ok();
    let (true, Some(doc)) = ((200..300).contains(&status), doc) else {
        return Err(failure(
            1,
            "login_unavailable",
            &format!(
                "the server at {} does not offer CLI login (answered {status})",
                server.origin
            ),
            Some("Check --server, or set WRAPT_TOKEN with a personal access token."),
        ));
    };
    let field = |name: &str| doc.get(name).and_then(Value::as_str).map(str::to_owned);
    let authorization = field("authorization_endpoint").and_then(|u| Url::parse(&u).ok());
    let token = field("token_endpoint").and_then(|u| Url::parse(&u).ok());
    match (authorization, token) {
        (Some(authorization), Some(token)) => Ok((authorization, token.path().to_owned())),
        _ => Err(failure(
            1,
            "login_unavailable",
            "the server's metadata document names no authorization and token endpoints",
            None,
        )),
    }
}

fn pending(authorization: &Url, port: u16) -> Result<Pending, CliError> {
    let verifier = random_b64(32)?;
    let state = random_b64(16)?;
    let redirect_uri = format!("http://127.0.0.1:{port}/callback");
    let mut url = authorization.clone();
    url.query_pairs_mut()
        .append_pair("response_type", "code")
        .append_pair("redirect_uri", &redirect_uri)
        .append_pair("state", &state)
        .append_pair("code_challenge", &challenge(&verifier))
        .append_pair("code_challenge_method", "S256");
    Ok(Pending {
        url,
        redirect_uri,
        verifier: Secret::new(verifier),
        state,
    })
}

const PAGE: &str = "<!doctype html><meta charset=utf-8><title>Wrapt CLI</title>\
<body style=\"font-family:sans-serif;max-width:32em;margin:4em auto\">";

async fn respond(stream: &mut TcpStream, status: &str, message: &str) {
    let body = format!("{PAGE}<p>{message}</p></body>");
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n\
         Cache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\n\r\n",
        body.len()
    );
    // The browser may already be gone; there is nobody to tell.
    let _ = stream.write_all(head.as_bytes()).await;
    let _ = stream.write_all(body.as_bytes()).await;
    let _ = stream.shutdown().await;
}

/// Reads one request line and answers it; reports `/callback` requests.
async fn handle(mut stream: TcpStream, expected_state: String, tx: mpsc::Sender<Callback>) {
    let mut buf = Vec::new();
    let read = async {
        let mut chunk = [0_u8; 1024];
        while buf.len() < MAX_REQUEST_BYTES && !buf.windows(2).any(|w| w == b"\r\n") {
            match stream.read(&mut chunk).await {
                Ok(0) | Err(_) => break,
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
            }
        }
    };
    if tokio::time::timeout(CONNECTION_TIMEOUT, read)
        .await
        .is_err()
    {
        return;
    }
    let text = String::from_utf8_lossy(&buf);
    let line = text.lines().next().unwrap_or_default();
    let mut parts = line.split_whitespace();
    let (method, target) = (
        parts.next().unwrap_or_default(),
        parts.next().unwrap_or_default(),
    );
    let Ok(url) = Url::parse(&format!("http://127.0.0.1{target}")) else {
        respond(&mut stream, "400 Bad Request", "Bad request.").await;
        return;
    };
    if method != "GET" || url.path() != "/callback" {
        respond(&mut stream, "404 Not Found", "Not found.").await;
        return;
    }
    let query = |name: &str| {
        url.query_pairs()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.into_owned())
    };
    let outcome = if query("state").as_deref() != Some(expected_state.as_str()) {
        respond(
            &mut stream,
            "400 Bad Request",
            "This sign-in does not belong to the running command. Go back to the terminal.",
        )
        .await;
        Callback::WrongState
    } else if let Some(error) = query("error") {
        respond(
            &mut stream,
            "200 OK",
            "Access was denied. You can close this tab.",
        )
        .await;
        Callback::Denied(error)
    } else if let Some(code) = query("code") {
        respond(
            &mut stream,
            "200 OK",
            "You are signed in to the Wrapt CLI. You can close this tab.",
        )
        .await;
        Callback::Code(Secret::new(code))
    } else {
        respond(&mut stream, "400 Bad Request", "Bad request.").await;
        return;
    };
    // The command may have finished already.
    let _ = tx.send(outcome).await;
}

async fn wait_for_callback(listener: TcpListener, state: &str) -> Callback {
    let (tx, mut rx) = mpsc::channel(4);
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                if let Ok((stream, _)) = accepted {
                    tokio::spawn(handle(stream, state.to_owned(), tx.clone()));
                }
            }
            outcome = rx.recv() => {
                if let Some(outcome) = outcome {
                    return outcome;
                }
            }
        }
    }
}

async fn exchange(
    server: &Server,
    token_path: &str,
    pending: &Pending,
    code: &Secret,
) -> Result<Secret, CliError> {
    let body = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("grant_type", "authorization_code")
        .append_pair("code", code.expose())
        .append_pair("code_verifier", pending.verifier.expose())
        .append_pair("redirect_uri", &pending.redirect_uri)
        .finish();
    let client = plain_client()?;
    let request = client
        .post(server.join(token_path)?)
        .header("Content-Type", "application/x-www-form-urlencoded")
        .header("Accept", "application/json")
        .body(body);
    let (status, bytes) = send(request).await?;
    let doc: Option<Value> = serde_json::from_slice(&bytes).ok();
    if status == 200
        && let Some(token) = doc
            .as_ref()
            .and_then(|d| d.get("access_token"))
            .and_then(Value::as_str)
    {
        return Ok(Secret::new(token));
    }
    // RFC 6749 section 5.2 errors carry `error`, never a secret.
    let reason = doc
        .as_ref()
        .and_then(|d| d.get("error"))
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    Err(failure(
        if status >= 500 { 1 } else { 3 },
        "login_failed",
        &format!("the server refused the sign-in code (HTTP {status}, {reason})"),
        Some("Run `wrapt auth login` again."),
    ))
}

/// What `login` needs from the command.
pub struct LoginOptions<'a> {
    /// The API base.
    pub server: &'a Server,
    /// Print the URL instead of opening the browser.
    pub no_browser: bool,
    /// How long to wait for the browser.
    pub timeout: Duration,
    /// Opens the URL.
    pub browser: &'a dyn Browser,
}

/// Runs the login and returns the new token. `announce` receives the text meant for the user
/// (the URL to open), `fallback` is `true` when the browser could not be started or was not
/// wanted.
///
/// # Errors
/// [`CliError`]: exit 3 when the sign-in is refused, denied, mismatched or times out; exit 1
/// for network and server failures.
pub async fn login(
    options: &LoginOptions<'_>,
    announce: &mut (dyn FnMut(&str, bool) + Send),
) -> Result<Secret, CliError> {
    let (authorization, token_path) = discover(options.server).await?;
    let listener = TcpListener::bind(("127.0.0.1", 0))
        .await
        .map_err(|e| CliError::failure(format!("cannot listen on the loopback interface: {e}")))?;
    let port = listener
        .local_addr()
        .map_err(|e| CliError::failure(format!("cannot read the loopback port: {e}")))?
        .port();
    let pending = pending(&authorization, port)?;

    let mut shown = options.no_browser;
    if !options.no_browser && options.browser.open(pending.url.as_str()).is_err() {
        shown = true;
    }
    announce(pending.url.as_str(), shown);

    let outcome =
        tokio::time::timeout(options.timeout, wait_for_callback(listener, &pending.state)).await;
    match outcome {
        Err(_) => Err(failure(
            3,
            "login_timeout",
            "no sign-in arrived before the timeout",
            Some("Run `wrapt auth login` again."),
        )),
        Ok(Callback::WrongState) => Err(failure(
            3,
            "login_failed",
            "the callback did not carry this command's state; the sign-in was ignored",
            Some("Run `wrapt auth login` again."),
        )),
        Ok(Callback::Denied(error)) => Err(failure(
            3,
            "login_denied",
            &format!("the sign-in was not granted ({error})"),
            None,
        )),
        Ok(Callback::Code(code)) => exchange(options.server, &token_path, &pending, &code).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_challenge_is_rfc_7636_s256() {
        // The example of RFC 7636 appendix B.
        assert_eq!(
            challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[test]
    fn random_values_have_the_lengths_the_server_checks() {
        // 32 bytes -> 43 characters, 16 bytes -> 22 (state: 16 to 128).
        assert_eq!(random_b64(32).unwrap().len(), 43);
        assert_eq!(random_b64(16).unwrap().len(), 22);
    }
}

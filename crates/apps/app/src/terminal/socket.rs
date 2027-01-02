//! `GET /api/v1/terminal/console`: a browser's terminal WebSocket, passed on to the gateway the
//! server runs.
//!
//! The server decides who comes in: the page must be Wrapt's own (`Origin`), the caller must have
//! a person's session, and the ticket must be that person's. The gateway then checks the ticket,
//! which is good for one use within a minute, and the person's access to the thread, which it
//! checks again every 20 seconds.
//!
//! After the handshake the server only passes bytes on, one fixed buffer in each direction: what
//! the other side does not take yet is not read, so a terminal that prints without end waits for
//! its reader. The gateway limits the size of a message.
//!
//! A terminal ends with the session it was opened with, when either side goes, when the browser was
//! silent for [`SILENCE`] although the gateway pings it every 30 seconds, and when the gateway took
//! nothing from the browser for as long. Nothing in an answer says where the gateway is.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::header::{
    CONNECTION, HOST, HeaderMap, HeaderName, ORIGIN, SEC_WEBSOCKET_ACCEPT, SEC_WEBSOCKET_KEY,
    SEC_WEBSOCKET_PROTOCOL, SEC_WEBSOCKET_VERSION, UPGRADE,
};
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hyper_util::rt::TokioIo;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::broadcast;
use uuid::Uuid;
use wrapt_console::ManagedGateway;
use wrapt_core::auth::Authenticator;
use wrapt_core::principal::PrincipalKind;
use wrapt_realtime::RealtimeConfig;
use wrapt_realtime::handshake::{AuthEnd, AuthSession, RecheckBus, RecheckTarget, credentials};

/// The path the WebSocket base of a ticket has; the browser adds `/console`.
pub const BASE: &str = "/api/v1/terminal";

/// The buffer of one direction of one terminal.
const BUFFER: usize = 16 * 1024;

/// How long a browser may be silent. The gateway pings every 30 seconds and a browser answers by
/// itself, so a silent one is gone: its place must not count against the person's limit.
pub const SILENCE: Duration = Duration::from_secs(120);

/// How long the gateway may take to answer a handshake.
const HANDSHAKE: Duration = Duration::from_secs(10);

/// How long the last bytes may take to reach a browser after the gateway has ended.
const LAST_BYTES: Duration = Duration::from_secs(5);

/// What the route needs.
pub(crate) struct Deps {
    pub gateway: Arc<ManagedGateway>,
    pub authenticator: Arc<dyn Authenticator>,
    pub realtime: RealtimeConfig,
    pub recheck: RecheckBus,
}

/// The route.
pub(crate) fn router(deps: Deps) -> Router {
    Router::new()
        .route(&format!("{BASE}/console"), get(open))
        .with_state(Arc::new(deps))
}

async fn open(State(deps): State<Arc<Deps>>, request: Request) -> Response {
    match connect(&deps, request).await {
        Ok(response) => response,
        Err(status) => status.into_response(),
    }
}

async fn connect(deps: &Deps, mut request: Request) -> Result<Response, StatusCode> {
    let browser = hyper::upgrade::on(&mut request);
    let (parts, _) = request.into_parts();
    // The same check of the page's origin as `/api/v1/ws`, before anything else.
    let credentials = credentials(&parts, &deps.realtime)?;
    if !wants_websocket(&parts.headers) {
        return Err(StatusCode::BAD_REQUEST);
    }
    // Subscribed first: a session that ends during the handshake is not missed.
    let recheck = deps.recheck.subscribe();
    let session = AuthSession::start(
        Arc::clone(&deps.authenticator),
        credentials,
        &deps.realtime.timings,
    )
    .await
    .map_err(|end| match end {
        AuthEnd::Revoked => StatusCode::UNAUTHORIZED,
        AuthEnd::Expired => StatusCode::SERVICE_UNAVAILABLE,
    })?;
    let principal = &session.current().principal;
    let person = principal.user_id;
    let query = parts.uri.query().unwrap_or_default();
    if principal.kind != PrincipalKind::Session
        || principal.onboarding_pending
        || ticket_person(query) != Some(person.as_uuid())
    {
        return Err(StatusCode::FORBIDDEN);
    }
    let place = deps
        .gateway
        .enter(person)
        .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
    let live = deps.gateway.live().ok_or(StatusCode::SERVICE_UNAVAILABLE)?;

    let answer = tokio::time::timeout(HANDSHAKE, handshake(live.browser, query, &parts.headers))
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    if answer.status() != StatusCode::SWITCHING_PROTOCOLS {
        // What the gateway thinks of the handshake, in its own words only where they are meant
        // for the browser.
        return Err(match answer.status() {
            status @ (StatusCode::BAD_REQUEST
            | StatusCode::UNAUTHORIZED
            | StatusCode::FORBIDDEN
            | StatusCode::NOT_FOUND) => status,
            _ => StatusCode::SERVICE_UNAVAILABLE,
        });
    }
    let mut response = Response::new(Body::empty());
    *response.status_mut() = StatusCode::SWITCHING_PROTOCOLS;
    let headers = response.headers_mut();
    headers.insert(CONNECTION, HeaderValue::from_static("upgrade"));
    headers.insert(UPGRADE, HeaderValue::from_static("websocket"));
    for name in [SEC_WEBSOCKET_ACCEPT, SEC_WEBSOCKET_PROTOCOL] {
        if let Some(value) = answer.headers().get(&name) {
            headers.insert(name, value.clone());
        }
    }
    tokio::spawn(async move {
        let _place = place;
        let Ok((browser, gateway)) = tokio::try_join!(browser, hyper::upgrade::on(answer)) else {
            return;
        };
        let ended = session_ended(session, recheck, person.as_uuid());
        pass(TokioIo::new(browser), TokioIo::new(gateway), ended, SILENCE).await;
    });
    Ok(response)
}

pub(crate) fn wants_websocket(headers: &HeaderMap) -> bool {
    headers
        .get(UPGRADE)
        .is_some_and(|v| v.as_bytes().eq_ignore_ascii_case(b"websocket"))
        && headers.contains_key(SEC_WEBSOCKET_KEY)
}

/// Whose ticket the query carries, as the ticket says. That it says the truth is the gateway's
/// check; here it must be the person of the session.
fn ticket_person(query: &str) -> Option<Uuid> {
    #[derive(serde::Deserialize)]
    struct Claims {
        sub: Uuid,
    }
    let ticket = query
        .split('&')
        .find_map(|pair| pair.strip_prefix("ticket="))?;
    let claims = URL_SAFE_NO_PAD.decode(ticket.split('.').nth(1)?).ok()?;
    serde_json::from_slice::<Claims>(&claims)
        .ok()
        .map(|claims| claims.sub)
}

/// The browser's handshake, made again with the gateway. Only what belongs to the handshake goes
/// along: no cookie and no other header.
async fn handshake(
    gateway: std::net::SocketAddr,
    query: &str,
    from: &HeaderMap,
) -> Result<axum::http::Response<hyper::body::Incoming>, Box<dyn std::error::Error + Send + Sync>> {
    const PASSED: [HeaderName; 4] = [
        SEC_WEBSOCKET_KEY,
        SEC_WEBSOCKET_VERSION,
        SEC_WEBSOCKET_PROTOCOL,
        ORIGIN,
    ];
    let stream = tokio::net::TcpStream::connect(gateway).await?;
    stream.set_nodelay(true)?;
    let (mut sender, connection) =
        hyper::client::conn::http1::handshake::<_, Body>(TokioIo::new(stream)).await?;
    tokio::spawn(connection.with_upgrades());
    let mut request = Request::get(format!("/console?{query}"))
        .header(HOST, gateway.to_string())
        .header(CONNECTION, "upgrade")
        .header(UPGRADE, "websocket")
        .body(Body::empty())?;
    for name in PASSED {
        if let Some(value) = from.get(&name) {
            request.headers_mut().insert(name, value.clone());
        }
    }
    Ok(sender.send_request(request).await?)
}

/// Ends when the session a connection was opened with is over: at a sign-out or a revoked session
/// at once, and otherwise as `/api/v1/ws` finds out.
pub(crate) async fn session_ended(
    mut session: AuthSession,
    mut recheck: broadcast::Receiver<RecheckTarget>,
    person: Uuid,
) {
    let mut ticker = session.ticker();
    loop {
        let deadline = session.deadline();
        tokio::select! {
            biased;
            () = tokio::time::sleep_until(deadline) => return,
            _ = ticker.tick() => {}
            target = recheck.recv() => match target {
                Ok(RecheckTarget::User(user)) if user != person => continue,
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                // The server stops, and the gateway with it.
                Err(broadcast::error::RecvError::Closed) => return,
            }
        }
        if session.recheck().await.is_err() {
            return;
        }
    }
}

/// Passes the bytes between `browser` and `gateway` until `ended`, until either is gone, until the
/// browser was silent for `silence`, or until the gateway took nothing from it for as long.
pub async fn pass<B, G>(browser: B, gateway: G, ended: impl Future<Output = ()>, silence: Duration)
where
    B: AsyncRead + AsyncWrite + Unpin,
    G: AsyncRead + AsyncWrite + Unpin,
{
    let (mut from_browser, mut to_browser) = tokio::io::split(browser);
    let (mut from_gateway, mut to_gateway) = tokio::io::split(gateway);
    tokio::select! {
        biased;
        () = ended => return,
        () = copy(&mut from_browser, &mut to_gateway, Some(silence)) => return,
        // No limit here: a browser that takes nothing gets no ping either, and so falls silent.
        () = copy(&mut from_gateway, &mut to_browser, None) => {}
    }
    // The gateway has said its last word. The browser gets it, and hangs up itself.
    let _ = tokio::time::timeout(LAST_BYTES, async {
        let _ = to_browser.shutdown().await;
        let mut rest = [0_u8; 1024];
        while from_browser.read(&mut rest).await.is_ok_and(|n| n > 0) {}
    })
    .await;
}

/// Copies until the end, an error, or a read or a write that takes longer than `limit`.
async fn copy(
    from: &mut (impl AsyncRead + Unpin),
    to: &mut (impl AsyncWrite + Unpin),
    limit: Option<Duration>,
) {
    let mut buffer = vec![0_u8; BUFFER];
    while let Some(n) = within(limit, from.read(&mut buffer)).await
        && n > 0
    {
        let write = async {
            to.write_all(&buffer[..n]).await?;
            to.flush().await
        };
        if within(limit, write).await.is_none() {
            return;
        }
    }
}

/// What `step` gave, unless it failed or took longer than `limit`.
async fn within<T>(
    limit: Option<Duration>,
    step: impl Future<Output = std::io::Result<T>>,
) -> Option<T> {
    match limit {
        Some(limit) => tokio::time::timeout(limit, step).await.ok()?.ok(),
        None => step.await.ok(),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use tokio::io::duplex;
    use wrapt_console::{NoRoom, TerminalLimits};
    use wrapt_core::id::UserId;

    /// The size of the pipes that stand in for the network.
    const PIPE: usize = 64 * 1024;

    /// Writes until the other side takes no more for a second, and says how much it took.
    async fn flood(to: &mut (impl AsyncWrite + Unpin)) -> usize {
        let mut taken = 0;
        let some = [b'x'; 1024];
        while let Ok(Ok(n)) = tokio::time::timeout(Duration::from_secs(1), to.write(&some)).await {
            taken += n;
        }
        taken
    }

    /// Output without end for a browser that does not read: the server takes what its buffer
    /// holds and no more, and what the person types still goes through.
    #[tokio::test(start_paused = true)]
    async fn what_a_browser_does_not_take_is_not_read() {
        let (browser, mut page) = duplex(PIPE);
        let (gateway, mut program) = duplex(PIPE);
        tokio::spawn(pass(browser, gateway, std::future::pending(), SILENCE));
        let taken = flood(&mut program).await;
        assert!(taken <= 2 * PIPE + BUFFER, "{taken} bytes are on their way");
        page.write_all(b"\x03").await.unwrap();
        let mut typed = [0_u8; 1];
        program.read_exact(&mut typed).await.unwrap();
        assert_eq!(&typed, b"\x03");
        // Everything arrives, in order, once the browser reads again.
        let mut read = vec![0_u8; taken];
        page.read_exact(&mut read).await.unwrap();
    }

    /// The same the other way round. A gateway that takes nothing any more ends the terminal, and
    /// the person's place is free again.
    #[tokio::test(start_paused = true)]
    async fn what_the_gateway_does_not_take_is_not_read() {
        let person = UserId::from_uuid(Uuid::from_u128(7));
        let one = TerminalLimits {
            per_person: 1,
            total: 1,
        };
        let places = ManagedGateway::new("wss://wrapt.example", one);
        let place = places.enter(person).unwrap();
        let (browser, mut page) = duplex(PIPE);
        let (gateway, _program) = duplex(PIPE);
        let passing = tokio::spawn(async move {
            let _place = place;
            pass(browser, gateway, std::future::pending(), SILENCE).await;
        });
        let taken = flood(&mut page).await;
        assert!(taken <= 2 * PIPE + BUFFER, "{taken} bytes are on their way");
        assert_eq!(places.room(person), Err(NoRoom::Person(1)));
        tokio::time::timeout(SILENCE + Duration::from_secs(1), passing)
            .await
            .expect("the terminal ends")
            .unwrap();
        assert_eq!(places.room(person), Ok(()));
    }

    #[tokio::test(start_paused = true)]
    async fn the_end_of_the_session_ends_a_terminal_that_nobody_reads() {
        let (browser, _page) = duplex(PIPE);
        let (gateway, mut program) = duplex(PIPE);
        let (end, ended) = tokio::sync::oneshot::channel::<()>();
        let passing = tokio::spawn(async move {
            let ended = async {
                let _ = ended.await;
            };
            pass(browser, gateway, ended, SILENCE).await;
        });
        flood(&mut program).await;
        end.send(()).unwrap();
        passing.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn a_silent_browser_is_gone() {
        let (browser, mut page) = duplex(PIPE);
        let (gateway, _program) = duplex(PIPE);
        let passing = tokio::spawn(pass(browser, gateway, std::future::pending(), SILENCE));
        for _ in 0..5 {
            tokio::time::sleep(SILENCE - Duration::from_secs(1)).await;
            page.write_all(b"pong").await.unwrap();
        }
        assert!(!passing.is_finished());
        tokio::time::timeout(SILENCE + Duration::from_secs(1), passing)
            .await
            .unwrap()
            .unwrap();
    }

    /// The gateway's last words, which say why it ended, reach the browser.
    #[tokio::test(start_paused = true)]
    async fn the_last_bytes_arrive() {
        let (browser, mut page) = duplex(PIPE);
        let (gateway, mut program) = duplex(PIPE);
        let passing = tokio::spawn(pass(browser, gateway, std::future::pending(), SILENCE));
        program.write_all(b"restart").await.unwrap();
        drop(program);
        let mut last = Vec::new();
        page.read_to_end(&mut last).await.unwrap();
        assert_eq!(last, b"restart");
        drop(page);
        passing.await.unwrap();
    }

    #[test]
    fn the_person_of_a_ticket_is_read_from_its_claims() {
        let person = Uuid::from_u128(7);
        let claims = URL_SAFE_NO_PAD.encode(format!(r#"{{"sub":"{person}","knd":"console"}}"#));
        assert_eq!(
            ticket_person(&format!("a=1&ticket=head.{claims}.signature")),
            Some(person)
        );
        for query in [
            "",
            "ticket=",
            "ticket=a.b.c",
            "ticket=x",
            "my_ticket=head.x.y",
        ] {
            assert_eq!(ticket_person(query), None, "{query}");
        }
    }
}

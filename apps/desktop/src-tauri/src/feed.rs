//! The notification transport: WebSocket frames (ADR-0005) and the Inbox REST reads. No Tauri
//! types.
//!
//! [`Connector`]/[`Feed`] and [`Inbox`] are the seams the watcher is generic over; the real
//! implementations ([`WsConnector`], [`ReqwestInbox`]) use rustls, and the bearer token is sent
//! only in the handshake or request header, never in a frame, a URL, a `Debug` or an error.

use std::future::Future;
use std::time::Duration;

use serde::Deserialize;
use url::Url;

use crate::origin::Origin;
use crate::pkce::Secret;
use crate::reconcile::PAGE_LIMIT;

/// The subscription id of `user:me`.
const SUB_ID: &str = "s1";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
/// The largest REST body read.
const MAX_BODY: usize = 8 * 1024 * 1024;
/// The notification title read: a short, bounded answer (OS3i-2).
const TITLE_TIMEOUT: Duration = Duration::from_secs(3);
const TITLE_LIMIT: usize = 4 * 1024;

// ---------------------------------------------------------------- frames

/// A server frame the watcher cares about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Frame {
    Welcome,
    /// An `inbox.item.*` notice (created, done, snoozed, resolved or reopened).
    Notify {
        kind: String,
    },
    /// Reconcile without reconnecting (scoped to `user:me` or unscoped, any reason).
    Resync,
    /// The server asks for a reconnect after `after_ms`.
    Reconnect {
        after_ms: u64,
    },
    System,
    Error {
        code: String,
    },
    Pong,
}

#[derive(Deserialize)]
struct RawFrame {
    t: String,
    kind: Option<String>,
    after_ms: Option<serde_json::Value>,
    subs: Option<Vec<String>>,
    code: Option<String>,
}

const INBOX_KINDS: [&str; 5] = [
    "inbox.item.created",
    "inbox.item.done",
    "inbox.item.snoozed",
    "inbox.item.resolved",
    "inbox.item.reopened",
];

/// Parses a text frame; malformed, unknown and uninteresting frames give `None`.
#[must_use]
pub fn parse_frame(text: &str) -> Option<Frame> {
    let raw: RawFrame = serde_json::from_str(text).ok()?;
    match raw.t.as_str() {
        "welcome" => Some(Frame::Welcome),
        "pong" => Some(Frame::Pong),
        "system" => Some(Frame::System),
        "notify" => {
            let kind = raw.kind?;
            INBOX_KINDS
                .contains(&kind.as_str())
                .then_some(Frame::Notify { kind })
        }
        "reconnect" => {
            let after_ms = raw.after_ms?.as_u64()?;
            Some(Frame::Reconnect { after_ms })
        }
        "resync" => match raw.subs {
            Some(subs) if !subs.is_empty() && !subs.iter().any(|s| s == SUB_ID) => None,
            _ => Some(Frame::Resync),
        },
        "error" => Some(Frame::Error {
            code: raw.code.unwrap_or_default(),
        }),
        _ => None,
    }
}

/// The first client frame: subscribe to `user:me`.
#[must_use]
pub fn hello_frame(client: &str) -> String {
    serde_json::json!({
        "t": "hello",
        "client": client,
        "subs": [{ "id": SUB_ID, "topic": "user:me" }],
    })
    .to_string()
}

/// The application-level keep-alive.
#[must_use]
pub fn ping_frame() -> String {
    r#"{"t":"ping"}"#.to_owned()
}

// ---------------------------------------------------------------- the socket seam

/// What the socket produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    Frame(Frame),
    /// The socket ended; the close code when there was one.
    Closed(Option<u16>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum FeedError {
    #[error("could not open the notification socket")]
    Connect,
    #[error("the instance refused the token")]
    Unauthorized,
    #[error("the notification socket is closed")]
    Closed,
    #[error("could not send on the notification socket")]
    Send,
}

/// What a connector needs: the URL and the bearer. `Debug` never shows the token.
pub struct Handshake {
    pub url: String,
    pub bearer: Secret,
}

impl std::fmt::Debug for Handshake {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Handshake")
            .field("url", &self.url)
            .field("bearer", &self.bearer)
            .finish()
    }
}

impl Handshake {
    /// The `Authorization` header value.
    #[must_use]
    pub fn authorization(&self) -> String {
        format!("Bearer {}", self.bearer.expose())
    }
}

/// `wss://host/api/v1/ws` (or `ws://` for a loopback `http` origin).
#[must_use]
pub fn ws_url(origin: &Origin) -> String {
    let base = origin.as_str();
    let rest = base.strip_prefix("https://").map_or_else(
        || format!("ws://{}", base.strip_prefix("http://").unwrap_or(base)),
        |r| format!("wss://{r}"),
    );
    format!("{rest}/api/v1/ws")
}

/// One open socket.
pub trait Feed: Send {
    fn send_text(&mut self, text: String) -> impl Future<Output = Result<(), FeedError>> + Send;
    /// The next interesting frame or the end of the socket. Cancel-safe.
    fn next(&mut self) -> impl Future<Output = Event> + Send;
}

/// Opens sockets.
pub trait Connector: Send + Sync {
    type Conn: Feed;
    fn connect(
        &self,
        handshake: &Handshake,
    ) -> impl Future<Output = Result<Self::Conn, FeedError>> + Send;
}

/// Connects with the bearer (handshake header only) and sends the `hello`.
///
/// # Errors
/// [`FeedError`] from the connector or the `hello` send.
pub async fn open<C: Connector>(
    connector: &C,
    origin: &Origin,
    token: &Secret,
    client: &str,
) -> Result<C::Conn, FeedError> {
    let handshake = Handshake {
        url: ws_url(origin),
        bearer: Secret::new(token.expose().to_owned()),
    };
    let mut conn = connector.connect(&handshake).await?;
    conn.send_text(hello_frame(client)).await?;
    Ok(conn)
}

/// The real socket, over tokio-tungstenite with rustls. No `Origin` header is sent.
#[derive(Debug, Default, Clone, Copy)]
pub struct WsConnector;

/// A connected [`WsConnector`] socket.
pub struct WsConn {
    stream: tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
}

impl Connector for WsConnector {
    type Conn = WsConn;

    async fn connect(&self, handshake: &Handshake) -> Result<WsConn, FeedError> {
        use tokio_tungstenite::tungstenite::client::IntoClientRequest;
        use tokio_tungstenite::tungstenite::http::HeaderValue;

        let mut request = handshake
            .url
            .as_str()
            .into_client_request()
            .map_err(|_| FeedError::Connect)?;
        let mut value =
            HeaderValue::from_str(&handshake.authorization()).map_err(|_| FeedError::Connect)?;
        value.set_sensitive(true);
        request.headers_mut().insert("authorization", value);
        let connected =
            tokio::time::timeout(CONNECT_TIMEOUT, tokio_tungstenite::connect_async(request)).await;
        match connected {
            Ok(Ok((stream, _))) => Ok(WsConn { stream }),
            Ok(Err(tokio_tungstenite::tungstenite::Error::Http(response)))
                if matches!(response.status().as_u16(), 401 | 403) =>
            {
                Err(FeedError::Unauthorized)
            }
            _ => Err(FeedError::Connect),
        }
    }
}

impl Feed for WsConn {
    async fn send_text(&mut self, text: String) -> Result<(), FeedError> {
        use futures_util::SinkExt;
        use tokio_tungstenite::tungstenite::Message;
        self.stream
            .send(Message::text(text))
            .await
            .map_err(|_| FeedError::Send)
    }

    async fn next(&mut self) -> Event {
        use futures_util::StreamExt;
        use tokio_tungstenite::tungstenite::Message;
        loop {
            match self.stream.next().await {
                Some(Ok(Message::Text(text))) => {
                    if let Some(frame) = parse_frame(text.as_str()) {
                        return Event::Frame(frame);
                    }
                }
                Some(Ok(Message::Close(frame))) => {
                    return Event::Closed(frame.map(|f| u16::from(f.code)));
                }
                Some(Ok(_)) => {}
                Some(Err(_)) | None => return Event::Closed(None),
            }
        }
    }
}

// ---------------------------------------------------------------- the Inbox REST reads

/// The lifecycle state of an item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemState {
    Open,
    Snoozed,
    Done,
    Resolved,
    /// A state this client does not know: never notifies.
    #[serde(other)]
    Other,
}

/// The fields of an Inbox item the reconciliation needs. The title and body are deliberately not
/// read.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct InboxItem {
    pub id: String,
    pub state: ItemState,
    #[serde(default)]
    pub seen_at: Option<String>,
    #[serde(default)]
    pub overflow: bool,
    #[serde(default)]
    pub subject_ref: Option<String>,
    /// RFC 3339.
    pub created_at: String,
    #[serde(default)]
    pub group_key: Option<String>,
}

/// One page of `GET /api/v1/inbox/items`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct InboxPage {
    pub items: Vec<InboxItem>,
    #[serde(default)]
    pub next_cursor: Option<String>,
}

/// The two counts the shell reads of `GET /api/v1/inbox/counts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct InboxCounts {
    pub all: i64,
    pub unread: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum InboxError {
    #[error("the instance refused the token")]
    Unauthorized,
    #[error("the Inbox could not be read")]
    Unavailable,
    #[error("the Inbox answer was not understood")]
    Malformed,
}

/// Reads the Inbox of one instance as the desktop PAT's person.
pub trait Inbox: Send + Sync {
    /// One page of open items (`tab=all`), newest first as the server orders them.
    fn list(
        &self,
        cursor: Option<&str>,
    ) -> impl Future<Output = Result<InboxPage, InboxError>> + Send;
    fn counts(&self) -> impl Future<Output = Result<InboxCounts, InboxError>> + Send;
    /// The title the server would show for the notification of one item, with the person's
    /// `push_title` setting and the data-class redaction already applied
    /// (`GET /api/v1/inbox/items/{id}/notification`). The default has no reader: callers fall
    /// back to the generic title on any error.
    fn notification_title(
        &self,
        _id: &str,
    ) -> impl Future<Output = Result<String, InboxError>> + Send {
        async { Err(InboxError::Unavailable) }
    }
}

/// # Errors
/// [`InboxError::Malformed`].
pub fn parse_page(body: &str) -> Result<InboxPage, InboxError> {
    serde_json::from_str(body).map_err(|_| InboxError::Malformed)
}

/// # Errors
/// [`InboxError::Malformed`].
pub fn parse_counts(body: &str) -> Result<InboxCounts, InboxError> {
    serde_json::from_str(body).map_err(|_| InboxError::Malformed)
}

/// The list URL; `None` only if the origin cannot be a base (it always can).
#[must_use]
pub fn items_url(origin: &Origin, cursor: Option<&str>) -> Option<Url> {
    let mut url = origin.join("/api/v1/inbox/items")?;
    {
        let mut query = url.query_pairs_mut();
        query.append_pair("tab", "all");
        query.append_pair("limit", &PAGE_LIMIT.to_string());
        if let Some(cursor) = cursor {
            query.append_pair("cursor", cursor);
        }
    }
    Some(url)
}

/// `{"title": "..."}` of the notification route.
///
/// # Errors
/// [`InboxError::Malformed`].
pub fn parse_title(body: &str) -> Result<String, InboxError> {
    // A JSON object only (a derived struct would also accept a sequence).
    match serde_json::from_str::<serde_json::Value>(body) {
        Ok(serde_json::Value::Object(mut o)) => match o.remove("title") {
            Some(serde_json::Value::String(title)) => Ok(title),
            _ => Err(InboxError::Malformed),
        },
        _ => Err(InboxError::Malformed),
    }
}

/// The notification-title URL of one item (the id is one encoded path segment).
#[must_use]
pub fn notification_url(origin: &Origin, item_id: &str) -> Option<Url> {
    let mut url = origin.join("/api/v1/inbox/items")?;
    url.path_segments_mut()
        .ok()?
        .push(item_id)
        .push("notification");
    Some(url)
}

#[must_use]
pub fn counts_url(origin: &Origin) -> Option<Url> {
    origin.join("/api/v1/inbox/counts")
}

/// The real Inbox reads over reqwest (rustls) with the bearer token.
pub struct ReqwestInbox {
    client: reqwest::Client,
    origin: Origin,
    token: Secret,
}

impl std::fmt::Debug for ReqwestInbox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReqwestInbox")
            .field("origin", &self.origin)
            .field("token", &self.token)
            .finish_non_exhaustive()
    }
}

impl ReqwestInbox {
    /// # Errors
    /// [`InboxError::Unavailable`] when the HTTP client cannot be built.
    pub fn new(origin: Origin, token: Secret) -> Result<Self, InboxError> {
        let client = reqwest::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| InboxError::Unavailable)?;
        Ok(Self {
            client,
            origin,
            token,
        })
    }

    async fn get(&self, url: Url) -> Result<String, InboxError> {
        let response = self
            .client
            .get(url)
            .bearer_auth(self.token.expose())
            .header("accept", "application/json")
            .send()
            .await
            .map_err(|_| InboxError::Unavailable)?;
        match response.status().as_u16() {
            200..=299 => {}
            401 | 403 => return Err(InboxError::Unauthorized),
            _ => return Err(InboxError::Unavailable),
        }
        if response
            .content_length()
            .is_some_and(|n| n > MAX_BODY as u64)
        {
            return Err(InboxError::Malformed);
        }
        let text = response.text().await.map_err(|_| InboxError::Unavailable)?;
        if text.len() > MAX_BODY {
            return Err(InboxError::Malformed);
        }
        Ok(text)
    }
}

impl ReqwestInbox {
    /// A bounded read for the title: its own short timeout, a small body, no redirects (the
    /// client never follows them). Any status but 2xx is `Unavailable`: a title failure never
    /// says anything about the token.
    async fn get_title(&self, url: Url) -> Result<String, InboxError> {
        let mut response = self
            .client
            .get(url)
            .timeout(TITLE_TIMEOUT)
            .bearer_auth(self.token.expose())
            .header("accept", "application/json")
            .send()
            .await
            .map_err(|_| InboxError::Unavailable)?;
        if !response.status().is_success() {
            return Err(InboxError::Unavailable);
        }
        if response
            .content_length()
            .is_some_and(|n| n > TITLE_LIMIT as u64)
        {
            return Err(InboxError::Malformed);
        }
        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| InboxError::Unavailable)?
        {
            if body.len() + chunk.len() > TITLE_LIMIT {
                return Err(InboxError::Malformed);
            }
            body.extend_from_slice(&chunk);
        }
        parse_title(&String::from_utf8(body).map_err(|_| InboxError::Malformed)?)
    }
}

impl Inbox for ReqwestInbox {
    async fn notification_title(&self, id: &str) -> Result<String, InboxError> {
        let url = notification_url(&self.origin, id).ok_or(InboxError::Unavailable)?;
        self.get_title(url).await
    }

    async fn list(&self, cursor: Option<&str>) -> Result<InboxPage, InboxError> {
        let url = items_url(&self.origin, cursor).ok_or(InboxError::Unavailable)?;
        parse_page(&self.get(url).await?)
    }

    async fn counts(&self) -> Result<InboxCounts, InboxError> {
        let url = counts_url(&self.origin).ok_or(InboxError::Unavailable)?;
        parse_counts(&self.get(url).await?)
    }
}

// ---------------------------------------------------------------- time

/// Parses an RFC 3339 timestamp (`Z` or an offset, any fraction) to microseconds since the Unix
/// epoch; anything else gives `None`.
#[must_use]
pub fn parse_rfc3339_micros(text: &str) -> Option<i64> {
    let b = text.as_bytes();
    if b.len() < 20
        || b[4] != b'-'
        || b[7] != b'-'
        || !matches!(b[10], b'T' | b't')
        || b[13] != b':'
        || b[16] != b':'
    {
        return None;
    }
    let num = |from: usize, to: usize| -> Option<i64> {
        let part = text.get(from..to)?;
        part.bytes()
            .all(|c| c.is_ascii_digit())
            .then(|| part.parse().ok())?
    };
    let (year, month, day) = (num(0, 4)?, num(5, 7)?, num(8, 10)?);
    let (hour, minute, second) = (num(11, 13)?, num(14, 16)?, num(17, 19)?);
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }
    let mut at = 19;
    let mut micros = 0i64;
    if b[at] == b'.' {
        let start = at + 1;
        let mut end = start;
        while b.get(end).is_some_and(u8::is_ascii_digit) {
            end += 1;
        }
        if end == start {
            return None;
        }
        let mut scale = 100_000i64;
        for digit in &b[start..end.min(start + 6)] {
            micros += i64::from(digit - b'0') * scale;
            scale /= 10;
        }
        at = end;
    }
    let offset_secs = match b.get(at)? {
        b'Z' | b'z' if at + 1 == b.len() => 0,
        sign @ (b'+' | b'-') if at + 6 == b.len() && b[at + 3] == b':' => {
            let h = num(at + 1, at + 3)?;
            let m = num(at + 4, at + 6)?;
            if h > 23 || m > 59 {
                return None;
            }
            let secs = h * 3600 + m * 60;
            if *sign == b'+' { secs } else { -secs }
        }
        _ => return None,
    };
    // Days since 1970-01-01 (Howard Hinnant's civil-from-days, inverted).
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let secs = days * 86_400 + hour * 3600 + minute * 60 + second - offset_secs;
    secs.checked_mul(1_000_000)?.checked_add(micros)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::origin::Origin;
    use crate::pkce::Secret;
    use std::sync::Mutex;

    #[test]
    fn the_hello_subscribes_to_user_me_and_carries_no_token() {
        let text = hello_frame("desktop/0.1.0");
        let v: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(v["t"], "hello");
        assert_eq!(v["subs"][0]["id"], "s1");
        assert_eq!(v["subs"][0]["topic"], "user:me");
        assert_eq!(v["subs"].as_array().unwrap().len(), 1);
        assert!(!text.to_lowercase().contains("bearer"));
    }

    #[test]
    fn the_ping_frame() {
        assert_eq!(ping_frame(), r#"{"t":"ping"}"#);
    }

    #[test]
    fn the_five_inbox_kinds_are_recognised() {
        for kind in ["created", "done", "snoozed", "resolved", "reopened"] {
            let text = format!(r#"{{"t":"notify","sub":"s1","kind":"inbox.item.{kind}"}}"#);
            assert_eq!(
                parse_frame(&text),
                Some(Frame::Notify {
                    kind: format!("inbox.item.{kind}")
                }),
                "{kind}"
            );
        }
    }

    #[test]
    fn a_notice_with_a_ref_and_id_is_still_just_a_notice() {
        let text = r#"{"t":"notify","sub":"s1","kind":"inbox.item.created","ref":"T-1","id":"x"}"#;
        assert!(matches!(parse_frame(text), Some(Frame::Notify { .. })));
    }

    #[test]
    fn other_notice_kinds_are_ignored() {
        for kind in [
            "review.proposal.created",
            "identity.grant.changed",
            "inbox.item.deleted",
            "inbox.item.",
        ] {
            let text = format!(r#"{{"t":"notify","sub":"s1","kind":"{kind}"}}"#);
            assert_eq!(parse_frame(&text), None, "{kind}");
        }
    }

    #[test]
    fn malformed_and_unknown_frames_are_ignored() {
        for text in [
            "",
            "nope",
            "[]",
            "{}",
            r#"{"t":42}"#,
            r#"{"t":"mystery"}"#,
            r#"{"t":"notify"}"#,
            r#"{"t":"change","subs":["s1"]}"#,
            r#"{"t":"reconnect"}"#,
            r#"{"t":"reconnect","after_ms":"x"}"#,
        ] {
            assert_eq!(parse_frame(text), None, "{text:?}");
        }
    }

    #[test]
    fn welcome_pong_and_system_are_recognised() {
        assert_eq!(
            parse_frame(r#"{"t":"welcome","session":"s","feed_seq":3}"#),
            Some(Frame::Welcome)
        );
        assert_eq!(parse_frame(r#"{"t":"pong"}"#), Some(Frame::Pong));
        assert_eq!(
            parse_frame(r#"{"t":"system","kind":"release"}"#),
            Some(Frame::System)
        );
    }

    #[test]
    fn reconnect_surfaces_after_ms() {
        assert_eq!(
            parse_frame(r#"{"t":"reconnect","after_ms":2300}"#),
            Some(Frame::Reconnect { after_ms: 2300 })
        );
    }

    #[test]
    fn resync_for_user_me_or_unscoped_is_recognised_for_any_reason() {
        for text in [
            r#"{"t":"resync","subs":["s1"],"reason":"acl_changed"}"#,
            r#"{"t":"resync","subs":["s1","s9"],"reason":"graph_changed"}"#,
            r#"{"t":"resync","reason":"whatever"}"#,
            r#"{"t":"resync","subs":[]}"#,
        ] {
            assert_eq!(parse_frame(text), Some(Frame::Resync), "{text}");
        }
        assert_eq!(
            parse_frame(r#"{"t":"resync","subs":["s2"],"reason":"x"}"#),
            None
        );
    }

    #[test]
    fn an_error_frame_is_surfaced() {
        assert_eq!(
            parse_frame(r#"{"t":"error","sub":"s1","code":"forbidden"}"#),
            Some(Frame::Error {
                code: "forbidden".to_owned()
            })
        );
        assert_eq!(
            parse_frame(r#"{"t":"error"}"#),
            Some(Frame::Error {
                code: String::new()
            })
        );
    }

    #[test]
    fn the_socket_url_follows_the_origin_scheme() {
        let a = Origin::parse("https://a.example").unwrap();
        assert_eq!(ws_url(&a), "wss://a.example/api/v1/ws");
        let b = Origin::parse("http://localhost:5173").unwrap();
        assert_eq!(ws_url(&b), "ws://localhost:5173/api/v1/ws");
    }

    #[test]
    fn the_handshake_debug_never_shows_the_token() {
        let h = Handshake {
            url: "wss://a.example/api/v1/ws".to_owned(),
            bearer: Secret::new("tok-SECRET-123".to_owned()),
        };
        assert!(!format!("{h:?}").contains("SECRET"));
        assert_eq!(h.authorization(), "Bearer tok-SECRET-123");
    }

    #[test]
    fn errors_never_contain_the_token() {
        for e in [
            FeedError::Connect,
            FeedError::Closed,
            FeedError::Send,
            FeedError::Unauthorized,
        ] {
            let s = format!("{e} {e:?}");
            assert!(!s.contains("tok-SECRET"));
        }
        for e in [
            InboxError::Unauthorized,
            InboxError::Unavailable,
            InboxError::Malformed,
        ] {
            assert!(!format!("{e} {e:?}").contains("tok-SECRET"));
        }
    }

    // --- opening a session over a fake connector ---

    #[derive(Default)]
    struct FakeConn {
        sent: Vec<String>,
    }

    impl Feed for FakeConn {
        async fn send_text(&mut self, text: String) -> Result<(), FeedError> {
            self.sent.push(text);
            Ok(())
        }
        async fn next(&mut self) -> Event {
            Event::Closed(Some(1000))
        }
    }

    #[derive(Default)]
    struct FakeConnector {
        handshakes: Mutex<Vec<(String, String)>>,
        fail: bool,
    }

    impl Connector for FakeConnector {
        type Conn = FakeConn;
        async fn connect(&self, handshake: &Handshake) -> Result<FakeConn, FeedError> {
            self.handshakes
                .lock()
                .unwrap()
                .push((handshake.url.clone(), handshake.authorization()));
            if self.fail {
                Err(FeedError::Connect)
            } else {
                Ok(FakeConn::default())
            }
        }
    }

    #[tokio::test]
    async fn open_sends_the_bearer_only_in_the_handshake_then_hello() {
        let c = FakeConnector::default();
        let origin = Origin::parse("https://a.example").unwrap();
        let token = Secret::new("tok-SECRET-123".to_owned());
        let conn = open(&c, &origin, &token, "desktop/0.1.0").await.unwrap();
        let hs = c.handshakes.lock().unwrap().clone();
        assert_eq!(
            hs,
            vec![(
                "wss://a.example/api/v1/ws".to_owned(),
                "Bearer tok-SECRET-123".to_owned()
            )]
        );
        assert_eq!(conn.sent.len(), 1);
        assert!(conn.sent[0].contains("user:me"));
        assert!(!conn.sent[0].contains("SECRET"));
    }

    #[tokio::test]
    async fn open_surfaces_a_connect_failure_without_the_token() {
        let c = FakeConnector {
            fail: true,
            ..Default::default()
        };
        let origin = Origin::parse("https://a.example").unwrap();
        let token = Secret::new("tok-SECRET-123".to_owned());
        let err = open(&c, &origin, &token, "desktop/0.1.0")
            .await
            .err()
            .unwrap();
        assert!(!format!("{err} {err:?}").contains("SECRET"));
    }

    // --- REST bodies ---

    #[test]
    fn a_page_parses_with_only_the_fields_needed() {
        let body = r#"{"items":[{"id":"0190a000-0000-7000-8000-000000000001","version":3,"type_id":"tasks.assigned",
            "state":"open","title":"Salary review for Jane Doe","body_md":"x","subject_ref":"T-1","seen_at":null,
            "overflow":false,"group_key":"g","group_count":1,"created_at":"2026-11-20T10:00:00.000Z","extra":{"a":1}}],
            "next_cursor":"abc"}"#;
        let page = parse_page(body).unwrap();
        assert_eq!(page.next_cursor.as_deref(), Some("abc"));
        assert_eq!(page.items.len(), 1);
        let item = &page.items[0];
        assert_eq!(item.state, ItemState::Open);
        assert_eq!(item.subject_ref.as_deref(), Some("T-1"));
        assert!(item.seen_at.is_none());
        assert_eq!(item.group_key.as_deref(), Some("g"));
    }

    #[test]
    fn an_unknown_state_is_tolerated_and_a_null_cursor_ends_the_list() {
        let body = r#"{"items":[{"id":"i","state":"archived","overflow":false,"created_at":"2026-11-20T10:00:00Z"}],"next_cursor":null}"#;
        let page = parse_page(body).unwrap();
        assert_eq!(page.items[0].state, ItemState::Other);
        assert!(page.next_cursor.is_none());
    }

    #[test]
    fn a_broken_page_is_malformed() {
        assert_eq!(parse_page("nope").unwrap_err(), InboxError::Malformed);
        assert_eq!(
            parse_page(r#"{"items":3}"#).unwrap_err(),
            InboxError::Malformed
        );
    }

    #[test]
    fn counts_parse() {
        let c = parse_counts(
            r#"{"all":5,"needs_action":1,"mentions":2,"review":0,"done":9,"snoozed":0,"unread":3}"#,
        )
        .unwrap();
        assert_eq!(c, InboxCounts { all: 5, unread: 3 });
        assert_eq!(parse_counts("{}").unwrap_err(), InboxError::Malformed);
    }

    #[test]
    fn the_list_url_carries_tab_limit_and_an_encoded_cursor() {
        let origin = Origin::parse("https://a.example").unwrap();
        assert_eq!(
            items_url(&origin, None).unwrap().as_str(),
            "https://a.example/api/v1/inbox/items?tab=all&limit=200"
        );
        let with = items_url(&origin, Some("a b&c=d")).unwrap();
        assert_eq!(
            with.query_pairs().find(|(k, _)| k == "cursor").unwrap().1,
            "a b&c=d"
        );
        assert_eq!(
            counts_url(&origin).unwrap().as_str(),
            "https://a.example/api/v1/inbox/counts"
        );
    }

    #[test]
    fn rfc3339_parsing() {
        let z = parse_rfc3339_micros("2026-11-20T10:00:00.000Z").unwrap();
        assert_eq!(parse_rfc3339_micros("2026-11-20T10:00:00Z"), Some(z));
        assert_eq!(parse_rfc3339_micros("2026-11-20T12:00:00+02:00"), Some(z));
        assert_eq!(
            parse_rfc3339_micros("2026-11-20T10:00:00.5Z"),
            Some(z + 500_000)
        );
        assert_eq!(
            parse_rfc3339_micros("2026-11-20T10:00:00.123456789Z"),
            Some(z + 123_456)
        );
        assert_eq!(parse_rfc3339_micros("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(
            parse_rfc3339_micros("2024-02-29T00:00:00Z"),
            Some(1_709_164_800_000_000)
        );
        for bad in [
            "",
            "yesterday",
            "2026-13-01T00:00:00Z",
            "2026-11-20 10:00:00Z",
            "2026-11-20T10:00:00",
        ] {
            assert_eq!(parse_rfc3339_micros(bad), None, "{bad:?}");
        }
    }

    // ---- OS3i-2: the notification title read

    #[test]
    fn the_notification_url_names_the_item_as_one_encoded_path_segment() {
        let origin = Origin::parse("https://work.example").unwrap();
        assert_eq!(
            notification_url(&origin, "0192a000-0000-7000-8000-000000000001")
                .unwrap()
                .as_str(),
            "https://work.example/api/v1/inbox/items/0192a000-0000-7000-8000-000000000001/notification"
        );
        let odd = notification_url(&origin, "a/b?c#d").unwrap();
        assert_eq!(odd.path(), "/api/v1/inbox/items/a%2Fb%3Fc%23d/notification");
        assert!(odd.query().is_none() && odd.fragment().is_none());
    }

    #[test]
    fn the_title_answer_is_parsed_and_anything_else_is_malformed() {
        assert_eq!(parse_title(r#"{"title":"Wrapt"}"#).unwrap(), "Wrapt");
        assert_eq!(parse_title(r#"{"title":"A","extra":1}"#).unwrap(), "A");
        for bad in ["", "{}", r#"{"title":3}"#, r#"["x"]"#, "nope"] {
            assert_eq!(parse_title(bad), Err(InboxError::Malformed), "{bad:?}");
        }
    }

    /// Serves one canned answer on loopback; returns the origin and the raw request text.
    fn serve_once(answer: Vec<u8>) -> (Origin, std::sync::mpsc::Receiver<String>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            sock.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut buf = Vec::new();
            let mut chunk = [0u8; 1024];
            while !String::from_utf8_lossy(&buf).contains("\r\n\r\n") {
                let n = sock.read(&mut chunk).unwrap_or(0);
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
            }
            let _ = tx.send(String::from_utf8_lossy(&buf).into_owned());
            let _ = sock.write_all(&answer);
        });
        (
            Origin::parse(&format!("http://127.0.0.1:{port}")).unwrap(),
            rx,
        )
    }

    fn http(status: &str, extra: &str, body: &str) -> Vec<u8> {
        format!(
            "HTTP/1.1 {status}\r\n{extra}content-length: {}\r\ncontent-type: application/json\r\nconnection: close\r\n\r\n{body}",
            body.len()
        )
        .into_bytes()
    }

    #[tokio::test]
    async fn the_real_reader_sends_the_bearer_and_returns_the_title() {
        let (origin, request) = serve_once(http("200 OK", "", r#"{"title":"Fix the login page"}"#));
        let inbox = ReqwestInbox::new(origin, Secret::new("pat-1".to_owned())).unwrap();
        assert_eq!(
            inbox.notification_title("item-1").await.unwrap(),
            "Fix the login page"
        );
        let request = request.recv().unwrap();
        assert!(
            request.starts_with("GET /api/v1/inbox/items/item-1/notification "),
            "{request}"
        );
        assert!(
            request
                .to_lowercase()
                .contains("authorization: bearer pat-1")
        );
    }

    #[tokio::test]
    async fn a_404_or_a_server_error_is_unavailable_not_unauthorized_for_the_watcher() {
        for status in ["404 Not Found", "500 Internal Server Error"] {
            let (origin, _rx) = serve_once(http(status, "", "{}"));
            let inbox = ReqwestInbox::new(origin, Secret::new("t".to_owned())).unwrap();
            assert_eq!(
                inbox.notification_title("x").await,
                Err(InboxError::Unavailable),
                "{status}"
            );
        }
    }

    #[tokio::test]
    async fn a_redirect_is_not_followed() {
        let (origin, _rx) = serve_once(http(
            "302 Found",
            "location: http://127.0.0.1:1/elsewhere\r\n",
            "",
        ));
        let inbox = ReqwestInbox::new(origin, Secret::new("t".to_owned())).unwrap();
        assert_eq!(
            inbox.notification_title("x").await,
            Err(InboxError::Unavailable)
        );
    }

    #[tokio::test]
    async fn an_oversized_answer_is_refused() {
        let big = format!(r#"{{"title":"{}"}}"#, "x".repeat(64 * 1024));
        let (origin, _rx) = serve_once(http("200 OK", "", &big));
        let inbox = ReqwestInbox::new(origin, Secret::new("t".to_owned())).unwrap();
        assert_eq!(
            inbox.notification_title("x").await,
            Err(InboxError::Malformed)
        );
    }
}

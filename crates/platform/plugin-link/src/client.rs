//! Sending signed requests.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header};
use http_body_util::{BodyExt as _, Full, Limited};
use hyper::body::Incoming;
use hyper_util::rt::TokioIo;
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::net::UnixStream;
use wrapt_core::time::Clock;

use crate::sign::{ANSWER, CALLER, IDEMPOTENCY, SIGNATURE, Side, Signed, StartKey, TIME};
use crate::{CALL_TIMEOUT, MAX_BODY};

/// One request.
#[derive(Debug, Clone)]
pub struct Call<'a> {
    /// The method.
    pub method: Method,
    /// The path with its query.
    pub target: &'a str,
    /// The sealed caller, when the call is for somebody.
    pub caller: Option<&'a str>,
    /// The idempotency key of a call that writes.
    pub idempotency: Option<&'a str>,
    /// More headers.
    pub headers: HeaderMap,
    /// The body.
    pub body: Bytes,
    /// How long the answer may take.
    pub timeout: Duration,
    /// How many bytes the body of the answer may have.
    pub max_answer: usize,
}

impl<'a> Call<'a> {
    /// A request without a caller and a body.
    #[must_use]
    pub fn new(method: Method, target: &'a str) -> Self {
        Self {
            method,
            target,
            caller: None,
            idempotency: None,
            headers: HeaderMap::new(),
            body: Bytes::new(),
            timeout: CALL_TIMEOUT,
            max_answer: MAX_BODY,
        }
    }

    /// A `POST` with a JSON body.
    #[must_use]
    pub fn post(target: &'a str, input: &impl Serialize) -> Self {
        let mut call = Self::new(Method::POST, target);
        // A value that cannot be written as JSON gives an empty body, which the receiver refuses.
        call.body = serde_json::to_vec(input).unwrap_or_default().into();
        call.headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        call
    }

    /// For whom.
    #[must_use]
    pub const fn caller(mut self, sealed: Option<&'a str>) -> Self {
        self.caller = sealed;
        self
    }

    /// Marks a call that writes.
    #[must_use]
    pub const fn idempotency(mut self, key: &'a str) -> Self {
        self.idempotency = Some(key);
        self
    }

    /// Allows another time than [`CALL_TIMEOUT`].
    #[must_use]
    pub const fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Allows a larger answer than [`MAX_BODY`].
    #[must_use]
    pub const fn max_answer(mut self, bytes: usize) -> Self {
        self.max_answer = bytes;
        self
    }
}

/// The answer to a [`Call`].
#[derive(Debug, Clone)]
pub struct Answer {
    /// The status.
    pub status: StatusCode,
    /// The headers.
    pub headers: HeaderMap,
    /// The body.
    pub body: Bytes,
}

/// What became of a request to change the protocol, see [`Link::open`].
#[derive(Debug)]
pub enum Opened {
    /// The other side agreed.
    Agreed {
        /// The headers of its answer.
        headers: HeaderMap,
        /// Everything after that answer, in both directions.
        pipe: Pipe,
    },
    /// It answered like to any other request, such as a refusal.
    Answered(Answer),
}

/// A connection that no longer speaks HTTP. It ends when it is dropped.
pub type Pipe = TokioIo<hyper::upgrade::Upgraded>;

type Sender = hyper::client::conn::http1::SendRequest<Full<Bytes>>;
type Connection = hyper::client::conn::http1::Connection<TokioIo<UnixStream>, Full<Bytes>>;

/// Why there is no answer, or none that can be used. As a text, also for debugging, it has none of
/// the other side's words: they may name people, and the text goes into logs.
#[derive(Clone, PartialEq, Eq, thiserror::Error)]
pub enum LinkError {
    /// Nobody listens at the other end.
    #[error("the other side cannot be reached: {0}")]
    Unreachable(String),
    /// The connection broke or the answer was not HTTP.
    #[error("the call failed: {0}")]
    Broken(String),
    /// It took too long.
    #[error("no answer within {0:?}")]
    Timeout(Duration),
    /// The answer does not carry the signature of this start.
    #[error("the answer is not signed with the key of this start")]
    NotSigned,
    /// The request or the answer is over the size limit.
    #[error("the body is over the size limit")]
    TooLarge,
    /// The other side refused.
    #[error("the other side answered {status}")]
    Refused {
        /// The status.
        status: u16,
        /// The `code` of the problem answer, else the status text.
        code: String,
        /// The `detail` of the problem answer.
        detail: String,
    },
    /// The answer is not the document that was expected.
    #[error("the answer cannot be read: {0}")]
    Unreadable(String),
}

impl std::fmt::Debug for LinkError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "LinkError({self})")
    }
}

impl LinkError {
    /// Whether the same call can succeed a little later: the other side is starting, busy or was
    /// just stopped.
    #[must_use]
    pub const fn is_passing(&self) -> bool {
        match self {
            Self::Unreachable(_) | Self::Broken(_) | Self::Timeout(_) => true,
            Self::Refused { status, .. } => matches!(*status, 429 | 500..),
            Self::NotSigned | Self::TooLarge | Self::Unreadable(_) => false,
        }
    }
}

/// One side's client for the other side's socket. Cheap to clone.
///
/// Every call opens its own connection. On a local socket that costs less than a tenth of a
/// millisecond, and a program that was restarted is reached without any trace of the old one.
#[derive(Debug, Clone)]
pub struct Link {
    socket: Arc<Path>,
    key: StartKey,
    side: Side,
    clock: Arc<dyn Clock>,
}

impl Link {
    /// A client that speaks for `side`.
    #[must_use]
    pub fn new(socket: PathBuf, key: StartKey, side: Side, clock: Arc<dyn Clock>) -> Self {
        Self {
            socket: socket.into(),
            key,
            side,
            clock,
        }
    }

    /// The clock requests are dated with.
    #[must_use]
    pub fn clock(&self) -> &Arc<dyn Clock> {
        &self.clock
    }

    /// Sends `call` and returns the answer, whatever its status.
    ///
    /// # Errors
    /// There is no answer, or it does not come from the holder of the key.
    pub async fn send(&self, call: Call<'_>) -> Result<Answer, LinkError> {
        let timeout = call.timeout;
        tokio::time::timeout(timeout, self.exchange(call))
            .await
            .unwrap_or(Err(LinkError::Timeout(timeout)))
    }

    async fn exchange(&self, call: Call<'_>) -> Result<Answer, LinkError> {
        let max_answer = call.max_answer;
        let (signature, request) = self.signed(call)?;
        let (mut sender, connection) = self.connect().await?;
        let connection = AbortOnDrop(tokio::spawn(async move {
            if let Err(error) = connection.await {
                tracing::debug!(%error, "a plugin connection ended early");
            }
        }));
        let response = sender.send_request(request).await.map_err(broken)?;
        self.check(&signature, &response)?;
        let answer = Answer::read(response, max_answer).await;
        drop(connection);
        answer
    }

    /// Sends `call`, which asks to change the connection to another protocol, such as a
    /// WebSocket. When the other side agrees, what both write from then on goes through unread
    /// and unchanged; neither side limits or checks it here.
    ///
    /// # Errors
    /// As [`send`](Self::send). `timeout` counts until the other side has agreed.
    pub async fn open(&self, call: Call<'_>) -> Result<Opened, LinkError> {
        let (timeout, max_answer) = (call.timeout, call.max_answer);
        let open = async {
            let (signature, request) = self.signed(call)?;
            let (mut sender, connection) = self.connect().await?;
            let connection = AbortOnDrop(tokio::spawn(async move {
                if let Err(error) = connection.with_upgrades().await {
                    tracing::debug!(%error, "a plugin connection ended early");
                }
            }));
            let mut response = sender.send_request(request).await.map_err(broken)?;
            self.check(&signature, &response)?;
            if response.status() != StatusCode::SWITCHING_PROTOCOLS {
                let answer = Answer::read(response, max_answer).await?;
                drop(connection);
                return Ok(Opened::Answered(answer));
            }
            let pipe = hyper::upgrade::on(&mut response).await.map_err(broken)?;
            let mut headers = std::mem::take(response.headers_mut());
            headers.remove(ANSWER);
            Ok(Opened::Agreed {
                headers,
                pipe: TokioIo::new(pipe),
            })
        };
        tokio::time::timeout(timeout, open)
            .await
            .unwrap_or(Err(LinkError::Timeout(timeout)))
    }

    /// The request with its signature.
    fn signed(&self, call: Call<'_>) -> Result<(String, http::Request<Full<Bytes>>), LinkError> {
        if call.body.len() > MAX_BODY {
            return Err(LinkError::TooLarge);
        }
        let time = self.clock.now().as_jiff().as_millisecond().to_string();
        let signature = self.key.sign(&Signed {
            side: self.side,
            method: call.method.as_str(),
            target: call.target,
            time: &time,
            caller: call.caller.unwrap_or_default(),
            idempotency: call.idempotency.unwrap_or_default(),
            body: &call.body,
        });
        let mut request = http::Request::builder()
            .method(call.method)
            .uri(call.target)
            .body(Full::new(call.body))
            .map_err(|e| LinkError::Broken(e.to_string()))?;
        *request.headers_mut() = call.headers;
        for (name, value) in [
            (header::HOST.as_str(), "wrapt"),
            (TIME, &time),
            (SIGNATURE, &signature),
            (CALLER, call.caller.unwrap_or_default()),
            (IDEMPOTENCY, call.idempotency.unwrap_or_default()),
        ] {
            request.headers_mut().remove(name);
            if !value.is_empty() {
                let value =
                    HeaderValue::from_str(value).map_err(|e| LinkError::Broken(e.to_string()))?;
                request
                    .headers_mut()
                    .insert(HeaderName::from_static(name), value);
            }
        }
        Ok((signature, request))
    }

    async fn connect(&self) -> Result<(Sender, Connection), LinkError> {
        let stream = UnixStream::connect(&self.socket)
            .await
            .map_err(|e| LinkError::Unreachable(e.to_string()))?;
        hyper::client::conn::http1::handshake(TokioIo::new(stream))
            .await
            .map_err(broken)
    }

    /// Whether the answer comes from the holder of the key.
    fn check<B>(&self, signature: &str, response: &http::Response<B>) -> Result<(), LinkError> {
        response
            .headers()
            .get(ANSWER)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|a| {
                let status = response.status().as_u16();
                self.key.accepts_answer(signature, status, a)
            })
            .then_some(())
            .ok_or(LinkError::NotSigned)
    }

    /// Sends `call` and reads a successful answer as JSON. An empty answer reads as `null`.
    ///
    /// # Errors
    /// As [`send`](Self::send), and when the other side refuses or answers something else.
    pub async fn json<O: DeserializeOwned>(&self, call: Call<'_>) -> Result<O, LinkError> {
        self.send(call).await?.json()
    }
}

impl Answer {
    async fn read(response: http::Response<Incoming>, max: usize) -> Result<Self, LinkError> {
        let (mut head, body) = response.into_parts();
        let body = Limited::new(body, max)
            .collect()
            .await
            .map_err(|e| {
                if e.is::<http_body_util::LengthLimitError>() {
                    LinkError::TooLarge
                } else {
                    LinkError::Broken(e.to_string())
                }
            })?
            .to_bytes();
        head.headers.remove(ANSWER);
        Ok(Self {
            status: head.status,
            headers: head.headers,
            body,
        })
    }

    /// The body as JSON.
    ///
    /// # Errors
    /// The status is not a success, or the body is not the expected document.
    pub fn json<O: DeserializeOwned>(&self) -> Result<O, LinkError> {
        if !self.status.is_success() {
            let problem: serde_json::Value = serde_json::from_slice(&self.body).unwrap_or_default();
            let text = |key: &str| problem.get(key).and_then(serde_json::Value::as_str);
            return Err(LinkError::Refused {
                status: self.status.as_u16(),
                code: text("code")
                    .or_else(|| self.status.canonical_reason())
                    .unwrap_or("unknown")
                    .to_owned(),
                detail: text("detail").unwrap_or_default().to_owned(),
            });
        }
        let body = if self.body.is_empty() {
            b"null"
        } else {
            self.body.as_ref()
        };
        wrapt_core::wire::from_slice(body)
            .map_err(|e| LinkError::Unreadable(wrapt_core::wire::why_unread(&e)))
    }
}

#[allow(clippy::needless_pass_by_value)] // For `map_err`.
fn broken(error: hyper::Error) -> LinkError {
    LinkError::Broken(error.to_string())
}

/// Ends the task of a connection with the call, also when the call is dropped half way.
struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

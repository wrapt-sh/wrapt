//! Bounded HTTP bodies and upgraded sockets retain a D7 lease until their transport ends.
use super::{cookies::Session, denied, plain, strip_cookie, strip_set_cookie};
use crate::{
    GatewayState,
    connections::{Connection, ConnectionState},
    core::PreviewTouch,
    tunnel::{StreamControl, TunnelStream},
};
use axum::{body::Body, extract::Request, response::Response};
use bytes::Bytes;
use http::{HeaderMap, HeaderValue, StatusCode, Version, header};
use http_body::{Frame, SizeHint};
use http_body_util::BodyExt;
use hyper_util::rt::TokioIo;
use std::{
    future::Future,
    io,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::mpsc,
    task::JoinHandle,
};
use wrapt_console_api::{frames::ErrorCode, preview::PreviewHost};
use wrapt_tunnel_api::proto::{self, StreamKind, open_stream};

struct Transport {
    control: StreamControl,
    tasks: Vec<JoinHandle<()>>,
}
impl Drop for Transport {
    fn drop(&mut self) {
        let _ = self.control.close();
        for task in &self.tasks {
            task.abort();
        }
    }
}

fn bridge(stream: TunnelStream) -> (tokio::io::DuplexStream, Transport) {
    let control = stream.control();
    let (io, bridge) = tokio::io::duplex(64 * 1024);
    let (mut read, mut write) = tokio::io::split(bridge);
    let task = tokio::spawn(async move {
        let mut receiver = stream.receiver;
        let upload = async {
            let mut buffer = vec![0; 16 * 1024];
            loop {
                let count = read.read(&mut buffer).await?;
                if count == 0 {
                    return Ok::<_, io::Error>(());
                }
                stream
                    .sender
                    .send(Bytes::copy_from_slice(&buffer[..count]))
                    .await
                    .map_err(io::Error::other)?;
            }
        };
        let download = async {
            while let Some(bytes) = receiver.recv().await.map_err(io::Error::other)? {
                write.write_all(&bytes).await?;
            }
            Ok::<_, io::Error>(())
        };
        tokio::select! {_=upload=>{},_=download=>{}}
    });
    (
        io,
        Transport {
            control,
            tasks: vec![task],
        },
    )
}

async fn authorized<F: Future>(
    connection: &mut Connection,
    future: F,
) -> Result<F::Output, ErrorCode> {
    tokio::pin!(future);
    loop {
        if let ConnectionState::Closed(code) = connection.current() {
            return Err(code);
        }
        let deadline = connection
            .authorized_until()
            .ok_or(ErrorCode::Unavailable)?;
        tokio::select! {biased;
            ()=tokio::time::sleep_until(deadline)=>{},
            ()=connection.changed()=>{},
            result=&mut future=>return Ok(result),
        }
    }
}

pub(super) async fn forward(
    state: &GatewayState,
    host: PreviewHost,
    session: Session,
    mut connection: Connection,
    mut request: Request,
) -> Response {
    let sandbox = match connection.current() {
        ConnectionState::Authorized(answer) => answer.sandbox,
        ConnectionState::Closed(code) => return denied(code),
    };
    let Some(sandbox) = sandbox else {
        return denied(ErrorCode::ThreadSuspended);
    };
    let stream = authorized(
        &mut connection,
        state.tunnels.open_stream(
            &sandbox.sandbox_id,
            &sandbox.machine_id,
            StreamKind::Tcp,
            Some(open_stream::Params::Tcp(proto::TcpParams {
                port: u32::from(host.port),
            })),
        ),
    )
    .await;
    let stream = match stream {
        Ok(Ok(stream)) => stream,
        Err(code) => return denied(code),
        Ok(Err(_)) => return plain(StatusCode::BAD_GATEWAY, "preview tunnel unavailable\n"),
    };
    let (io, mut transport) = bridge(stream);
    let is_websocket = request
        .headers()
        .get(header::UPGRADE)
        .is_some_and(|h| h.as_bytes().eq_ignore_ascii_case(b"websocket"));
    let client_upgrade = is_websocket.then(|| hyper::upgrade::on(&mut request));
    hop_headers(request.headers_mut(), is_websocket);
    strip_cookie(request.headers_mut());
    let handle = if session.handle.starts_with('@') {
        session.handle
    } else {
        format!("@{}", session.handle)
    };
    let Ok(viewer) = HeaderValue::from_str(&handle) else {
        return denied(ErrorCode::Forbidden);
    };
    // The older header names are sent next to the new one for one release (ADR-0113, ADR-0124,
    // removed in WR3); inserting each also replaces any value the client forged.
    for legacy in ["x-harness-viewer", "x-workplace-viewer"] {
        // legacy (ADR-0124): removed in WR3
        request.headers_mut().insert(legacy, viewer.clone());
    }
    request.headers_mut().insert("x-wrapt-viewer", viewer);
    if let Ok(host_header) = HeaderValue::from_str(&host.format(&state.settings.preview_domain)) {
        request.headers_mut().insert(header::HOST, host_header);
    }
    // Only the host grammar decides the destination; absolute-form request targets cannot.
    let path = request
        .uri()
        .path_and_query()
        .cloned()
        .unwrap_or_else(|| http::uri::PathAndQuery::from_static("/"));
    *request.uri_mut() = http::Uri::from(path);
    *request.version_mut() = Version::HTTP_11;
    state.previews.touches.record(PreviewTouch {
        thread_key: host.thread_key,
        machine_id: sandbox.machine_id,
        port: host.port,
    });
    let setup = async {
        let (mut sender, driver) = hyper::client::conn::http1::handshake(TokioIo::new(io)).await?;
        transport.tasks.push(tokio::spawn(async move {
            let _ = driver.with_upgrades().await;
        }));
        sender.send_request(request).await
    };
    let mut response = match authorized(&mut connection, setup).await {
        Ok(Ok(response)) => response,
        Err(code) => return denied(code),
        Ok(Err(_)) => return plain(StatusCode::BAD_GATEWAY, "preview upstream unavailable\n"),
    };
    let upgraded = response.status() == StatusCode::SWITCHING_PROTOCOLS;
    if upgraded {
        let Some(client_upgrade) = client_upgrade else {
            return plain(StatusCode::BAD_GATEWAY, "unexpected preview upgrade\n");
        };
        let upstream_upgrade = hyper::upgrade::on(&mut response);
        let (mut parts, _) = response.into_parts();
        hop_headers(&mut parts.headers, true);
        strip_set_cookie(&mut parts.headers);
        tokio::spawn(async move {
            let splice = async {
                let (client, upstream) =
                    tokio::try_join!(client_upgrade, upstream_upgrade).map_err(io::Error::other)?;
                tokio::io::copy_bidirectional(
                    &mut TokioIo::new(client),
                    &mut TokioIo::new(upstream),
                )
                .await
                .map(|_| ())
            };
            let _ = authorized(&mut connection, splice).await;
            drop(transport);
        });
        return Response::from_parts(parts, Body::empty());
    }
    let (mut parts, incoming) = response.into_parts();
    hop_headers(&mut parts.headers, false);
    strip_set_cookie(&mut parts.headers);
    let (tx, rx) = mpsc::channel(1);
    let failed = Arc::new(AtomicBool::new(false));
    let body = ProxyBody {
        rx,
        failed: failed.clone(),
        ended: false,
    };
    tokio::spawn(async move {
        let mut incoming = incoming;
        loop {
            let next = authorized(&mut connection, async {
                tokio::select! {biased; ()=tx.closed()=>None, frame=incoming.frame()=>frame}
            })
            .await;
            match next {
                Ok(Some(Ok(frame))) => {
                    if authorized(&mut connection, tx.send(Some(frame)))
                        .await
                        .is_err()
                    {
                        failed.store(true, Ordering::Release);
                        break;
                    }
                    if tx.is_closed() {
                        break;
                    }
                }
                Ok(None) => {
                    // Retain the lease through downstream body completion, including the
                    // final queued frame. Client cancellation drops the receiver as well.
                    if !tx.is_closed()
                        && (authorized(&mut connection, tx.send(None)).await.is_err()
                            || authorized(&mut connection, tx.closed()).await.is_err())
                    {
                        failed.store(true, Ordering::Release);
                    }
                    break;
                }
                Ok(Some(Err(_))) | Err(_) => {
                    failed.store(true, Ordering::Release);
                    break;
                }
            }
        }
        drop(transport);
        drop(connection);
        // Dropping the sender wakes body polling even when the upstream never sent data.
        drop(tx);
    });
    Response::from_parts(parts, Body::new(body))
}

struct ProxyBody {
    rx: mpsc::Receiver<Option<Frame<Bytes>>>,
    failed: Arc<AtomicBool>,
    ended: bool,
}
impl http_body::Body for ProxyBody {
    type Data = Bytes;
    type Error = io::Error;
    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, io::Error>>> {
        if self.ended {
            return Poll::Ready(None);
        }
        if self.failed.load(Ordering::Acquire) {
            self.ended = true;
            return Poll::Ready(Some(Err(io::Error::other("preview connection closed"))));
        }
        match self.rx.poll_recv(cx) {
            Poll::Ready(None | Some(None)) => {
                self.ended = true;
                self.rx.close();
                if self.failed.load(Ordering::Acquire) {
                    Poll::Ready(Some(Err(io::Error::other("preview connection closed"))))
                } else {
                    Poll::Ready(None)
                }
            }
            Poll::Ready(Some(Some(frame))) => Poll::Ready(Some(Ok(frame))),
            Poll::Pending => Poll::Pending,
        }
    }
    fn is_end_stream(&self) -> bool {
        self.ended
    }
    fn size_hint(&self) -> SizeHint {
        SizeHint::default()
    }
}

fn hop_headers(headers: &mut HeaderMap, upgrade: bool) {
    let protocol = upgrade
        .then(|| headers.get(header::UPGRADE).cloned())
        .flatten();
    let names: Vec<_> = headers
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|h| h.to_str().ok())
        .flat_map(|v| v.split(','))
        .filter_map(|n| http::HeaderName::from_bytes(n.trim().as_bytes()).ok())
        .collect();
    for name in names {
        headers.remove(name);
    }
    for name in [
        "connection",
        "keep-alive",
        "proxy-authenticate",
        "proxy-authorization",
        "te",
        "trailer",
        "transfer-encoding",
        "upgrade",
    ] {
        headers.remove(name);
    }
    if let Some(protocol) = protocol {
        headers.insert(header::UPGRADE, protocol);
        headers.insert(header::CONNECTION, HeaderValue::from_static("upgrade"));
    }
}

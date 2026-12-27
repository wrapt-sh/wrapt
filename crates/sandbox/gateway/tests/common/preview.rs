//! Real loopback dev server behind the shared certificate-bound fake threadd.
use super::{browser::*, *};
use axum::{extract::ws::WebSocketUpgrade, response::IntoResponse, routing::get};
use futures_util::StreamExt;
use std::{collections::HashMap, convert::Infallible};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    task::{AbortHandle, JoinSet},
};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

pub const COOKIE: &str = "__wrapt_preview";
pub const CSP: &str = "frame-ancestors 'none'; base-uri 'self'; form-action 'self'";

pub fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(20))
        .build()
        .unwrap()
}
pub fn host(port: u16) -> String {
    format!("{port}--th-1.preview.localhost:8090")
}
pub fn request(f: &Fixture, host: &str, path: &str) -> reqwest::RequestBuilder {
    client()
        .get(format!("http://{}{path}", f.running.public_addr))
        .header("host", host)
}
pub fn ticket(signer: &Signer, port: u16) -> String {
    let mut c = claims();
    c["knd"] = json!("preview");
    c["port"] = json!(port);
    sign(&signer.0, "current", &c)
}
pub async fn callback(f: &Fixture, host: &str, ticket: &str, next: &str) -> reqwest::Response {
    let mut url =
        reqwest::Url::parse(&format!("http://{}/__wrapt/auth", f.running.public_addr)).unwrap();
    url.query_pairs_mut()
        .append_pair("ticket", ticket)
        .append_pair("next", next);
    client().get(url).header("host", host).send().await.unwrap()
}
pub async fn cookie(f: &Fixture, signer: &Signer, port: u16) -> String {
    let response = callback(f, &host(port), &ticket(signer, port), "/").await;
    assert_eq!(response.status(), 302);
    response.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned()
}
pub async fn websocket(f: &Fixture, port: u16, cookie: &str) -> Browser {
    let mut req = format!("ws://{}/ws", f.running.public_addr)
        .into_client_request()
        .unwrap();
    req.headers_mut()
        .insert("host", host(port).parse().unwrap());
    req.headers_mut().insert("cookie", cookie.parse().unwrap());
    tokio_tungstenite::connect_async(req).await.unwrap().0
}

pub struct DevServer {
    pub port: u16,
    pub seen: Arc<Mutex<Vec<Value>>>,
    task: tokio::task::JoinHandle<()>,
}
impl DevServer {
    pub async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let app = axum::Router::new()
            .route("/ws", get(echo_ws))
            .fallback(echo_http)
            .with_state(seen.clone());
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Self { port, seen, task }
    }
}
impl Drop for DevServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn echo_ws(ws: WebSocketUpgrade) -> Response {
    ws.on_upgrade(async |mut ws| {
        while let Some(Ok(msg)) = ws.recv().await {
            let closing = matches!(msg, axum::extract::ws::Message::Close(_));
            if ws.send(msg).await.is_err() {
                break;
            }
            if closing {
                break;
            }
        }
    })
}
async fn echo_http(State(seen): State<Arc<Mutex<Vec<Value>>>>, req: Request) -> Response {
    let (parts, body) = req.into_parts();
    let bytes = to_bytes(body, 2 * 1024 * 1024).await.unwrap();
    let headers: HashMap<_, _> = parts
        .headers
        .iter()
        .map(|(k, v)| (k.as_str(), v.to_str().unwrap()))
        .collect();
    let value = json!({"method":parts.method.as_str(),"uri":parts.uri.to_string(),"version":format!("{:?}",parts.version),"headers":headers,"body":String::from_utf8_lossy(&bytes)});
    seen.lock().unwrap().push(value.clone());
    if parts.uri.path() == "/slow" {
        std::future::pending::<()>().await;
    }
    let mut response = if parts.uri.path() == "/stream" {
        let chunks = futures_util::stream::once(async {
            Ok::<_, Infallible>(Bytes::from_static(b"waiting"))
        })
        .chain(futures_util::stream::pending());
        Body::from_stream(chunks).into_response()
    } else {
        axum::Json(value).into_response()
    };
    for (name, value) in [
        ("cache-control", "public, max-age=3600"),
        ("content-security-policy", "default-src *"),
        ("x-content-type-options", "upstream"),
        ("referrer-policy", "unsafe-url"),
    ] {
        response.headers_mut().insert(name, value.parse().unwrap());
    }
    for value in [
        "__wrapt_preview=forged; Path=/",
        "dev_session=retained; Path=/",
        "__wrapt_preview_extra=retained; Path=/",
    ] {
        response
            .headers_mut()
            .append("set-cookie", value.parse().unwrap());
    }
    response
}

pub struct TcpPeer(tokio::task::JoinHandle<()>);
impl TcpPeer {
    pub async fn start(f: &Fixture) -> Self {
        let mut peer = f.connect().await;
        f.count(1).await;
        Self(tokio::spawn(async move {
            let mut tasks = JoinSet::new();
            let mut aborts: HashMap<u64, AbortHandle> = HashMap::new();
            loop {
                tokio::select! {
                    message = peer.incoming.message() => {
                        let Ok(Some(message)) = message else {break;};
                        match message.msg {
                            Some(control_msg::Msg::OpenStream(open)) => {
                                assert_eq!(open.kind, i32::from(proto::StreamKind::Tcp));
                                let Some(proto::open_stream::Params::Tcp(params)) = open.params else {panic!("missing TCP port");};
                                assert!((1025..=65535).contains(&params.port));
                                let (tx, mut rx) = peer.data(open.stream_id, proto::StreamKind::Tcp).await;
                                let abort = tasks.spawn(async move {
                                    let socket = tokio::net::TcpStream::connect(("127.0.0.1",u16::try_from(params.port).unwrap())).await.unwrap();
                                    let (mut read,mut write) = socket.into_split();
                                    let upload = async {
                                        let mut buffer = vec![0;16384];
                                        loop {
                                            let n = read.read(&mut buffer).await.unwrap();
                                            if n == 0 { break; }
                                            if tx.send(Chunk {msg:Some(chunk::Msg::Data(buffer[..n].to_vec()))}).await.is_err() {break;}
                                        }
                                    };
                                    let download = async {
                                        while let Ok(Some(message)) = rx.message().await {
                                            match message.msg {
                                                Some(chunk::Msg::Data(data)) => {if write.write_all(&data).await.is_err() {break;}},
                                                _ => break,
                                            }
                                        }
                                    };
                                    tokio::select! {_=upload=>{},_=download=>{}}
                                    let _ = tx.send(Chunk {msg:Some(chunk::Msg::End(proto::End{code:0}))}).await;
                                    open.stream_id
                                });
                                aborts.insert(open.stream_id,abort);
                            }
                            Some(control_msg::Msg::CloseStream(close)) => {if let Some(task)=aborts.remove(&close.stream_id) {task.abort();}},
                            _=>{}
                        }
                    }
                    result=tasks.join_next(), if !tasks.is_empty()=> {if let Some(Ok(id))=result {aborts.remove(&id);}}
                }
            }
        }))
    }
}
impl Drop for TcpPeer {
    fn drop(&mut self) {
        self.0.abort();
    }
}

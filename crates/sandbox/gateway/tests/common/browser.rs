use super::*;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use ed25519_dalek::{
    SigningKey,
    pkcs8::{EncodePrivateKey, spki::der::pem::LineEnding},
};
use futures_util::{SinkExt, StreamExt};
use jsonwebtoken::{Algorithm, EncodingKey, Header};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream,
    tungstenite::{Message, client::IntoClientRequest},
};
use uuid::Uuid;
use wrapt_console_api::frames::SUBPROTOCOL;

pub type Browser = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;
pub const ACCESS: &str = "/api/internal/console/access";

pub fn key(kid: &str) -> (EncodingKey, Value) {
    let mut seed = [0; 32];
    getrandom::fill(&mut seed).unwrap();
    let key = SigningKey::from_bytes(&seed);
    let pem = key.to_pkcs8_pem(LineEnding::LF).unwrap();
    (
        EncodingKey::from_ed_pem(pem.as_bytes()).unwrap(),
        json!({"kty":"OKP","crv":"Ed25519","x":URL_SAFE_NO_PAD.encode(key.verifying_key().to_bytes()),"kid":kid,"alg":"EdDSA","use":"sig"}),
    )
}
pub fn claims() -> Value {
    let now = wrapt_gateway::now().as_second();
    json!({"iss":"http://app.wrapt.example","aud":"console-gateway","sub":"00000000-0000-0000-0000-000000000001","jti":Uuid::now_v7(),"iat":now,"exp":now+60,"thr":"TH-1","sbx":"th-1","knd":"console","mode":"interactive","hdl":"@maya"})
}
pub fn sign(key: &EncodingKey, kid: &str, claims: &Value) -> String {
    let mut header = Header::new(Algorithm::EdDSA);
    header.kid = Some(kid.into());
    jsonwebtoken::encode(&header, claims, key).unwrap()
}
pub struct Signer(pub EncodingKey);
impl Signer {
    pub fn new(core: &FakeCore) -> Self {
        let (key, jwk) = key("current");
        *core.state.jwks.lock().unwrap() = json!({"keys":[jwk]});
        Self(key)
    }
    pub fn ticket(&self, kind: &str, mode: &str, handle: &str) -> String {
        let mut c = claims();
        c["knd"] = json!(kind);
        c["mode"] = json!(mode);
        c["hdl"] = json!(handle);
        sign(&self.0, "current", &c)
    }
}
pub async fn connect(
    addr: std::net::SocketAddr,
    path: &str,
    ticket: &str,
    protocol: bool,
    origin: Option<&str>,
) -> Result<Browser, tokio_tungstenite::tungstenite::Error> {
    let mut request = format!("ws://{addr}/{path}?ticket={ticket}")
        .into_client_request()
        .unwrap();
    if protocol {
        request
            .headers_mut()
            .insert("sec-websocket-protocol", SUBPROTOCOL.parse().unwrap());
    }
    if let Some(origin) = origin {
        request
            .headers_mut()
            .insert("origin", origin.parse().unwrap());
    }
    tokio_tungstenite::connect_async(request)
        .await
        .map(|(ws, response)| {
            if path == "console" {
                assert_eq!(response.headers()["sec-websocket-protocol"], SUBPROTOCOL);
            }
            ws
        })
}
pub async fn console(f: &Fixture, s: &Signer, mode: &str, handle: &str) -> Browser {
    connect(
        f.running.public_addr,
        "console",
        &s.ticket("console", mode, handle),
        true,
        Some("http://app.wrapt.example"),
    )
    .await
    .unwrap()
}
pub async fn json(ws: &mut Browser, predicate: impl Fn(&Value) -> bool) -> Value {
    tokio::time::timeout(Duration::from_secs(20), async {
        while let Some(message) = ws.next().await {
            match message.unwrap() {
                Message::Text(text) => {
                    let v: Value = serde_json::from_str(&text).unwrap();
                    if predicate(&v) {
                        return v;
                    }
                }
                Message::Ping(_) => {
                    ws.flush().await.unwrap();
                }
                Message::Close(frame) => panic!("closed before expected JSON: {frame:?}"),
                _ => {}
            }
        }
        panic!("WebSocket ended before expected JSON");
    })
    .await
    .unwrap()
}
pub async fn frame(ws: &mut Browser, kind: &str) -> Value {
    json(ws, |v| v["t"] == kind).await
}
pub async fn bytes(ws: &mut Browser) -> bytes::Bytes {
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            match ws.next().await.unwrap().unwrap() {
                Message::Binary(bytes) => return bytes,
                Message::Ping(_) => {
                    ws.flush().await.unwrap();
                }
                Message::Close(_) => panic!("closed before bytes"),
                _ => {}
            }
        }
    })
    .await
    .unwrap()
}
pub async fn closed(ws: &mut Browser) {
    tokio::time::timeout(Duration::from_secs(20), async {
        while let Some(message) = ws.next().await {
            match message {
                Ok(Message::Close(_)) | Err(_) => return,
                Ok(Message::Ping(_)) => {
                    let _ = ws.flush().await;
                }
                _ => {}
            }
        }
    })
    .await
    .unwrap();
}
pub async fn open(peer: &mut Peer) -> proto::OpenStream {
    loop {
        if let control_msg::Msg::OpenStream(open) = peer.next().await {
            return open;
        }
    }
}
pub async fn output(tx: &mpsc::Sender<Chunk>, bytes: &[u8]) {
    tx.send(Chunk {
        msg: Some(chunk::Msg::Data(bytes.to_vec())),
    })
    .await
    .unwrap();
}
pub async fn send_json(ws: &mut Browser, value: Value) {
    ws.send(Message::Text(value.to_string().into()))
        .await
        .unwrap();
}
pub async fn step(duration: Duration) {
    tokio::time::pause();
    tokio::time::advance(duration).await;
    // Yield without allowing Tokio's paused clock to auto-advance to unrelated deadlines.
    for _ in 0..64 {
        tokio::task::yield_now().await;
    }
    tokio::time::resume();
}

// Paused Tokio time must never auto-advance while the real sockets are being polled.
// The wall clock is used solely as a generous failure timeout, never as a test assertion.
pub async fn paused_poll<T>(mut probe: impl FnMut() -> Option<T>) -> T {
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(value) = probe() {
            return value;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "paused socket/probe timeout"
        );
        tokio::task::yield_now().await;
    }
}

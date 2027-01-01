//! A browser that watches topics over the socket.

use std::time::Duration;

use futures_util::{SinkExt as _, StreamExt as _};
use serde_json::{Value, json};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;
use tokio_tungstenite::tungstenite::protocol::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

use crate::world::{ORIGIN, Server, Who};

pub(crate) struct Watch(WebSocketStream<MaybeTlsStream<TcpStream>>);

impl Watch {
    /// A socket that watches `topic`, once the server accepted it.
    pub(crate) async fn new(server: &Server, who: Who, topic: &str) -> Self {
        let address = server.base.replacen("http://", "ws://", 1);
        let mut request = format!("{address}/ws").into_client_request().unwrap();
        let headers = request.headers_mut();
        headers.insert("Origin", ORIGIN.parse().unwrap());
        headers.insert("Cookie", server.cookie(who).parse().unwrap());
        let (socket, _) = tokio_tungstenite::connect_async(request).await.unwrap();
        let mut watch = Self(socket);
        let hello = json!({
            "t": "hello", "client": "test/1", "subs": [{"id": "a", "topic": topic}],
        });
        let hello = Message::Text(hello.to_string().into());
        watch.0.send(hello).await.unwrap();
        let welcome = watch
            .next(Duration::from_secs(10))
            .await
            .expect("a welcome");
        assert_eq!(welcome["t"], "welcome", "{welcome}");
        watch
    }

    /// The next frame; `None` when none comes in time.
    pub(crate) async fn next(&mut self, patience: Duration) -> Option<Value> {
        tokio::time::timeout(patience, async {
            loop {
                match self.0.next().await {
                    Some(Ok(Message::Text(text))) => {
                        return serde_json::from_str(text.as_str()).unwrap();
                    }
                    Some(Ok(_)) => {}
                    ended => panic!("the socket ended: {ended:?}"),
                }
            }
        })
        .await
        .ok()
    }

    /// Waits for a frame about `reference`.
    pub(crate) async fn hears(&mut self, reference: &str) -> Value {
        for _ in 0..50 {
            let frame = self.next(Duration::from_secs(20)).await;
            let frame = frame.unwrap_or_else(|| panic!("nobody told about {reference}"));
            if frame["ref"] == reference {
                return frame;
            }
        }
        panic!("nobody told about {reference}");
    }
}

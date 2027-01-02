//! Pages of people with a document of the plugin open, which they write at the same time.

use std::time::Duration;

use tokio_tungstenite::tungstenite::Error;
use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use uuid::Uuid;
use wrapt_collab::contract::socket::{Peer, Ws};

use crate::plugin::LIVE;
use crate::world::{ORIGIN, Who, World};

pub(crate) const SOON: Duration = Duration::from_secs(20);

/// A browser's handshake: the socket, or the status of the refusal.
pub(crate) async fn handshake(
    world: &World,
    path: &str,
    cookie: &str,
    origin: &str,
) -> Result<Ws, u16> {
    let address = world.server().base.replacen("http://", "ws://", 1);
    let mut request = format!("{address}{path}").into_client_request().unwrap();
    let headers = request.headers_mut();
    if !cookie.is_empty() {
        headers.insert("Cookie", cookie.parse().unwrap());
    }
    headers.insert("Origin", origin.parse().unwrap());
    // A browser takes a frame of any size.
    let any = WebSocketConfig::default()
        .max_frame_size(None)
        .max_message_size(None);
    match tokio_tungstenite::connect_async_with_config(request, Some(any), false).await {
        Ok((stream, _)) => Ok(Ws {
            stream,
            ended: None,
        }),
        Err(Error::Http(answer)) => Err(answer.status().as_u16()),
        Err(other) => panic!("{other}"),
    }
}

pub(crate) async fn open(world: &World, who: Who) -> Result<Ws, u16> {
    let cookie = world.server().cookie(who).to_owned();
    handshake(world, LIVE, &cookie, ORIGIN).await
}

/// A socket as soon as the plugin works: a browser tries again after a 503.
pub(crate) async fn connect(world: &World, who: Who) -> Ws {
    world
        .until("the plugin takes sockets", async || {
            match open(world, who).await {
                Ok(socket) => Some(socket),
                Err(status) => {
                    assert_eq!(status, 503);
                    None
                }
            }
        })
        .await
}

/// A page with a document open.
pub(crate) async fn page(world: &World, who: Who, doc: Uuid) -> Peer {
    let mut page = Peer::new(connect(world, who).await, doc);
    page.join().await;
    assert!(page.joined.is_some(), "{:?}", page.controls);
    page
}

/// The page connects again and sends what it does not know to be saved.
pub(crate) async fn back(world: &World, who: Who, page: &mut Peer) {
    page.ws = connect(world, who).await;
    page.end = None;
    page.join().await;
    assert!(page.joined.is_some(), "{:?}", page.controls);
    page.await_saved().await;
}

/// Takes what comes until nothing does for `quiet`, or the socket ends.
pub(crate) async fn listen(page: &mut Peer, quiet: Duration) {
    while page.end.is_none() && page.step(quiet).await {}
}

/// Writes words with `write` until the socket ends, and answers those that the page was told are
/// saved.
pub(crate) async fn write_until_it_ends(
    page: &mut Peer,
    name: &str,
    write: impl AsyncFn(&mut Peer, &str),
) -> Vec<String> {
    let already = page.sent;
    let mut words = Vec::new();
    while page.end.is_none() {
        let word = format!("{name}{} ", words.len());
        write(page, &word).await;
        words.push(word);
        listen(page, Duration::from_millis(5)).await;
        assert!(words.len() < 5000, "the socket does not end");
    }
    words.truncate(usize::try_from(page.persisted.saturating_sub(already)).unwrap());
    words
}

/// A move that begins as soon as somebody freezes the instance for it.
pub(crate) async fn an_attempt(world: &World) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO relocation.attempt (id, state, created_at, updated_at) \
         VALUES ($1, 'draft', now(), now())",
    )
    .bind(id)
    .execute(world.test.admin())
    .await
    .unwrap();
    id
}

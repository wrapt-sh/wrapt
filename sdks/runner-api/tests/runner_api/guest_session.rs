#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::Duration;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    sync::mpsc,
};
use wrapt_runner_api::{GuestSession, MAX_LINE_BYTES};

async fn bounded<T>(future: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(5), future)
        .await
        .expect("relay operation must finish")
}

/// A session over in-memory streams plus the guest's ends.
fn session() -> (
    GuestSession,
    tokio::io::DuplexStream,
    mpsc::Sender<Result<Vec<u8>, std::io::Error>>,
) {
    let (writer, guest_stdin) = tokio::io::duplex(64 * 1024);
    let (stdout, stdout_rx) = mpsc::channel(16);
    let reader = futures_util::stream::unfold(stdout_rx, |mut rx| async move {
        rx.recv().await.map(|chunk| (chunk, rx))
    });
    (
        GuestSession::from_streams(reader, writer),
        guest_stdin,
        stdout,
    )
}

#[tokio::test]
async fn lines_round_trip_and_partial_chunks_are_reassembled() {
    let (mut session, guest_stdin, stdout) = session();
    let mut input = BufReader::new(guest_stdin);
    session.tx.send("{\"t\":\"ping\"}".into()).await.unwrap();
    let mut line = String::new();
    bounded(input.read_line(&mut line)).await.unwrap();
    assert_eq!(line, "{\"t\":\"ping\"}\n");
    stdout.send(Ok(b"{\"t\":\"po".to_vec())).await.unwrap();
    stdout
        .send(Ok(b"ng\"}\n{\"t\":\"b\"}\n".to_vec()))
        .await
        .unwrap();
    assert_eq!(
        bounded(session.rx.recv()).await.unwrap(),
        "{\"t\":\"pong\"}"
    );
    assert_eq!(bounded(session.rx.recv()).await.unwrap(), "{\"t\":\"b\"}");
}

#[tokio::test]
async fn eof_terminates_a_final_unterminated_line_and_closes() {
    let (mut session, _guest_stdin, stdout) = session();
    stdout.send(Ok(b"last".to_vec())).await.unwrap();
    drop(stdout);
    assert_eq!(bounded(session.rx.recv()).await.unwrap(), "last");
    assert_eq!(bounded(session.rx.recv()).await, None);
}

#[tokio::test]
async fn dropping_the_sender_closes_guest_stdin_after_queued_lines() {
    let (session, guest_stdin, _stdout) = session();
    let GuestSession { tx, rx: _rx } = session;
    tx.send("one".into()).await.unwrap();
    drop(tx);
    let mut input = BufReader::new(guest_stdin);
    let mut line = String::new();
    bounded(input.read_line(&mut line)).await.unwrap();
    assert_eq!(line, "one\n");
    assert_eq!(
        bounded(input.read_line(&mut String::new())).await.unwrap(),
        0
    );
}

#[tokio::test]
async fn bad_frames_close_the_session() {
    // Invalid UTF-8, an overlong line and a transport error all close both directions.
    for frame in [
        Ok(vec![0xff, b'\n']),
        Ok(vec![b'a'; MAX_LINE_BYTES + 1]),
        Err(std::io::Error::other("fictional-opaque-error")),
    ] {
        let (mut session, _guest_stdin, stdout) = session();
        stdout.send(frame).await.unwrap();
        assert_eq!(bounded(session.rx.recv()).await, None);
        bounded(session.tx.closed()).await;
    }
}

#[tokio::test]
async fn outgoing_lines_with_newlines_close_the_session() {
    let (session, mut guest_stdin, _stdout) = session();
    session.tx.send("a\nb".into()).await.unwrap();
    bounded(session.tx.closed()).await;
    let _ = guest_stdin.shutdown().await;
}

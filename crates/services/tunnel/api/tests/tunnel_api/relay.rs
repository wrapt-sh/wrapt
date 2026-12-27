#![allow(clippy::unwrap_used)]

use futures_util::StreamExt;
use std::time::Duration;
use tokio::{io::AsyncWriteExt, sync::mpsc, time::timeout};
use tonic::Status;
use wrapt_tunnel_api::{
    proto::{Chunk, End, Open, chunk},
    relay::{ChunkWriter, data_stream},
};

fn data(bytes: &[u8]) -> Chunk {
    Chunk {
        msg: Some(chunk::Msg::Data(bytes.to_vec())),
    }
}

#[tokio::test]
async fn writer_sends_each_write_as_one_chunk_in_order() {
    let (tx, mut rx) = mpsc::channel::<Chunk>(8);
    let mut writer = ChunkWriter::new(tx);
    writer.write_all(b"one").await.unwrap();
    writer.write_all(b"two").await.unwrap();
    assert_eq!(rx.recv().await.unwrap(), data(b"one"));
    assert_eq!(rx.recv().await.unwrap(), data(b"two"));
}

#[tokio::test]
async fn writer_works_over_server_side_result_items() {
    let (tx, mut rx) = mpsc::channel::<Result<Chunk, Status>>(8);
    let mut writer = ChunkWriter::new(tx);
    writer.write_all(b"x").await.unwrap();
    assert_eq!(rx.recv().await.unwrap().unwrap(), data(b"x"));
}

#[tokio::test]
async fn writer_blocks_when_the_bounded_channel_is_full() {
    let (tx, mut rx) = mpsc::channel::<Chunk>(1);
    let mut writer = ChunkWriter::new(tx);
    writer.write_all(b"a").await.unwrap();
    assert!(
        timeout(Duration::from_millis(100), writer.write_all(b"b"))
            .await
            .is_err(),
        "a full channel must apply backpressure"
    );
    assert_eq!(rx.recv().await.unwrap(), data(b"a"));
    writer.write_all(b"c").await.unwrap();
}

#[tokio::test]
async fn writer_shutdown_sends_end_and_closes() {
    let (tx, mut rx) = mpsc::channel::<Chunk>(4);
    let mut writer = ChunkWriter::new(tx);
    writer.write_all(b"a").await.unwrap();
    writer.shutdown().await.unwrap();
    assert_eq!(rx.recv().await.unwrap(), data(b"a"));
    assert_eq!(
        rx.recv().await.unwrap(),
        Chunk {
            msg: Some(chunk::Msg::End(End { code: 0 }))
        }
    );
    assert!(rx.recv().await.is_none());
}

#[tokio::test]
async fn writer_reports_a_closed_receiver() {
    let (tx, rx) = mpsc::channel::<Chunk>(1);
    drop(rx);
    let mut writer = ChunkWriter::new(tx);
    assert!(writer.write_all(b"a").await.is_err());
}

#[tokio::test]
async fn data_stream_yields_bytes_and_ends_on_end() {
    let items = vec![
        Ok(Chunk {
            msg: Some(chunk::Msg::Open(Open::default())),
        }),
        Ok(data(b"ab")),
        Ok(data(b"c")),
        Ok(Chunk {
            msg: Some(chunk::Msg::End(End { code: 0 })),
        }),
        Ok(data(b"after end")),
    ];
    let got: Vec<_> = data_stream(tokio_stream::iter(items)).collect().await;
    let got: Vec<_> = got.into_iter().map(Result::unwrap).collect();
    assert_eq!(got, vec![b"ab".to_vec(), b"c".to_vec()]);
}

#[tokio::test]
async fn data_stream_ends_on_eof() {
    let items: Vec<Result<Chunk, Status>> = vec![Ok(data(b"x"))];
    let got: Vec<_> = data_stream(tokio_stream::iter(items)).collect().await;
    assert_eq!(got.len(), 1);
}

#[tokio::test]
async fn data_stream_maps_a_transport_error_and_stops() {
    let items = vec![
        Ok(data(b"x")),
        Err(Status::unavailable("gone")),
        Ok(data(b"never")),
    ];
    let got: Vec<_> = data_stream(tokio_stream::iter(items)).collect().await;
    assert_eq!(got.len(), 2);
    assert_eq!(got[0].as_ref().unwrap(), b"x");
    assert_eq!(
        got[1].as_ref().unwrap_err().code(),
        tonic::Code::Unavailable
    );
}

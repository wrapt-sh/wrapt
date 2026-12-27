//! Dial-out client (ADR-0117 section 1, OS4c): instead of waiting for the control plane to reach
//! the control socket, the guest connects out to the relay over mTLS (`GuestRelay.Attach`) and
//! copies raw bytes between that stream and `control.sock`. The relay address comes from
//! `relay.json` next to the certificates and is read on every dial. Certificate and key material
//! and the bytes copied are never logged.

use std::time::Duration;

use futures_util::StreamExt;
use tokio::{
    io::AsyncWriteExt,
    net::UnixStream,
    sync::{mpsc, watch},
    task::JoinHandle,
};
use tokio_stream::wrappers::ReceiverStream;
use tonic::transport::{Certificate, Channel, ClientTlsConfig, Endpoint, Identity};
use wrapt_tunnel_api::{
    proto::{Chunk, guest_relay_client::GuestRelayClient},
    relay::{ChunkWriter, data_stream},
    timing::Backoff,
};

use crate::{Settings, cancelled, cert::Credentials, jitter};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const CHANNEL_CAPACITY: usize = 16;

#[derive(serde::Deserialize)]
struct RelayEndpoint {
    relay_addr: String,
    relay_server_name: String,
}

/// Starts the dial-out loop. With `settings.dial_out` off the task ends at once and nothing
/// connects. The loop redials with full-jitter backoff until `stop` fires.
#[must_use]
pub fn spawn(settings: Settings, stop: watch::Receiver<bool>) -> JoinHandle<()> {
    tokio::spawn(run(settings, stop))
}

enum Outcome {
    /// Not ready (files missing, dial or control socket failed): back off and retry.
    Retry,
    /// A session ran and ended.
    Ended,
    /// Stop requested.
    Stopped,
}

async fn run(settings: Settings, mut stop: watch::Receiver<bool>) {
    if !settings.dial_out {
        return;
    }
    let mut backoff = Backoff::new(jitter);
    loop {
        match attempt(&settings, &mut stop).await {
            Outcome::Stopped => return,
            Outcome::Ended => backoff.reset(),
            Outcome::Retry => {}
        }
        let delay = backoff.next().unwrap_or(Duration::from_secs(5));
        tokio::select! {
            () = cancelled(&mut stop) => return,
            () = tokio::time::sleep(delay) => {},
        }
    }
}

async fn attempt(settings: &Settings, stop: &mut watch::Receiver<bool>) -> Outcome {
    let dir = settings.cert_dir.clone();
    let loaded = tokio::task::spawn_blocking(move || {
        let credentials = Credentials::load(&dir).ok()?;
        let endpoint: RelayEndpoint =
            serde_json::from_slice(&std::fs::read(dir.join("relay.json")).ok()?).ok()?;
        Some((credentials, endpoint))
    })
    .await;
    let Ok(Some((credentials, endpoint))) = loaded else {
        tracing::debug!("dial-out waiting for relay.json and certificates");
        return Outcome::Retry;
    };
    let tls = ClientTlsConfig::new()
        .ca_certificate(Certificate::from_pem(&credentials.ca))
        .domain_name(endpoint.relay_server_name.clone())
        .identity(Identity::from_pem(&credentials.cert, &credentials.key));
    let Ok(endpoint) = Endpoint::from_shared(format!("https://{}", endpoint.relay_addr))
        .and_then(|e| e.tls_config(tls))
        .map(|e| e.connect_timeout(CONNECT_TIMEOUT))
    else {
        tracing::warn!("dial-out relay endpoint is invalid");
        return Outcome::Retry;
    };
    let connected = tokio::select! {
        () = cancelled(stop) => return Outcome::Stopped,
        channel = endpoint.connect() => channel,
    };
    let Ok(channel) = connected else {
        tracing::debug!("dial-out relay not reachable");
        return Outcome::Retry;
    };
    let (outgoing, requests) = mpsc::channel::<Chunk>(CHANNEL_CAPACITY);
    let attached = tokio::select! {
        () = cancelled(stop) => return Outcome::Stopped,
        response = attach(channel, requests) => response,
    };
    let Some(incoming) = attached else {
        tracing::debug!("dial-out attach refused");
        return Outcome::Retry;
    };
    let Ok(control) = UnixStream::connect(settings.run_dir.join("control.sock")).await else {
        tracing::debug!("dial-out control socket not ready");
        return Outcome::Retry;
    };
    tracing::info!("dial-out attached to the relay");
    let (mut from_control, mut to_control) = control.into_split();
    let up = async {
        let mut writer = ChunkWriter::new(outgoing);
        let _ = tokio::io::copy(&mut from_control, &mut writer).await;
        let _ = writer.shutdown().await;
    };
    let down = async {
        let mut bytes = Box::pin(data_stream(incoming));
        while let Some(Ok(data)) = bytes.next().await {
            if to_control.write_all(&data).await.is_err() {
                break;
            }
        }
    };
    tokio::select! {
        () = cancelled(stop) => Outcome::Stopped,
        () = up => Outcome::Ended,
        () = down => Outcome::Ended,
    }
}

async fn attach(
    channel: Channel,
    requests: mpsc::Receiver<Chunk>,
) -> Option<tonic::Streaming<Chunk>> {
    GuestRelayClient::new(channel)
        .attach(ReceiverStream::new(requests))
        .await
        .ok()
        .map(tonic::Response::into_inner)
}

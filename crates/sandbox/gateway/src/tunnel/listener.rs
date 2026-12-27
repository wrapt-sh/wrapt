//! One TCP acceptor routes new connections to the current tonic TLS generation.

use std::{io, sync::Arc};

use tokio::{net::TcpListener, sync::mpsc, task::JoinSet, time::Instant};
use tokio_stream::wrappers::ReceiverStream;
use tokio_util::sync::CancellationToken;
use tonic::transport::{Certificate, Identity, Server, ServerTlsConfig};
use wrapt_tunnel_api::{TunnelCa, proto::tunnel_server::TunnelServer};

use super::{Timings, TunnelRegistry, TunnelService};

pub(crate) fn server(ca: &TunnelCa, dns: &str, timings: Timings) -> Result<Server, String> {
    let identity = ca
        .issue_server(dns, crate::now(), timings.server_cert_validity)
        .map_err(|_| "cannot issue tunnel server certificate")?;
    Server::builder()
        .tls_config(
            ServerTlsConfig::new()
                .identity(Identity::from_pem(identity.cert_pem, identity.key_pem))
                .client_ca_root(Certificate::from_pem(ca.cert_pem()))
                .client_auth_optional(false),
        )
        .map_err(|_| "cannot configure tunnel TLS".into())
}

pub(crate) async fn run(
    listener: TcpListener,
    initial: Server,
    ca: Arc<TunnelCa>,
    dns: String,
    registry: TunnelRegistry,
    timings: Timings,
    stop: CancellationToken,
) {
    // JoinSet owns every generation, including those draining old connections. Dropping it
    // on an aborted gateway shutdown also aborts those servers, rather than detaching them.
    let mut generations = JoinSet::new();
    let mut incoming = generation(&mut generations, initial, registry.clone(), stop.clone());
    let mut renewal = Instant::now() + timings.server_cert_renew_after;
    loop {
        tokio::select! { biased;
            () = stop.cancelled() => break,
            () = tokio::time::sleep_until(renewal) => {
                match server(&ca, &dns, timings) {
                    Ok(next) => {
                        // Closing the old incoming channel starts tonic's graceful shutdown:
                        // no new TCP connections, but its active RPCs keep running. Tonic
                        // still performs TLS and supplies the verified peer certificate.
                        incoming = generation(&mut generations, next, registry.clone(), stop.clone());
                        renewal = Instant::now() + timings.server_cert_renew_after;
                    }
                    Err(error) => {
                        tracing::error!(%error, "cannot renew tunnel server identity");
                        renewal = Instant::now() + timings.server_cert_renew_after.min(std::time::Duration::from_secs(1));
                    }
                }
            }
            Some(result) = generations.join_next() => {
                if result.is_err() {
                    tracing::error!("tunnel server generation failed");
                }
            }
            result = async {
                // Reserve before accepting, so backpressure cannot strand an accepted socket
                // in the retiring generation when renewal or shutdown wins the select.
                let permit = incoming.reserve().await.map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))?;
                let (socket, _) = listener.accept().await?;
                permit.send(Ok(socket));
                Ok::<_, io::Error>(())
            } => {
                if let Err(error) = result {
                    tracing::error!(%error, "tunnel listener failed");
                    break;
                }
            }
        }
    }
    drop(incoming);
    while generations.join_next().await.is_some() {}
}

fn generation(
    generations: &mut JoinSet<()>,
    server: Server,
    registry: TunnelRegistry,
    stop: CancellationToken,
) -> mpsc::Sender<io::Result<tokio::net::TcpStream>> {
    let (tx, rx) = mpsc::channel(128);
    generations.spawn(async move {
        let service = TunnelServer::new(TunnelService::new(registry))
            .max_decoding_message_size(4 * 1024 * 1024 + 1024);
        if server
            .initial_stream_window_size(64 * 1024)
            .initial_connection_window_size(1024 * 1024)
            .add_service(service)
            .serve_with_incoming_shutdown(ReceiverStream::new(rx), stop.cancelled_owned())
            .await
            .is_err()
        {
            tracing::error!("tunnel server generation failed");
        }
    });
    tx
}

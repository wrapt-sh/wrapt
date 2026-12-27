//! The two thread forwards of a paired runner (OV4b D9).
//!
//! Threads see only the forward address of the remote host's dummy interface, on two ports:
//! `8081` accepts the threads' plain HTTP and opens a **verified TLS** connection to the core
//! (`thread_core_url`); `8091` copies bytes to the console gateway's tunnel listener, which is
//! already mutual TLS end to end (ADR-0053).

use std::{net::IpAddr, sync::Arc, time::Duration};

use rustls::pki_types::ServerName;
use tokio::{
    net::{TcpListener, TcpStream},
    sync::Semaphore,
    task::JoinSet,
};
use tokio_util::sync::CancellationToken;

/// How many connections one forward carries at once.
const MAX_CONNECTIONS: usize = 256;
/// Dialing and the TLS handshake, each.
const DIAL_TIMEOUT: Duration = Duration::from_secs(10);

/// Whom the core forward trusts to vouch for the core's certificate.
#[derive(Clone, Debug, Default)]
pub enum TlsTrust {
    /// The platform's certificate verifier (what `reqwest` uses for `core_url`).
    #[default]
    Platform,
    /// Only these roots (tests).
    Roots(rustls::RootCertStore),
}

/// Why a forward could not start.
#[derive(Debug, thiserror::Error)]
pub enum ForwardError {
    /// The upstream is not a usable URL or address.
    #[error("the forward's upstream is not valid: {0}")]
    Upstream(String),
    /// Plain HTTP is allowed only to a loopback host (tests, one-computer development).
    #[error("the core forward needs an https upstream (plain http is allowed only for loopback)")]
    InsecureUpstream,
    /// TLS could not be configured.
    #[error("TLS for the core forward could not be configured: {0}")]
    Tls(String),
    /// The listener failed.
    #[error("forward listener failed: {0}")]
    Listener(#[from] std::io::Error),
}

struct Upstream {
    host: String,
    port: u16,
    tls: bool,
}

fn is_loopback_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || host
            .trim_matches(['[', ']'])
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

fn parse_upstream(url: &str) -> Result<Upstream, ForwardError> {
    let parsed =
        reqwest::Url::parse(url).map_err(|_| ForwardError::Upstream("not a URL".into()))?;
    let host = parsed
        .host_str()
        .ok_or_else(|| ForwardError::Upstream("no host".into()))?
        .trim_matches(['[', ']'])
        .to_owned();
    let tls = match parsed.scheme() {
        "https" => true,
        "http" if is_loopback_host(&host) => false,
        "http" => return Err(ForwardError::InsecureUpstream),
        _ => return Err(ForwardError::Upstream("not an http(s) URL".into())),
    };
    let port = parsed
        .port_or_known_default()
        .ok_or_else(|| ForwardError::Upstream("no port".into()))?;
    Ok(Upstream { host, port, tls })
}

fn tls_config(trust: TlsTrust) -> Result<Arc<rustls::ClientConfig>, ForwardError> {
    use rustls_platform_verifier::BuilderVerifierExt;
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let builder = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| ForwardError::Tls(e.to_string()))?;
    let config = match trust {
        TlsTrust::Platform => builder
            .with_platform_verifier()
            .map_err(|e| ForwardError::Tls(e.to_string()))?
            .with_no_client_auth(),
        TlsTrust::Roots(roots) => builder.with_root_certificates(roots).with_no_client_auth(),
    };
    Ok(Arc::new(config))
}

/// Serves `listener`: plain HTTP in, verified TLS to `thread_core_url` out, bytes copied both
/// ways. Returns when `stop` is cancelled.
///
/// # Errors
/// The upstream is not an `https` URL (or a loopback `http` one) or TLS cannot be configured;
/// nothing is accepted then.
pub async fn serve_core(
    listener: TcpListener,
    thread_core_url: String,
    trust: TlsTrust,
    stop: CancellationToken,
) -> Result<(), ForwardError> {
    let upstream = Arc::new(parse_upstream(&thread_core_url)?);
    let connector = if upstream.tls {
        Some(tokio_rustls::TlsConnector::from(tls_config(trust)?))
    } else {
        None
    };
    let server_name = if upstream.tls {
        Some(
            ServerName::try_from(upstream.host.clone())
                .map_err(|_| ForwardError::Upstream("not a valid server name".into()))?,
        )
    } else {
        None
    };
    let permits = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    let mut connections = JoinSet::new();
    loop {
        while connections.try_join_next().is_some() {}
        let (client, _) = tokio::select! {
            () = stop.cancelled() => break,
            accepted = listener.accept() => match accepted {
                Ok(accepted) => accepted,
                Err(error) => {
                    tracing::warn!(%error, "the core forward could not accept a connection");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
            },
        };
        let Ok(permit) = permits.clone().try_acquire_owned() else {
            continue;
        };
        let upstream = upstream.clone();
        let connector = connector.clone();
        let server_name = server_name.clone();
        connections.spawn(async move {
            let _permit = permit;
            let mut client = client;
            let dial = async {
                let tcp = TcpStream::connect((upstream.host.as_str(), upstream.port)).await?;
                match (connector, server_name) {
                    (Some(connector), Some(name)) => {
                        let tls = connector.connect(name, tcp).await?;
                        std::io::Result::Ok(Dialed::Tls(Box::new(tls)))
                    }
                    _ => Ok(Dialed::Plain(tcp)),
                }
            };
            let Ok(Ok(dialed)) = tokio::time::timeout(DIAL_TIMEOUT, dial).await else {
                // Never says why or where: a refused certificate is a refused thread call.
                tracing::warn!("the core forward could not open a verified connection to the core");
                return;
            };
            let _ = match dialed {
                Dialed::Tls(mut tls) => tokio::io::copy_bidirectional(&mut client, &mut *tls).await,
                Dialed::Plain(mut tcp) => {
                    tokio::io::copy_bidirectional(&mut client, &mut tcp).await
                }
            };
        });
    }
    connections.abort_all();
    Ok(())
}

enum Dialed {
    Tls(Box<tokio_rustls::client::TlsStream<TcpStream>>),
    Plain(TcpStream),
}

/// Serves `listener` by copying bytes to `addr` (`host:port`, the console gateway's tunnel
/// listener, already mutual TLS end to end). Returns when `stop` is cancelled.
///
/// # Errors
/// Never fails once started; the signature matches [`serve_core`].
pub async fn serve_console(
    listener: TcpListener,
    addr: String,
    stop: CancellationToken,
) -> Result<(), ForwardError> {
    let permits = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    let mut connections = JoinSet::new();
    loop {
        while connections.try_join_next().is_some() {}
        let (client, _) = tokio::select! {
            () = stop.cancelled() => break,
            accepted = listener.accept() => match accepted {
                Ok(accepted) => accepted,
                Err(error) => {
                    tracing::warn!(%error, "the console forward could not accept a connection");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
            },
        };
        let Ok(permit) = permits.clone().try_acquire_owned() else {
            continue;
        };
        let addr = addr.clone();
        connections.spawn(async move {
            let _permit = permit;
            let mut client = client;
            let Ok(Ok(mut upstream)) =
                tokio::time::timeout(DIAL_TIMEOUT, TcpStream::connect(addr.as_str())).await
            else {
                tracing::warn!("the console forward could not reach the console gateway");
                return;
            };
            let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
        });
    }
    connections.abort_all();
    Ok(())
}

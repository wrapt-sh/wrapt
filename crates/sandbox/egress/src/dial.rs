//! Resolve-then-dial (AG3 plan D5, D11): resolve the name ourselves, drop forbidden addresses with
//! the [`AddressGuard`], and dial only what is left, never re-resolving, so DNS rebinding cannot
//! reach a private address.

use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::time::Duration;

use tokio::net::TcpStream;
use wrapt_egress_api::{AddressGuard, DenyReason};

/// A name resolver. The egress container's system resolver in development; tests inject a stub.
pub trait Resolve: Send + Sync + 'static {
    /// Resolves `host` for `port`.
    ///
    /// # Errors
    ///
    /// The lookup failed (treated as "did not resolve").
    fn resolve<'a>(
        &'a self,
        host: &'a str,
        port: u16,
    ) -> Pin<Box<dyn Future<Output = std::io::Result<Vec<SocketAddr>>> + Send + 'a>>;
}

/// The system resolver.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemResolver;

impl Resolve for SystemResolver {
    fn resolve<'a>(
        &'a self,
        host: &'a str,
        port: u16,
    ) -> Pin<Box<dyn Future<Output = std::io::Result<Vec<SocketAddr>>> + Send + 'a>> {
        Box::pin(async move { Ok(tokio::net::lookup_host((host, port)).await?.collect()) })
    }
}

/// Why a dial did not produce a connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DialError {
    /// The guard refused (or nothing resolved): a denial.
    Denied(DenyReason),
    /// Every allowed address refused or timed out: the upstream is down.
    Unreachable,
}

/// Resolves `host`, filters through `guard` and connects to the first address that answers.
///
/// # Errors
///
/// [`DialError::Denied`] when nothing resolved or every address is forbidden,
/// [`DialError::Unreachable`] when no allowed address accepted a connection within `timeout`.
pub async fn dial(
    resolver: &dyn Resolve,
    guard: &AddressGuard,
    host: &str,
    port: u16,
    timeout: Duration,
) -> Result<(TcpStream, SocketAddr), DialError> {
    let resolved = resolver.resolve(host, port).await.unwrap_or_default();
    let addrs = guard.filter(resolved).map_err(DialError::Denied)?;
    let deadline = tokio::time::Instant::now() + timeout;
    for addr in addrs {
        let attempt = tokio::time::timeout_at(deadline, TcpStream::connect(addr)).await;
        if let Ok(Ok(stream)) = attempt {
            let _ = stream.set_nodelay(true);
            return Ok((stream, addr));
        }
    }
    Err(DialError::Unreachable)
}

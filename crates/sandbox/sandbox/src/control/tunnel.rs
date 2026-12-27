//! Runtime-only per-machine tunnel identity; certificates are installed after every attach.
use super::core_client::{CoreClient, CoreError};
use crate::provider::{Machine, RuntimeFile, RuntimeOwner, SandboxError, SandboxProvider};
use wrapt_tunnel_api::{TunnelCa, TunnelIdentity};

/// Where a machine's tunnel identity comes from.
#[derive(Clone, Copy)]
pub enum TunnelSource<'a> {
    /// No tunnel: the console is unavailable on this machine.
    None,
    /// The tunnel CA is on this host (`--tunnel-ca-dir`): the control plane signs.
    Local(&'a TunnelCa),
    /// A paired machine holds no CA (it could mint other runners' identities): the core signs
    /// the identity of this sandbox and its thread (OV4c D9).
    Core(&'a CoreClient),
}

pub async fn install(
    provider: &dyn SandboxProvider,
    machine: &Machine,
    source: TunnelSource<'_>,
    now: jiff::Timestamp,
) -> Result<(), SandboxError> {
    let (ca_pem, key_pem, cert_pem) = match source {
        TunnelSource::None => return Ok(()),
        TunnelSource::Local(ca) => {
            let thread = machine.launch.thread.as_ref().ok_or_else(|| {
                SandboxError::InvalidRequest("tunnel identity requires a thread key".into())
            })?;
            let identity = TunnelIdentity::new(
                machine.sandbox.to_string(),
                thread.to_string(),
                machine.id.to_string(),
            )
            .map_err(|_| SandboxError::InvalidRequest("invalid tunnel identity".into()))?;
            let issued = ca
                .issue_client(&identity, now)
                .map_err(|_| SandboxError::Backend("tunnel certificate issuance failed".into()))?;
            (ca.cert_pem(), issued.key_pem, issued.cert_pem)
        }
        TunnelSource::Core(core) => {
            match core
                .tunnel_identity(&machine.sandbox.to_string(), &machine.id.to_string())
                .await
            {
                Ok(identity) => (identity.ca_pem, identity.key_pem, identity.cert_pem),
                Err(CoreError::TunnelUnavailable) => {
                    warn_unavailable_once();
                    return Ok(());
                }
                Err(_) => {
                    return Err(SandboxError::Backend(
                        "the core did not issue a tunnel identity".into(),
                    ));
                }
            }
        }
    };
    // Publish cert last, after the matching key. Public files alone permit 0644.
    for (path, mode, text) in [
        ("/run/wrapt/tunnel/ca.pem", 0o644, ca_pem),
        ("/run/wrapt/tunnel/key.pem", 0o600, key_pem),
        ("/run/wrapt/tunnel/cert.pem", 0o644, cert_pem),
    ] {
        provider
            .put_runtime_file(
                machine,
                RuntimeFile::new(
                    path.parse()?,
                    RuntimeOwner::Root,
                    mode,
                    text.into_bytes().into(),
                )?,
            )
            .await?;
    }
    Ok(())
}

/// The core has no tunnel CA: said once per process, not once per machine.
fn warn_unavailable_once() {
    static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if !SAID.swap(true, std::sync::atomic::Ordering::Relaxed) {
        tracing::warn!(
            "the core has no tunnel CA (`[threads.pairing] tunnel_ca_dir`); the console is unavailable on this runner, chat works"
        );
    }
}

/// Tells a dial-out guest where to dial, read on every dial. Mode 0600 root, like `key.pem`:
/// the runtime-file check allows 0644 only for the two certificates, and threadd runs as root.
pub async fn install_relay_endpoint(
    provider: &dyn SandboxProvider,
    machine: &Machine,
    endpoint: &super::dial_out::RelayEndpoint,
) -> Result<(), SandboxError> {
    provider
        .put_runtime_file(
            machine,
            RuntimeFile::new(
                "/run/wrapt/tunnel/relay.json".parse()?,
                RuntimeOwner::Root,
                0o600,
                endpoint.to_json().into(),
            )?,
        )
        .await
}

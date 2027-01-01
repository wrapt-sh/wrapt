//! Ed25519 OpenSSH CA generation and constrained user certificates.
use crate::{ConsoleError, ConsoleService, GatewayCtx, SCHEMA, audit};
use serde_json::json;
use ssh_key::{
    Algorithm, HashAlg, LineEnding, PrivateKey, PublicKey,
    certificate::{Builder, CertType},
    private::Ed25519Keypair,
};
use wrapt_console_api::{
    TicketKind,
    dto::{SshCaResponse, SshCertRequest, SshCertResponse},
};
use wrapt_core::Ctx;
use wrapt_db::Tx;

/// Generated CA material; `Debug` deliberately hides the private key.
pub struct GeneratedSshCa {
    /// OpenSSH private key text, intended for the secret environment layer.
    pub private_key: String,
    /// Public key line delivered to sshd.
    pub public_key: String,
}
impl std::fmt::Debug for GeneratedSshCa {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GeneratedSshCa")
            .field("private_key", &"[redacted]")
            .field("public_key", &self.public_key)
            .finish()
    }
}

/// Generates a new OpenSSH Ed25519 CA without loading app configuration or a database.
/// # Errors
/// OS randomness or key encoding failure (never includes key text).
pub fn generate_ssh_ca() -> Result<GeneratedSshCa, ConsoleError> {
    let mut seed = [0; 32];
    getrandom::fill(&mut seed).map_err(|_| ConsoleError::internal("OS randomness unavailable"))?;
    let key = PrivateKey::from(Ed25519Keypair::from_seed(&seed));
    Ok(GeneratedSshCa {
        private_key: key
            .to_openssh(LineEnding::LF)
            .map_err(ConsoleError::internal)?
            .to_string(),
        public_key: key
            .public_key()
            .to_openssh()
            .map_err(ConsoleError::internal)?,
    })
}

/// SSH is not set up. `wrapt thread ssh` shows this to the person who asked for it.
pub(crate) fn unavailable() -> ConsoleError {
    ConsoleError::new(
        503,
        "ssh_unavailable",
        "SSH to threads is not set up on this Wrapt: it needs a console gateway of your own. The Console view of the thread works without one.",
    )
}

impl ConsoleService {
    /// Signs a 15-minute user certificate for principal `dev`, after interactive authorization.
    /// # Errors
    /// Unauthorized/invisible thread, invalid Ed25519 public key or no configured CA.
    #[tracing::instrument(skip_all)]
    pub async fn ssh_cert(
        &self,
        cx: &Ctx,
        key: &str,
        request: SshCertRequest,
    ) -> Result<SshCertResponse, ConsoleError> {
        let (thread, _, handle) = self.user_access(cx, key, None, TicketKind::Ssh).await?;
        let public = PublicKey::from_openssh(&request.public_key).map_err(|_| {
            ConsoleError::new(
                400,
                "invalid_public_key",
                "An OpenSSH Ed25519 public key is required.",
            )
        })?;
        if public.algorithm() != Algorithm::Ed25519 {
            return Err(ConsoleError::new(
                400,
                "invalid_public_key",
                "An OpenSSH Ed25519 public key is required.",
            ));
        }
        let ca = self.ca.as_ref().ok_or_else(unavailable)?;
        let now = cx.now().as_jiff();
        let after = now
            .checked_sub(jiff::SignedDuration::from_secs(60))
            .map_err(ConsoleError::internal)?;
        let before = now
            .checked_add(jiff::SignedDuration::from_secs(900))
            .map_err(ConsoleError::internal)?;
        let mut nonce = [0; 32];
        let mut serial = [0; 8];
        getrandom::fill(&mut nonce)
            .map_err(|_| ConsoleError::internal("OS randomness unavailable"))?;
        getrandom::fill(&mut serial)
            .map_err(|_| ConsoleError::internal("OS randomness unavailable"))?;
        let key_id = format!("{handle}/{}", thread.thread_key);
        let mut builder = Builder::new(
            nonce.to_vec(),
            public.key_data().clone(),
            u64::try_from(after.as_second()).map_err(ConsoleError::internal)?,
            u64::try_from(before.as_second()).map_err(ConsoleError::internal)?,
        )
        .map_err(ConsoleError::internal)?;
        builder
            .serial(u64::from_be_bytes(serial))
            .map_err(ConsoleError::internal)?
            .cert_type(CertType::User)
            .map_err(ConsoleError::internal)?
            .key_id(&key_id)
            .map_err(ConsoleError::internal)?
            .valid_principal("dev")
            .map_err(ConsoleError::internal)?
            .extension("permit-pty", "")
            .map_err(ConsoleError::internal)?
            .extension("permit-port-forwarding", "")
            .map_err(ConsoleError::internal)?;
        let certificate = builder
            .sign(ca.as_ref())
            .map_err(ConsoleError::internal)?
            .to_openssh()
            .map_err(ConsoleError::internal)?;
        let mut tx = Tx::begin(&self.deps.db, SCHEMA, cx).await?;
        audit::record(&mut tx, cx, None, "console.ssh_cert.issued", json!({"key_id":key_id, "thread_key":thread.thread_key,"fingerprint":public.fingerprint(HashAlg::Sha256).to_string()}), false).await?;
        tx.commit().await?;
        Ok(SshCertResponse {
            certificate,
            valid_after: after,
            valid_before: before,
            principal: "dev".into(),
            key_id,
        })
    }
    /// Public CA key for delivery to the sandbox start environment.
    /// # Errors
    /// Unauthorized gateway or absent CA.
    pub fn ssh_ca_public_key(&self, gate: &GatewayCtx) -> Result<SshCaResponse, ConsoleError> {
        self.require_gateway(gate)?;
        self.ssh_ca_public()
    }

    /// The same public key for a confirmed paired runner's control plane (OV4c D9), which has no
    /// gateway context. **The caller has authorized the request** (the threads module's
    /// `authorize_paired_runner`): this method checks nothing. The key is public by nature.
    ///
    /// # Errors
    /// `503 ssh_unavailable` when no SSH CA is configured.
    pub fn ssh_ca_public_key_for_paired_runner(&self) -> Result<SshCaResponse, ConsoleError> {
        self.ssh_ca_public()
    }

    fn ssh_ca_public(&self) -> Result<SshCaResponse, ConsoleError> {
        let key = self.ca.as_ref().ok_or_else(|| {
            ConsoleError::new(
                503,
                "ssh_unavailable",
                "The SSH certificate authority is unavailable.",
            )
        })?;
        Ok(SshCaResponse {
            public_key: key
                .public_key()
                .to_openssh()
                .map_err(ConsoleError::internal)?,
        })
    }
}

//! Wrapt's dial to a machine (D2): `hello`, `join`, then verification.

use crate::{
    DEFAULT_PAIR_PORT,
    claim::PairingToken,
    code::PairingCode,
    handshake::{
        ClientHandshake, HandshakeError, HelloResponse, JoinResponse, LinkInfo, VerifiedMachine,
    },
};

/// Why a pairing attempt failed.
#[derive(Debug, thiserror::Error)]
pub enum PairError {
    /// The machine could not be reached (connect, timeout, TLS-free transport error).
    #[error("machine unreachable: {0}")]
    Unreachable(String),
    /// The machine refused the code (`403 code_invalid`).
    #[error("code invalid")]
    CodeInvalid,
    /// The machine pins another Wrapt key than the one Wrapt used (`403 wrapt_key_mismatch`):
    /// the token was provisioned with a different key.
    #[error("wrapt key mismatch")]
    WraptKeyMismatch,
    /// The machine's code expired and was replaced (`403 code_expired`).
    #[error("code expired")]
    CodeExpired,
    /// The machine does not speak the protocol Wrapt sent (`400 protocol_mismatch`): for
    /// `pair.v2` it is an OV4b machine that must be updated.
    #[error("protocol mismatch")]
    ProtocolMismatch,
    /// The machine rate-limited the dial (`429`).
    #[error("machine rate limited")]
    RateLimited,
    /// Any other answer or a body that is not the protocol.
    #[error("unexpected answer from the machine: {0}")]
    Protocol(String),
    /// The machine's answer did not verify.
    #[error("handshake failed: {0}")]
    Handshake(#[from] HandshakeError),
}

/// `host[:port]` to a base URL; the default port is [`DEFAULT_PAIR_PORT`].
#[must_use]
pub fn base_url(address: &str) -> String {
    let address = address.trim();
    let has_port = if address.starts_with('[') {
        address.contains("]:")
    } else {
        address.matches(':').count() == 1
    };
    if has_port {
        format!("http://{address}")
    } else if address.contains(':') && !address.starts_with('[') {
        format!("http://[{address}]:{DEFAULT_PAIR_PORT}")
    } else {
        format!("http://{address}:{DEFAULT_PAIR_PORT}")
    }
}

async fn post<B: serde::Serialize, R: serde::de::DeserializeOwned>(
    http: &reqwest::Client,
    url: &str,
    body: &B,
) -> Result<R, PairError> {
    let resp = http
        .post(url)
        .json(body)
        .send()
        .await
        .map_err(|e| PairError::Unreachable(e.without_url().to_string()))?;
    let status = resp.status();
    if status.is_success() {
        return resp
            .json::<R>()
            .await
            .map_err(|_| PairError::Protocol("the body is not valid".into()));
    }
    let code = resp
        .json::<serde_json::Value>()
        .await
        .ok()
        .and_then(|v| v.get("code").and_then(|c| c.as_str().map(str::to_string)));
    match (status.as_u16(), code.as_deref()) {
        (403, Some("code_invalid")) => Err(PairError::CodeInvalid),
        (403, Some("wrapt_key_mismatch")) => Err(PairError::WraptKeyMismatch),
        (403, Some("code_expired")) => Err(PairError::CodeExpired),
        (400, Some("protocol_mismatch")) => Err(PairError::ProtocolMismatch),
        (429, _) => Err(PairError::RateLimited),
        (s, c) => Err(PairError::Protocol(format!(
            "status {s} {}",
            c.unwrap_or("without a code")
        ))),
    }
}

/// Dials `address` (`host[:port]`, plain HTTP), runs the handshake with `code` naming
/// `core_url` and `pairing_id`, and returns the verified machine. The caller supplies the
/// client with its timeouts, no redirects and no proxy.
///
/// # Errors
/// See [`PairError`].
pub async fn pair_with_machine(
    http: &reqwest::Client,
    address: &str,
    code: &PairingCode,
    core_url: &str,
    pairing_id: &str,
) -> Result<VerifiedMachine, PairError> {
    let handshake = ClientHandshake::new(code.clone(), core_url, pairing_id)?;
    run(http, address, handshake).await
}

/// [`pair_with_machine`] for `pair.v2` (OV4c): also hands the machine Wrapt's link key and
/// direction under the code's MAC. A machine that answers `protocol_mismatch` is an OV4b
/// machine ([`PairError::ProtocolMismatch`]); Wrapt never falls back to `pair.v1`.
///
/// # Errors
/// See [`PairError`].
pub async fn pair_with_machine_v2(
    http: &reqwest::Client,
    address: &str,
    code: &PairingCode,
    core_url: &str,
    pairing_id: &str,
    link: LinkInfo,
) -> Result<VerifiedMachine, PairError> {
    let handshake = ClientHandshake::new_v2(code.clone(), core_url, pairing_id, link)?;
    run(http, address, handshake).await
}

/// [`pair_with_machine_v2`] for `pair.v2-token` (OV4d2): a machine waiting for Wrapt with the
/// one-time `token`. Neither the token nor its hash is sent; `link` must be `wrapt_dials` with
/// Wrapt's key, the one provisioned with the token.
///
/// # Errors
/// See [`PairError`]; [`PairError::WraptKeyMismatch`] when the machine pins another key.
pub async fn pair_with_token(
    http: &reqwest::Client,
    address: &str,
    token: &PairingToken,
    pairing_id: &str,
    link: LinkInfo,
) -> Result<VerifiedMachine, PairError> {
    let handshake = ClientHandshake::new_token(token, pairing_id, link)?;
    run(http, address, handshake).await
}

async fn run(
    http: &reqwest::Client,
    address: &str,
    mut handshake: ClientHandshake,
) -> Result<VerifiedMachine, PairError> {
    let base = base_url(address);
    let hello: HelloResponse = post(
        http,
        &format!("{base}/wrapt-pairing/v1/hello"),
        &handshake.hello_request(),
    )
    .await?;
    // Argon2id (code mode) is CPU and memory work: keep it off the async threads.
    let (handshake, join) = tokio::task::spawn_blocking(move || {
        let join = handshake.join_request(&hello);
        (handshake, join)
    })
    .await
    .map_err(|_| PairError::Protocol("key derivation was interrupted".into()))?;
    let join = join?;
    let response: JoinResponse =
        post(http, &format!("{base}/wrapt-pairing/v1/join"), &join).await?;
    Ok(handshake.finish(&response)?)
}

#[cfg(test)]
mod tests {
    use super::base_url;

    #[test]
    fn addresses_get_the_default_port() {
        assert_eq!(base_url("build-1.example"), "http://build-1.example:8097");
        assert_eq!(base_url("10.0.0.5:9000"), "http://10.0.0.5:9000");
        assert_eq!(base_url("[fd00::1]:9000"), "http://[fd00::1]:9000");
        assert_eq!(base_url("[fd00::1]"), "http://[fd00::1]:8097");
        assert_eq!(base_url("fd00::1"), "http://[fd00::1]:8097");
    }
}

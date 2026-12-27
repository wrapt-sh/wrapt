//! Pinned mutual TLS 1.3 (D1): self-signed Ed25519 certificates, names and dates ignored, only
//! the key counts. Custom verifiers live here and nowhere else.

use std::{sync::Arc, time::Duration};

use rustls::{
    CertificateError, CommonState, DigitallySignedStruct, DistinguishedName, SignatureScheme,
    client::{
        Resumption,
        danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    },
    crypto::{CryptoProvider, WebPkiSupportedAlgorithms},
    pki_types::{CertificateDer, ServerName, UnixTime},
    server::{
        NoServerSessionStorage,
        danger::{ClientCertVerified, ClientCertVerifier},
    },
};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::{TcpStream, ToSocketAddrs},
    time::timeout,
};

use crate::{ALPN, error::LinkError, key::LinkKey, key::PeerKey};

/// The name every client dials; names are ignored by the verifiers.
const SERVER_NAME: &str = "wrapt-link.invalid";

/// The SubjectPublicKeyInfo of an Ed25519 key up to its 32 key bytes (RFC 8410).
const ED25519_SPKI_PREFIX: [u8; 12] = [
    0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
];

fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

fn refuse() -> rustls::Error {
    rustls::Error::InvalidCertificate(CertificateError::ApplicationVerificationFailure)
}

/// One DER element: `(tag, header length, content length)`.
fn der_header(input: &[u8]) -> Option<(u8, usize, usize)> {
    let tag = *input.first()?;
    let first = *input.get(1)?;
    if first < 0x80 {
        return Some((tag, 2, usize::from(first)));
    }
    let count = usize::from(first & 0x7f);
    if count == 0 || count > 3 {
        return None;
    }
    let mut len = 0usize;
    for byte in input.get(2..2 + count)? {
        len = (len << 8) | usize::from(*byte);
    }
    Some((tag, 2 + count, len))
}

/// The Ed25519 key a certificate carries, or `None` for anything else (another algorithm, a
/// malformed certificate).
fn ed25519_key_of_certificate(cert: &[u8]) -> Option<PeerKey> {
    let (tag, header, len) = der_header(cert)?;
    if tag != 0x30 || header + len != cert.len() {
        return None;
    }
    let tbs_all = &cert[header..];
    let (tag, header, len) = der_header(tbs_all)?;
    if tag != 0x30 {
        return None;
    }
    let mut rest = tbs_all.get(header..header + len)?;
    // Optional [0] version, then serial, signature, issuer, validity, subject.
    if rest.first() == Some(&0xa0) {
        let (_, h, l) = der_header(rest)?;
        rest = rest.get(h + l..)?;
    }
    for expected in [0x02, 0x30, 0x30, 0x30, 0x30] {
        let (tag, h, l) = der_header(rest)?;
        if tag != expected {
            return None;
        }
        rest = rest.get(h + l..)?;
    }
    let (tag, h, l) = der_header(rest)?;
    if tag != 0x30 {
        return None;
    }
    let spki = rest.get(..h + l)?;
    let key = spki.strip_prefix(&ED25519_SPKI_PREFIX)?;
    Some(PeerKey(key.try_into().ok()?))
}

/// The key the peer proved in the handshake, from the certificate it presented.
#[must_use]
pub fn peer_key_of(conn: &CommonState) -> Option<PeerKey> {
    let certs = conn.peer_certificates()?;
    match certs {
        [one] => ed25519_key_of_certificate(one.as_ref()),
        _ => None,
    }
}

/// Accepts exactly one certificate whose key is Ed25519 and, when pinned, equal to the pinned
/// key; verifies the TLS 1.3 handshake signature with Ed25519 only. Serves both the client's
/// check of the server and the server's check of the client.
#[derive(Debug, Clone)]
pub struct PinVerifier {
    pinned: Option<PeerKey>,
    algs: WebPkiSupportedAlgorithms,
}

impl PinVerifier {
    /// Accepts only `key`.
    #[must_use]
    pub fn pinned(key: PeerKey) -> Self {
        Self {
            pinned: Some(key),
            algs: provider().signature_verification_algorithms,
        }
    }

    /// Accepts any single Ed25519 certificate; the caller maps the proven key to a record.
    #[must_use]
    pub fn any_ed25519() -> Self {
        Self {
            pinned: None,
            algs: provider().signature_verification_algorithms,
        }
    }

    fn check(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
    ) -> Result<(), rustls::Error> {
        if !intermediates.is_empty() {
            return Err(refuse());
        }
        let key = ed25519_key_of_certificate(end_entity.as_ref()).ok_or_else(refuse)?;
        match &self.pinned {
            Some(pinned) if *pinned != key => Err(refuse()),
            _ => Ok(()),
        }
    }

    fn signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.check(cert, &[])?;
        if dss.scheme != SignatureScheme::ED25519 {
            return Err(rustls::Error::PeerIncompatible(
                rustls::PeerIncompatible::NoSignatureSchemesInCommon,
            ));
        }
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.algs)
    }
}

fn no_tls12() -> rustls::Error {
    rustls::Error::PeerIncompatible(rustls::PeerIncompatible::Tls12NotOffered)
}

impl ServerCertVerifier for PinVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        self.check(end_entity, intermediates)?;
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Err(no_tls12())
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SignatureScheme::ED25519]
    }
}

impl ClientCertVerifier for PinVerifier {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> Result<ClientCertVerified, rustls::Error> {
        self.check(end_entity, intermediates)?;
        Ok(ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Err(no_tls12())
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SignatureScheme::ED25519]
    }
}

fn tls_error(e: &rustls::Error) -> LinkError {
    LinkError::Tls(e.to_string())
}

/// A client config that presents `own` and accepts the server `verifier` accepts.
///
/// # Errors
/// [`LinkError::Tls`] when rustls rejects the configuration.
pub fn client_config_with_verifier(
    own: &LinkKey,
    verifier: Arc<dyn ServerCertVerifier>,
) -> Result<Arc<rustls::ClientConfig>, LinkError> {
    let (chain, key) = own.identity();
    let mut config = rustls::ClientConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| tls_error(&e))?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_client_auth_cert(chain, key)
        .map_err(|e| tls_error(&e))?;
    config.alpn_protocols = vec![ALPN.to_vec()];
    config.resumption = Resumption::disabled();
    config.enable_early_data = false;
    Ok(Arc::new(config))
}

/// A server config that presents `own` and requires a client certificate `verifier` accepts.
///
/// # Errors
/// [`LinkError::Tls`] when rustls rejects the configuration.
pub fn server_config_with_verifier(
    own: &LinkKey,
    verifier: Arc<dyn ClientCertVerifier>,
) -> Result<Arc<rustls::ServerConfig>, LinkError> {
    let (chain, key) = own.identity();
    let mut config = rustls::ServerConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| tls_error(&e))?
        .with_client_cert_verifier(verifier)
        .with_single_cert(chain, key)
        .map_err(|e| tls_error(&e))?;
    config.alpn_protocols = vec![ALPN.to_vec()];
    config.send_tls13_tickets = 0;
    config.session_storage = Arc::new(NoServerSessionStorage {});
    config.max_early_data_size = 0;
    Ok(Arc::new(config))
}

/// The dialing side's config: presents `own`, pins `pinned` as the server's key.
///
/// # Errors
/// [`LinkError::Tls`] when rustls rejects the configuration.
pub fn client_config(
    own: &LinkKey,
    pinned: PeerKey,
) -> Result<Arc<rustls::ClientConfig>, LinkError> {
    client_config_with_verifier(own, Arc::new(PinVerifier::pinned(pinned)))
}

/// A server that serves only the machine or Wrapt holding `pinned`.
///
/// # Errors
/// [`LinkError::Tls`] when rustls rejects the configuration.
pub fn server_config_pinned(
    own: &LinkKey,
    pinned: PeerKey,
) -> Result<Arc<rustls::ServerConfig>, LinkError> {
    server_config_with_verifier(own, Arc::new(PinVerifier::pinned(pinned)))
}

/// Wrapt's acceptor: any single Ed25519 certificate, proven by the handshake signature; the
/// caller maps the proven key ([`peer_key_of`]) to a live pairing.
///
/// # Errors
/// [`LinkError::Tls`] when rustls rejects the configuration.
pub fn server_config_any_ed25519(own: &LinkKey) -> Result<Arc<rustls::ServerConfig>, LinkError> {
    server_config_with_verifier(own, Arc::new(PinVerifier::any_ed25519()))
}

fn server_name() -> ServerName<'static> {
    ServerName::DnsName(
        rustls::pki_types::DnsName::try_from(SERVER_NAME)
            .unwrap_or_else(|_| unreachable!("a constant valid name")),
    )
}

/// Runs the TLS client handshake over `io` within `limit`.
///
/// # Errors
/// [`LinkError::KeyRefused`] for a server with another key, [`LinkError::Timeout`], or another
/// TLS failure.
pub async fn tls_connect<IO>(
    io: IO,
    config: Arc<rustls::ClientConfig>,
    limit: Duration,
) -> Result<tokio_rustls::client::TlsStream<IO>, LinkError>
where
    IO: AsyncRead + AsyncWrite + Unpin,
{
    let connector = tokio_rustls::TlsConnector::from(config);
    let stream = timeout(limit, connector.connect(server_name(), io))
        .await
        .map_err(|_| LinkError::Timeout)?
        .map_err(LinkError::from_io)?;
    if stream.get_ref().1.alpn_protocol() != Some(ALPN) {
        return Err(LinkError::Alpn);
    }
    Ok(stream)
}

/// Runs the TLS server handshake over `io` within [`HANDSHAKE_TIMEOUT`](crate::HANDSHAKE_TIMEOUT)
/// and returns the stream with the key the client proved.
///
/// # Errors
/// [`LinkError::KeyRefused`] for a client the config refuses, [`LinkError::Timeout`], or
/// another TLS failure.
pub async fn tls_accept<IO>(
    io: IO,
    config: Arc<rustls::ServerConfig>,
) -> Result<(tokio_rustls::server::TlsStream<IO>, PeerKey), LinkError>
where
    IO: AsyncRead + AsyncWrite + Unpin,
{
    let acceptor = tokio_rustls::TlsAcceptor::from(config);
    let stream = timeout(crate::HANDSHAKE_TIMEOUT, acceptor.accept(io))
        .await
        .map_err(|_| LinkError::Timeout)?
        .map_err(LinkError::from_io)?;
    let conn = stream.get_ref().1;
    if conn.alpn_protocol() != Some(ALPN) {
        return Err(LinkError::Alpn);
    }
    let key = peer_key_of(conn).ok_or(LinkError::KeyRefused)?;
    Ok((stream, key))
}

/// Dials `addr` over TCP and runs the TLS client handshake, both within `limit`.
///
/// # Errors
/// As [`tls_connect`], and [`LinkError::Io`] when TCP fails.
pub async fn dial_tls(
    addr: impl ToSocketAddrs,
    config: Arc<rustls::ClientConfig>,
    limit: Duration,
) -> Result<tokio_rustls::client::TlsStream<TcpStream>, LinkError> {
    let started = tokio::time::Instant::now();
    let tcp = timeout(limit, TcpStream::connect(addr))
        .await
        .map_err(|_| LinkError::Timeout)?
        .map_err(LinkError::from_io)?;
    let _ = tcp.set_nodelay(true);
    tls_connect(tcp, config, limit.saturating_sub(started.elapsed())).await
}

/// Runs the TLS server handshake over an accepted TCP connection.
///
/// # Errors
/// As [`tls_accept`].
pub async fn accept_tls(
    tcp: TcpStream,
    config: Arc<rustls::ServerConfig>,
) -> Result<(tokio_rustls::server::TlsStream<TcpStream>, PeerKey), LinkError> {
    let _ = tcp.set_nodelay(true);
    tls_accept(tcp, config).await
}

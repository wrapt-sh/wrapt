//! ECDSA P-256 tunnel CA, persisted locally by the gateway's development tools.

use std::{
    fmt,
    fs::{self, OpenOptions},
    io::Write,
    path::Path,
    time::Duration,
};

use jiff::Timestamp;
use rcgen::{
    BasicConstraints, CertificateParams, DistinguishedName, DnType, DnValue,
    ExtendedKeyUsagePurpose, IsCa, Issuer, KeyIdMethod, KeyPair, KeyUsagePurpose,
    PKCS_ECDSA_P256_SHA256, PublicKeyData, SanType,
};
use x509_parser::{der_parser::ber::Tag, extensions::ParsedExtension, prelude::*};

use crate::{
    TunnelError, TunnelIdentity,
    timing::{CERT_CLOCK_SKEW, TUNNEL_CERT_VALIDITY},
};

/// Tunnel CA and its signing key. Debug output never includes the private key.
pub struct TunnelCa {
    issuer: Issuer<'static, KeyPair>,
    certificate: String,
    since: Timestamp,
}

impl fmt::Debug for TunnelCa {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TunnelCa")
            .field("issuer", &self.issuer)
            .finish_non_exhaustive()
    }
}

/// A newly issued key and certificate. Validity is expressed at X.509's second precision.
#[derive(Clone)]
pub struct IssuedCert {
    /// PEM-encoded certificate.
    pub cert_pem: String,
    /// Secret PKCS#8 private key, PEM-encoded.
    pub key_pem: String,
    /// Inclusive start of validity (backdated for clock skew).
    pub not_before: Timestamp,
    /// End of validity.
    pub not_after: Timestamp,
}

impl fmt::Debug for IssuedCert {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IssuedCert")
            .field("cert_pem", &self.cert_pem)
            .field("key_pem", &"[redacted]")
            .field("not_before", &self.not_before)
            .field("not_after", &self.not_after)
            .finish()
    }
}

impl TunnelCa {
    /// Generates a P-256 CA, CN `Wrapt tunnel CA`, valid for five calendar years.
    ///
    /// # Errors
    /// Returns [`TunnelError`] on key generation failure or a date outside the X.509 range.
    pub fn generate(now: Timestamp) -> Result<Self, TunnelError> {
        let after = now
            .to_zoned(jiff::tz::TimeZone::UTC)
            .checked_add(jiff::Span::new().years(5))
            .map_err(time_error)?
            .timestamp();
        let mut dn = DistinguishedName::new();
        dn.push(DnType::CommonName, "Wrapt tunnel CA");
        let mut params = CertificateParams::new(Vec::<String>::new())?;
        params.distinguished_name = dn;
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        set_validity(&mut params, now, after)?;
        let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)?;
        let certificate = params.self_signed(&key)?.pem();
        Ok(Self {
            issuer: Issuer::new(params, key),
            certificate,
            since: Timestamp::from_second(now.as_second()).map_err(time_error)?,
        })
    }

    /// Restores a P-256 CA, checking its CA usage and that the private key matches the certificate.
    ///
    /// # Errors
    /// Returns [`TunnelError`] for malformed PEM, a non-CA certificate, or a mismatched key.
    pub fn from_pem(cert_pem: &str, key_pem: &str) -> Result<Self, TunnelError> {
        let key = KeyPair::from_pem(key_pem)?;
        let (rest, pem) = parse_x509_pem(cert_pem.as_bytes()).map_err(cert_error)?;
        if pem.label != "CERTIFICATE" || !rest.iter().all(u8::is_ascii_whitespace) {
            return Err(cert_error("expected one CA certificate"));
        }
        let (rest, cert) = X509Certificate::from_der(&pem.contents).map_err(cert_error)?;
        if !rest.is_empty()
            || key.algorithm() != &PKCS_ECDSA_P256_SHA256
            || key.subject_public_key_info() != cert.public_key().raw
        {
            return Err(cert_error("CA certificate and P-256 key do not match"));
        }
        if !cert
            .basic_constraints()
            .map_err(cert_error)?
            .is_some_and(|bc| bc.value.ca)
            || !cert
                .key_usage()
                .map_err(cert_error)?
                .is_some_and(|usage| usage.value.key_cert_sign())
        {
            return Err(cert_error("certificate cannot sign tunnel certificates"));
        }
        // rcgen's PEM issuer loader needs its optional x509-parser feature. Reconstruct the
        // issuer from our already-declared parser instead of changing dependency features.
        let mut params = CertificateParams::new(Vec::<String>::new())?;
        params.distinguished_name = distinguished_name(&cert)?;
        params.key_usages = vec![KeyUsagePurpose::KeyCertSign];
        for extension in cert.extensions() {
            if let ParsedExtension::SubjectKeyIdentifier(id) = extension.parsed_extension() {
                params.key_identifier_method = KeyIdMethod::PreSpecified(id.0.to_vec());
            }
        }
        Ok(Self {
            issuer: Issuer::new(params, key),
            certificate: cert_pem.to_owned(),
            since: Timestamp::from_second(cert.validity().not_before.timestamp())
                .map_err(time_error)?,
        })
    }

    /// Since when there is this CA, to the second: no certificate of it is older.
    #[must_use]
    pub const fn since(&self) -> Timestamp {
        self.since
    }

    /// The public CA certificate in PEM form.
    #[must_use]
    pub fn cert_pem(&self) -> String {
        self.certificate.clone()
    }

    /// The secret CA signing key in PKCS#8 PEM form.
    #[must_use]
    pub fn key_pem(&self) -> String {
        self.issuer.key().serialize_pem()
    }

    /// Creates `ca.pem` and `ca.key`, refusing to overwrite either. The key is created mode 0600
    /// on Unix, before any key bytes are written (rather than chmod after creation).
    ///
    /// # Errors
    /// Returns [`TunnelError::Io`] on a filesystem failure or an existing file.
    pub fn write_dir(&self, dir: impl AsRef<Path>) -> Result<(), TunnelError> {
        let dir = dir.as_ref();
        fs::create_dir_all(dir)?;
        let mut key_options = OpenOptions::new();
        key_options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            key_options.mode(0o600);
        }
        let mut key = key_options.open(dir.join("ca.key"))?;
        key.write_all(self.key_pem().as_bytes())?;
        let mut cert = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(dir.join("ca.pem"))?;
        cert.write_all(self.certificate.as_bytes())?;
        Ok(())
    }

    /// Loads `ca.pem` and `ca.key` from a directory.
    ///
    /// # Errors
    /// Returns [`TunnelError`] on a read error or invalid CA/key pair.
    pub fn load_dir(dir: impl AsRef<Path>) -> Result<Self, TunnelError> {
        let dir = dir.as_ref();
        Self::from_pem(
            &fs::read_to_string(dir.join("ca.pem"))?,
            &fs::read_to_string(dir.join("ca.key"))?,
        )
    }

    /// Issues a new client-auth key and certificate for this exact machine incarnation.
    /// Valid from `now - 5 minutes` until `now + 24 hours`.
    ///
    /// # Errors
    /// Returns [`TunnelError`] for invalid identity, time or key generation failure.
    pub fn issue_client(
        &self,
        identity: &TunnelIdentity,
        now: Timestamp,
    ) -> Result<IssuedCert, TunnelError> {
        identity.validate()?;
        let mut dn = DistinguishedName::new();
        dn.push(DnType::CommonName, identity.sandbox_id.clone());
        let mut params = CertificateParams::new(Vec::<String>::new())?;
        params.distinguished_name = dn;
        params.subject_alt_names = vec![SanType::URI(identity.to_uri().try_into()?)];
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
        params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        self.issue(params, now, TUNNEL_CERT_VALIDITY)
    }

    /// Issues a server-auth certificate with exactly the requested DNS SAN.
    ///
    /// # Errors
    /// Returns [`TunnelError`] for an invalid DNS name, validity or key generation failure.
    pub fn issue_server(
        &self,
        dns_name: &str,
        now: Timestamp,
        validity: Duration,
    ) -> Result<IssuedCert, TunnelError> {
        let mut dn = DistinguishedName::new();
        dn.push(DnType::CommonName, dns_name);
        let mut params = CertificateParams::new(Vec::<String>::new())?;
        params.distinguished_name = dn;
        params.subject_alt_names = vec![SanType::DnsName(dns_name.try_into()?)];
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        self.issue(params, now, validity)
    }

    fn issue(
        &self,
        mut params: CertificateParams,
        now: Timestamp,
        validity: Duration,
    ) -> Result<IssuedCert, TunnelError> {
        let not_before = now.checked_sub(CERT_CLOCK_SKEW).map_err(time_error)?;
        let not_after = now.checked_add(validity).map_err(time_error)?;
        if not_after.as_second() <= now.as_second() {
            return Err(time_error("validity must be at least one second"));
        }
        set_validity(&mut params, not_before, not_after)?;
        let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)?;
        Ok(IssuedCert {
            cert_pem: params.signed_by(&key, &self.issuer)?.pem(),
            key_pem: key.serialize_pem(),
            not_before: Timestamp::from_second(not_before.as_second()).map_err(time_error)?,
            not_after: Timestamp::from_second(not_after.as_second()).map_err(time_error)?,
        })
    }
}

fn set_validity(
    params: &mut CertificateParams,
    before: Timestamp,
    after: Timestamp,
) -> Result<(), TunnelError> {
    params.not_before = ASN1Time::from_timestamp(before.as_second())
        .map_err(time_error)?
        .to_datetime();
    params.not_after = ASN1Time::from_timestamp(after.as_second())
        .map_err(time_error)?
        .to_datetime();
    Ok(())
}

fn cert_error(error: impl fmt::Display) -> TunnelError {
    TunnelError::Certificate(error.to_string())
}
fn time_error(error: impl fmt::Display) -> TunnelError {
    TunnelError::Time(error.to_string())
}

fn distinguished_name(cert: &X509Certificate<'_>) -> Result<DistinguishedName, TunnelError> {
    let mut dn = DistinguishedName::new();
    for rdn in cert.subject().iter() {
        let mut attributes = rdn.iter();
        let attr = attributes
            .next()
            .ok_or_else(|| cert_error("empty CA name attribute"))?;
        if attributes.next().is_some() {
            return Err(cert_error("multi-valued CA name attribute"));
        }
        let oid: Vec<_> = attr
            .attr_type()
            .iter()
            .ok_or_else(|| cert_error("invalid CA name OID"))?
            .collect();
        let kind = DnType::from_oid(&oid);
        if dn.get(&kind).is_some() {
            return Err(cert_error("duplicate CA name attribute"));
        }
        let data = attr.attr_value().data;
        let text = || std::str::from_utf8(data).map_err(cert_error);
        let value = match attr.attr_value().header.tag() {
            Tag::Utf8String => DnValue::Utf8String(text()?.to_owned()),
            Tag::PrintableString => DnValue::PrintableString(text()?.try_into()?),
            Tag::Ia5String => DnValue::Ia5String(text()?.try_into()?),
            Tag::T61String => DnValue::TeletexString(text()?.try_into()?),
            Tag::BmpString => {
                DnValue::BmpString(rcgen::string::BmpString::from_utf16be(data.to_vec())?)
            }
            Tag::UniversalString => DnValue::UniversalString(
                rcgen::string::UniversalString::from_utf32be(data.to_vec())?,
            ),
            _ => return Err(cert_error("unsupported CA name encoding")),
        };
        dn.push(kind, value);
    }
    Ok(dn)
}

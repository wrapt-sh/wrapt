//! Load the tunnel credentials and persist renewed credentials privately on tmpfs.
//!
//! Identity validation belongs to wrapt-tunnel-api. This module only decodes PEM and reads
//! the two DER validity fields to schedule renewal; rustls verifies trust and key consistency.

use std::io::Write;
use std::path::Path;
use std::time::Duration;

use jiff::Timestamp;
use tonic::transport::{Certificate, ClientTlsConfig, Endpoint, Identity};
use wrapt_tunnel_api::{TunnelIdentity, identity_from_cert_der, timing::TUNNEL_CERT_RENEW_AFTER};

use crate::Error;

pub(crate) struct Credentials {
    pub ca: Vec<u8>,
    pub cert: String,
    pub key: String,
    pub identity: TunnelIdentity,
    pub not_before: Timestamp,
    pub not_after: Timestamp,
}

impl Credentials {
    pub fn load(dir: &Path) -> Result<Self, Error> {
        let cert = std::fs::read_to_string(dir.join("cert.pem"))?;
        let key = std::fs::read_to_string(dir.join("key.pem"))?;
        let (identity, not_before, not_after) = parse(&cert)?;
        Ok(Self {
            ca: std::fs::read(dir.join("ca.pem"))?,
            cert,
            key,
            identity,
            not_before,
            not_after,
        })
    }

    pub fn renew_after(&self, now: Timestamp) -> Duration {
        let life = self
            .not_after
            .as_second()
            .saturating_sub(self.not_before.as_second());
        let two_thirds = life.saturating_mul(2) / 3;
        let interval =
            two_thirds.min(i64::try_from(TUNNEL_CERT_RENEW_AFTER.as_secs()).unwrap_or(i64::MAX));
        let due = self.not_before.as_second().saturating_add(interval);
        Duration::from_secs(u64::try_from(due.saturating_sub(now.as_second())).unwrap_or(0))
    }
}

pub(crate) fn save(
    dir: &Path,
    cert: &str,
    key: &str,
    expected: &TunnelIdentity,
) -> Result<(), Error> {
    let (identity, _, _) = parse(cert)?;
    if identity != *expected {
        return Err(Error::Message("renewal changed tunnel identity".into()));
    }
    // Parse and check the key against the certificate before replacing working credentials.
    Endpoint::from_static("https://tunnel.sb.wrapt.example").tls_config(
        ClientTlsConfig::new()
            .ca_certificate(Certificate::from_pem(std::fs::read(dir.join("ca.pem"))?))
            .identity(Identity::from_pem(cert, key)),
    )?;
    // Prepare both before replacing either. Each rename is atomic; reconnects reload only after
    // this function completes, so they never observe a half-written pair.
    let suffix = uuid::Uuid::new_v4().to_string();
    let cert_tmp = dir.join(format!(".cert-{suffix}"));
    let key_tmp = dir.join(format!(".key-{suffix}"));
    let result = (|| {
        write_private(&cert_tmp, cert.as_bytes())?;
        write_private(&key_tmp, key.as_bytes())?;
        std::fs::rename(&key_tmp, dir.join("key.pem"))?;
        std::fs::rename(&cert_tmp, dir.join("cert.pem"))?;
        Ok(())
    })();
    let _ = std::fs::remove_file(cert_tmp);
    let _ = std::fs::remove_file(key_tmp);
    result
}

fn write_private(path: &Path, bytes: &[u8]) -> Result<(), Error> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

fn invalid() -> Error {
    Error::Message("invalid tunnel certificate encoding or validity".into())
}

fn parse(cert: &str) -> Result<(TunnelIdentity, Timestamp, Timestamp), Error> {
    let der = pem_der(cert)?;
    let identity = identity_from_cert_der(&der)?;
    let mut certificate = der.as_slice();
    let (_, mut body) = tlv(&mut certificate)?;
    let (_, mut tbs) = tlv(&mut body)?;
    if tbs.first() == Some(&0xa0) {
        tlv(&mut tbs)?;
    }
    // serialNumber, signature, issuer; the following sequence is validity.
    for _ in 0..3 {
        tlv(&mut tbs)?;
    }
    let (tag, mut validity) = tlv(&mut tbs)?;
    if tag != 0x30 {
        return Err(invalid());
    }
    let before = time(tlv(&mut validity)?)?;
    let after = time(tlv(&mut validity)?)?;
    if after <= before {
        return Err(invalid());
    }
    Ok((identity, before, after))
}

fn pem_der(pem: &str) -> Result<Vec<u8>, Error> {
    let body = pem
        .split_once("-----BEGIN CERTIFICATE-----")
        .ok_or_else(invalid)?
        .1
        .split_once("-----END CERTIFICATE-----")
        .ok_or_else(invalid)?
        .0;
    let mut output = Vec::new();
    let mut bits = 0_u32;
    let mut count = 0_u32;
    let mut padding = false;
    for byte in body.bytes().filter(|b| !b.is_ascii_whitespace()) {
        if byte == b'=' {
            padding = true;
            continue;
        }
        if padding {
            return Err(invalid());
        }
        let n = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return Err(invalid()),
        };
        bits = (bits << 6) | u32::from(n);
        count += 6;
        if count >= 8 {
            count -= 8;
            output.push(u8::try_from((bits >> count) & 255).map_err(|_| invalid())?);
        }
    }
    Ok(output)
}

fn tlv<'a>(input: &mut &'a [u8]) -> Result<(u8, &'a [u8]), Error> {
    let tag = *input.first().ok_or_else(invalid)?;
    let length = *input.get(1).ok_or_else(invalid)?;
    *input = input.get(2..).ok_or_else(invalid)?;
    let length = if length < 128 {
        usize::from(length)
    } else {
        let count = usize::from(length & 127);
        if count == 0 || count > std::mem::size_of::<usize>() {
            return Err(invalid());
        }
        let bytes = input.get(..count).ok_or_else(invalid)?;
        let mut n = 0_usize;
        for byte in bytes {
            n = n
                .checked_mul(256)
                .and_then(|n| n.checked_add(usize::from(*byte)))
                .ok_or_else(invalid)?;
        }
        *input = input.get(count..).ok_or_else(invalid)?;
        n
    };
    let value = input.get(..length).ok_or_else(invalid)?;
    *input = input.get(length..).ok_or_else(invalid)?;
    Ok((tag, value))
}

fn time((tag, bytes): (u8, &[u8])) -> Result<Timestamp, Error> {
    let raw = std::str::from_utf8(bytes).map_err(|_| invalid())?;
    if !raw.ends_with('Z') || !raw[..raw.len() - 1].bytes().all(|b| b.is_ascii_digit()) {
        return Err(invalid());
    }
    let raw = match (tag, raw.len()) {
        (0x17, 13) => format!("{}{raw}", if &raw[..2] < "50" { "20" } else { "19" }),
        (0x18, 15) => raw.to_owned(),
        _ => return Err(invalid()),
    };
    format!(
        "{}-{}-{}T{}:{}:{}Z",
        &raw[..4],
        &raw[4..6],
        &raw[6..8],
        &raw[8..10],
        &raw[10..12],
        &raw[12..14]
    )
    .parse()
    .map_err(|_| invalid())
}

#[cfg(test)]
mod tests {
    use super::*;
    use wrapt_tunnel_api::TunnelCa;

    #[test]
    fn renewal_uses_the_earlier_interval_and_overdue_is_immediate() {
        let now = crate::now();
        let ca = TunnelCa::generate(now).unwrap();
        let identity = TunnelIdentity::new("th-27", "TH-27", "machine-1").unwrap();
        let issued = ca.issue_client(&identity, now).unwrap();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("ca.pem"), ca.cert_pem()).unwrap();
        std::fs::write(dir.path().join("cert.pem"), &issued.cert_pem).unwrap();
        std::fs::write(dir.path().join("key.pem"), &issued.key_pem).unwrap();
        let mut credentials = Credentials::load(dir.path()).unwrap();
        assert_eq!(credentials.not_before, issued.not_before);
        assert_eq!(credentials.not_after, issued.not_after);
        assert_eq!(
            credentials.renew_after(credentials.not_before),
            TUNNEL_CERT_RENEW_AFTER
        );
        assert_eq!(
            credentials.renew_after(credentials.not_after),
            Duration::ZERO
        );
        credentials.not_after = credentials
            .not_before
            .checked_add(jiff::SignedDuration::from_secs(300))
            .unwrap();
        assert_eq!(
            credentials.renew_after(credentials.not_before),
            Duration::from_secs(200)
        );
    }

    #[test]
    fn renewal_rejects_mismatched_keys_without_replacing_credentials() {
        let now = crate::now();
        let ca = TunnelCa::generate(now).unwrap();
        let identity = TunnelIdentity::new("th-27", "TH-27", "machine-1").unwrap();
        let original = ca.issue_client(&identity, now).unwrap();
        let renewed = ca.issue_client(&identity, now).unwrap();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("ca.pem"), ca.cert_pem()).unwrap();
        std::fs::write(dir.path().join("cert.pem"), &original.cert_pem).unwrap();
        std::fs::write(dir.path().join("key.pem"), &original.key_pem).unwrap();
        assert!(save(dir.path(), &renewed.cert_pem, &original.key_pem, &identity).is_err());
        assert_eq!(
            std::fs::read_to_string(dir.path().join("cert.pem")).unwrap(),
            original.cert_pem
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("key.pem")).unwrap(),
            original.key_pem
        );
        let foreign = ca
            .issue_client(
                &TunnelIdentity::new("th-28", "TH-28", "machine-2").unwrap(),
                now,
            )
            .unwrap();
        assert!(save(dir.path(), &foreign.cert_pem, &foreign.key_pem, &identity).is_err());
    }
}

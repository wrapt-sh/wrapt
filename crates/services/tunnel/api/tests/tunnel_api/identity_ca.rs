#![allow(clippy::unwrap_used)]

use std::time::Duration;

use jiff::Timestamp;
use rcgen::{CertificateParams, DistinguishedName, DnType, KeyPair, SanType};
use rstest::rstest;
use wrapt_tunnel_api::{TunnelCa, TunnelIdentity, identity_from_cert_der};
use x509_parser::{extensions::GeneralName, prelude::*};

fn now() -> Timestamp {
    "2026-10-25T12:00:00Z".parse().unwrap()
}

fn identity() -> TunnelIdentity {
    TunnelIdentity::new("th-1", "TH-1", "machine-1").unwrap()
}

#[rstest]
#[case("th-1", "TH-1", "machine-1", true)]
#[case("a", "TH-123", "A_Z.x-9", true)]
#[case("", "TH-1", "machine-1", false)]
#[case("-th", "TH-1", "machine-1", false)]
#[case("Th-1", "TH-1", "machine-1", false)]
#[case("th_1", "TH-1", "machine-1", false)]
#[case("th-1", "th-1", "machine-1", false)]
#[case("th-1", "TH-0", "machine-1", false)]
#[case("th-1", "TH-01", "machine-1", false)]
#[case("th-1", "TH-+1", "machine-1", false)]
#[case("th-1", "TH-1\n", "machine-1", false)]
#[case("th-1", "TH-1", "", false)]
#[case("th-1", "TH-1", "machine:1", false)]
#[case("th-1", "TH-1", "machine/1", false)]
#[case("th-1", "TH-1", "mächine", false)]
fn identity_validation(
    #[case] sandbox: &str,
    #[case] thread: &str,
    #[case] machine: &str,
    #[case] valid: bool,
) {
    let result = TunnelIdentity::new(sandbox, thread, machine);
    assert_eq!(result.is_ok(), valid);
    if let Ok(identity) = result {
        assert_eq!(
            TunnelIdentity::from_uri(&identity.to_uri()).unwrap(),
            identity
        );
    }
}

#[test]
fn identity_length_boundaries() {
    assert!(TunnelIdentity::new("a".repeat(63), "TH-1", "m".repeat(128)).is_ok());
    assert!(TunnelIdentity::new("a".repeat(64), "TH-1", "m").is_err());
    assert!(TunnelIdentity::new("a", "TH-1", "m".repeat(129)).is_err());
}

#[rstest]
#[case("urn:harness:tunnel:th-1:TH-1:machine-1:extra")]
#[case("urn:harness:tunnel:th-1:TH-1")]
#[case("URN:harness:tunnel:th-1:TH-1:machine-1")]
#[case("urn:harness:tunnel:th-1:TH-1:machine%2D1")]
#[case("urn:harness:tunnel:th-1:TH-1:machine-1#fragment")]
#[case(" urn:harness:tunnel:th-1:TH-1:machine-1")]
fn identity_uri_refusals(#[case] uri: &str) {
    assert!(TunnelIdentity::from_uri(uri).is_err());
}

fn der_from_pem(pem: &str) -> Vec<u8> {
    parse_x509_pem(pem.as_bytes()).unwrap().1.contents
}

#[test]
fn ca_issues_client_identity_validity_and_eku() {
    let ca = TunnelCa::generate(now()).unwrap();
    let issued = ca.issue_client(&identity(), now()).unwrap();
    let der = der_from_pem(&issued.cert_pem);
    assert_eq!(identity_from_cert_der(&der).unwrap(), identity());
    assert_eq!(issued.not_before.as_second(), now().as_second() - 300);
    assert_eq!(issued.not_after.as_second(), now().as_second() + 24 * 3600);
    let (_, cert) = X509Certificate::from_der(&der).unwrap();
    let sans = &cert
        .subject_alternative_name()
        .unwrap()
        .unwrap()
        .value
        .general_names;
    assert_eq!(
        sans,
        &[GeneralName::URI("urn:harness:tunnel:th-1:TH-1:machine-1")]
    );
    assert_eq!(
        cert.subject()
            .iter_common_name()
            .next()
            .unwrap()
            .as_str()
            .unwrap(),
        "th-1"
    );
    assert_eq!(
        cert.validity().not_before.timestamp(),
        issued.not_before.as_second()
    );
    assert_eq!(
        cert.validity().not_after.timestamp(),
        issued.not_after.as_second()
    );
    let eku = cert.extended_key_usage().unwrap().unwrap();
    assert!(eku.value.client_auth);
    assert!(!eku.value.server_auth);
    let ca_der = der_from_pem(&ca.cert_pem());
    let (_, ca_cert) = X509Certificate::from_der(&ca_der).unwrap();
    assert!(ca_cert.basic_constraints().unwrap().unwrap().value.ca);
    assert_eq!(
        ca_cert
            .subject()
            .iter_common_name()
            .next()
            .unwrap()
            .as_str()
            .unwrap(),
        "Wrapt tunnel CA"
    );
    assert!(ca_cert.validity().not_after.timestamp() >= now().as_second() + 5 * 365 * 86400);
}

#[test]
fn ca_pem_roundtrip_and_key_mismatch_refused() {
    let ca = TunnelCa::generate(now()).unwrap();
    let restored = TunnelCa::from_pem(&ca.cert_pem(), &ca.key_pem()).unwrap();
    assert_eq!(restored.cert_pem(), ca.cert_pem());
    assert_eq!(restored.key_pem(), ca.key_pem());
    assert_eq!(ca.since().as_second(), now().as_second());
    assert_eq!(restored.since(), ca.since());
    let client = restored.issue_client(&identity(), now()).unwrap();
    assert_eq!(
        identity_from_cert_der(&der_from_pem(&client.cert_pem)).unwrap(),
        identity()
    );
    let other = TunnelCa::generate(now()).unwrap();
    assert!(TunnelCa::from_pem(&ca.cert_pem(), &other.key_pem()).is_err());
    assert!(TunnelCa::from_pem("bad certificate", &ca.key_pem()).is_err());
    assert!(TunnelCa::from_pem(&ca.cert_pem(), "bad key").is_err());
    assert!(TunnelCa::from_pem(&client.cert_pem, &client.key_pem).is_err());
}

fn custom_cert(cn: &str, uris: &[&str]) -> Vec<u8> {
    let key = KeyPair::generate().unwrap();
    let mut params = CertificateParams::default();
    params.distinguished_name = DistinguishedName::new();
    params.distinguished_name.push(DnType::CommonName, cn);
    params.subject_alt_names = uris
        .iter()
        .map(|uri| SanType::URI((*uri).try_into().unwrap()))
        .collect();
    params.self_signed(&key).unwrap().der().to_vec()
}

#[rstest]
#[case("th-2", vec!["urn:harness:tunnel:th-1:TH-1:machine-1"])]
#[case("th-1", vec!["urn:harness:tunnel:th-1:TH-1:machine-1", "urn:harness:tunnel:th-1:TH-1:machine-2"])]
#[case("th-1", vec!["urn:harness:tunnel:th-1:TH-1:machine-1", "https://wrapt.example"])]
#[case("th-1", vec!["https://wrapt.example"])]
#[case("th-1", vec![])]
fn certificate_identity_refusals(#[case] cn: &str, #[case] uris: Vec<&str>) {
    assert!(identity_from_cert_der(&custom_cert(cn, &uris)).is_err());
}

#[test]
fn certificate_der_must_be_complete_and_have_one_cn() {
    let uri = identity().to_uri();
    let mut der = custom_cert("th-1", &[&uri]);
    der.push(0);
    assert!(identity_from_cert_der(&der).is_err());
    assert!(identity_from_cert_der(&[]).is_err());
    let key = KeyPair::generate().unwrap();
    let mut params = CertificateParams::default();
    params.distinguished_name = DistinguishedName::new();
    params.subject_alt_names = vec![SanType::URI(uri.try_into().unwrap())];
    assert!(identity_from_cert_der(params.self_signed(&key).unwrap().der()).is_err());
}

#[test]
fn server_certificate_dns_san_and_eku() {
    let ca = TunnelCa::generate(now()).unwrap();
    let issued = ca
        .issue_server("tunnel.wrapt.example", now(), Duration::from_secs(3600))
        .unwrap();
    let der = der_from_pem(&issued.cert_pem);
    let (_, cert) = X509Certificate::from_der(&der).unwrap();
    assert_eq!(
        cert.subject_alternative_name()
            .unwrap()
            .unwrap()
            .value
            .general_names,
        vec![GeneralName::DNSName("tunnel.wrapt.example")]
    );
    let eku = cert.extended_key_usage().unwrap().unwrap();
    assert!(eku.value.server_auth);
    assert!(!eku.value.client_auth);
    assert_eq!(issued.not_after.as_second(), now().as_second() + 3600);
}

#[test]
fn ca_rechecks_identity_and_rejects_zero_server_validity() {
    let ca = TunnelCa::generate(now()).unwrap();
    let mut invalid = identity();
    invalid.machine_id = "machine:other".into();
    assert!(ca.issue_client(&invalid, now()).is_err());
    assert!(
        ca.issue_server("tunnel.wrapt.example", now(), Duration::ZERO)
            .is_err()
    );
}

#[cfg(unix)]
#[test]
fn ca_directory_roundtrip_creates_private_key_0600_without_overwrite() {
    use std::os::unix::fs::PermissionsExt;
    let dir = std::env::temp_dir().join(format!("wrapt-tunnel-ca-{}", uuid::Uuid::new_v4()));
    let ca = TunnelCa::generate(now()).unwrap();
    ca.write_dir(&dir).unwrap();
    assert_eq!(
        std::fs::metadata(dir.join("ca.key"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    let restored = TunnelCa::load_dir(&dir).unwrap();
    assert_eq!(restored.cert_pem(), ca.cert_pem());
    assert_eq!(restored.key_pem(), ca.key_pem());
    assert!(ca.write_dir(&dir).is_err());
    std::fs::remove_dir_all(dir).unwrap();
}

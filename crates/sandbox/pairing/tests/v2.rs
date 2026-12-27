//! OV4c T3: `pair.v2`, the link fields of the metadata and the key exports.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::time::{Duration, SystemTime};

use serde_json::json;
use wrapt_runner_pairing::{
    ClientHandshake, HandshakeError, JoinError, JoinRequest, LinkDirection, LinkInfo, MachineKey,
    MachineSession, Metadata, PairingCode, PairingToken, canonical_json, sign_claim, verify_claim,
};

#[path = "ov4b/metadata.rs"]
mod ov4b_metadata;

fn meta(link: Option<Vec<u16>>) -> Metadata {
    Metadata {
        hostname: "build-1.example".into(),
        kind: "docker".into(),
        backend_identity: "docker:ABCD:1234".into(),
        capabilities: json!({"docker_in_thread": false, "cross_thread": false, "arch": ["amd64"]}),
        docker_host: "unix:///var/run/docker.sock".into(),
        k8s: None,
        link,
    }
}

fn at(secs: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000 + secs)
}

fn link_info(direction: LinkDirection) -> LinkInfo {
    LinkInfo {
        direction,
        wrapt_key: MachineKey::generate().unwrap().public_line(),
    }
}

struct Run {
    session: MachineSession,
    key: MachineKey,
    code: PairingCode,
}

fn setup() -> Run {
    let mut session = MachineSession::new(at(0)).unwrap();
    let code = session.current_code(at(0)).unwrap();
    Run {
        session,
        key: MachineKey::generate().unwrap(),
        code,
    }
}

/// A v2 handshake; `tamper` changes the join before the machine sees it.
fn run_v2(
    r: &mut Run,
    link: &LinkInfo,
    core_url: &str,
    tamper: impl FnOnce(&mut JoinRequest),
) -> Result<
    (
        ClientHandshake,
        wrapt_runner_pairing::JoinResponse,
        Option<LinkInfo>,
    ),
    JoinError,
> {
    let mut client =
        ClientHandshake::new_v2(r.code.clone(), core_url, "pair-1", link.clone()).unwrap();
    let hello = r.session.hello(&client.hello_request(), &r.key, at(1))?;
    assert_eq!(hello.protocol, "pair.v2");
    let mut join = client.join_request(&hello).unwrap();
    tamper(&mut join);
    let (resp, joined) = r.session.join(&join, &meta(Some(vec![1])), &r.key, at(2))?;
    Ok((client, resp, joined.link))
}

#[test]
fn v2_succeeds_and_both_sides_agree_on_direction_and_key() {
    let mut r = setup();
    let link = link_info(LinkDirection::WraptDials);
    let (client, resp, joined) = run_v2(&mut r, &link, "", |_| {}).unwrap();
    assert_eq!(joined, Some(link));
    let v = client.finish(&resp).unwrap();
    assert_eq!(v.metadata.link, Some(vec![1]));
    assert_eq!(v.fingerprint, r.key.fingerprint());

    let mut r = setup();
    let link = link_info(LinkDirection::RunnerDials);
    let (_, _, joined) = run_v2(&mut r, &link, "https://core.example", |_| {}).unwrap();
    assert_eq!(joined, Some(link));
}

#[test]
fn tampered_link_fields_or_label_fail_wrapt_mac_and_record_nothing() {
    let link = link_info(LinkDirection::WraptDials);
    for case in 0..3 {
        let mut r = setup();
        let err = run_v2(&mut r, &link, "", |j| match case {
            0 => j.link.as_mut().unwrap().direction = LinkDirection::RunnerDials,
            1 => {
                j.link.as_mut().unwrap().wrapt_key = MachineKey::generate().unwrap().public_line();
            }
            _ => j.core_url = "https://evil.example".into(),
        })
        .unwrap_err();
        assert_eq!(err, JoinError::CodeInvalid);
    }
    // A hello that names the old label cannot be completed as v2: the client refuses the answer.
    let mut r = setup();
    let mut client = ClientHandshake::new(r.code.clone(), "https://c.example", "p").unwrap();
    let hello = r
        .session
        .hello(&client.hello_request(), &r.key, at(1))
        .unwrap();
    assert_eq!(hello.protocol, "pair.v1");
    let mut v2 = ClientHandshake::new_v2(r.code.clone(), "", "p", link).unwrap();
    assert_eq!(
        v2.join_request(&hello).unwrap_err(),
        HandshakeError::Protocol
    );
    // A v1 join that smuggles a link is malformed, and a v1 label on a v2 transcript fails.
    let mut join = client.join_request(&hello).unwrap();
    join.link = Some(link_info(LinkDirection::WraptDials));
    assert_eq!(
        r.session
            .join(&join, &meta(None), &r.key, at(2))
            .unwrap_err(),
        JoinError::Malformed
    );
}

#[test]
fn v2_join_without_a_link_or_with_a_bad_key_is_malformed() {
    let link = link_info(LinkDirection::WraptDials);
    let mut r = setup();
    let err = run_v2(&mut r, &link, "", |j| j.link = None).unwrap_err();
    assert_eq!(err, JoinError::Malformed);
    let mut r = setup();
    let err = run_v2(&mut r, &link, "", |j| {
        j.link.as_mut().unwrap().wrapt_key = "not a key".into();
    })
    .unwrap_err();
    assert_eq!(err, JoinError::Malformed);
}

#[test]
fn v1_still_works_and_stores_no_link() {
    let mut r = setup();
    let mut client = ClientHandshake::new(r.code.clone(), "https://core.example", "p").unwrap();
    let hello = r
        .session
        .hello(&client.hello_request(), &r.key, at(1))
        .unwrap();
    let join = client.join_request(&hello).unwrap();
    assert!(join.link.is_none());
    let (resp, joined) = r.session.join(&join, &meta(None), &r.key, at(2)).unwrap();
    assert_eq!(joined.link, None);
    client.finish(&resp).unwrap();
}

#[test]
fn metadata_link_is_inside_the_mac_and_the_signature() {
    let link = link_info(LinkDirection::RunnerDials);
    let mut r = setup();
    let (client, resp, _) = run_v2(&mut r, &link, "https://c.example", |_| {}).unwrap();
    let mut bad = resp.clone();
    bad.metadata = canonical_json(&meta(Some(vec![1, 2])));
    assert_eq!(client.finish(&bad).unwrap_err(), HandshakeError::MacInvalid);
    let mut bad = resp;
    bad.metadata = canonical_json(&meta(None));
    assert_eq!(client.finish(&bad).unwrap_err(), HandshakeError::MacInvalid);
}

#[test]
fn v1_canonical_encoding_is_byte_identical() {
    let fixed = r#"{"backend_identity":"docker:ABCD:1234","capabilities":{"arch":["amd64"],"cross_thread":false,"docker_in_thread":false},"docker_host":"unix:///var/run/docker.sock","hostname":"build-1.example","kind":"docker"}"#;
    assert_eq!(canonical_json(&meta(None)), fixed);
    let parsed = wrapt_runner_pairing::parse_canonical(fixed).unwrap();
    assert_eq!(parsed.link, None);
    let with = canonical_json(&meta(Some(vec![1])));
    assert!(with.contains(r#""link":[1]"#));
    assert_eq!(
        wrapt_runner_pairing::parse_canonical(&with).unwrap().link,
        Some(vec![1])
    );
}

#[test]
fn claim_with_link_verifies_and_removing_it_after_signing_fails() {
    let k = MachineKey::generate().unwrap();
    let token = PairingToken::generate().unwrap();
    let signed = canonical_json(&meta(Some(vec![1])));
    let req = sign_claim(&k, &token, &signed, 1_800_000_000);
    let ok = verify_claim(&req, at(0)).unwrap();
    assert_eq!(ok.metadata.link, Some(vec![1]));
    let mut r = req;
    r.metadata = canonical_json(&meta(None));
    assert!(verify_claim(&r, at(0)).is_err());
}

#[test]
fn pkcs8_round_trips_through_rustls_and_seeds_are_stable() {
    use rustls::pki_types::PrivatePkcs8KeyDer;
    let k = MachineKey::generate().unwrap();
    let der = k.to_pkcs8_der();
    let signer =
        rustls::crypto::ring::sign::any_eddsa_type(&PrivatePkcs8KeyDer::from(der.as_slice()))
            .unwrap();
    // The key rustls loaded is the machine's key: its signatures verify under the public key.
    let public = signer.public_key().unwrap();
    assert!(public.as_ref().ends_with(k.public().as_bytes()));
    let scheme = signer
        .choose_scheme(&[rustls::SignatureScheme::ED25519])
        .unwrap();
    let sig = scheme.sign(b"hello").unwrap();
    assert!(k.public().verify(b"hello", &sig));
    // The seed round-trips.
    let again = MachineKey::from_seed(*k.seed());
    assert_eq!(again.public_line(), k.public_line());
    assert_eq!(*again.to_pkcs8_der(), *der);
}

#[test]
fn debug_prints_no_secret() {
    let k = MachineKey::generate().unwrap();
    let seed = k.seed();
    let der = k.to_pkcs8_der();
    let shown = format!("{k:?}");
    let hex: String = seed.iter().map(|b| format!("{b:02x}")).collect();
    assert!(!shown.contains(&hex));
    assert!(shown.contains("fingerprint"));
    let der_shown = format!("{der:?}");
    let der_hex: String = der.iter().map(|b| format!("{b:02x}")).collect();
    assert!(!der_shown.contains(&der_hex));
    assert!(!der_shown.contains(&hex));
}

#[test]
fn v1_answer_carries_no_link_and_parses_with_the_frozen_ov4b_parser() {
    let mut r = setup();
    let mut client = ClientHandshake::new(r.code.clone(), "https://core.example", "p").unwrap();
    let hello = r
        .session
        .hello(&client.hello_request(), &r.key, at(1))
        .unwrap();
    let join = client.join_request(&hello).unwrap();
    // The agent always passes its link versions; a `pair.v1` answer must leave them out.
    let (resp, _) = r
        .session
        .join(&join, &meta(Some(vec![1])), &r.key, at(2))
        .unwrap();
    client.finish(&resp).unwrap();
    let old = ov4b_metadata::parse_canonical(&resp.metadata).expect("OV4b parses the answer");
    assert!(!resp.metadata.contains("\"link\""));
    let m = meta(None);
    let expected = ov4b_metadata::Metadata {
        hostname: m.hostname,
        kind: m.kind,
        backend_identity: m.backend_identity,
        capabilities: m.capabilities,
        docker_host: m.docker_host,
    };
    assert_eq!(old, expected);
    assert_eq!(resp.metadata, ov4b_metadata::canonical_json(&expected));
}

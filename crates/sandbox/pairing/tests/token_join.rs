//! OV4d2 T1: `pair.v2-token`, the token form of the link's pairing handshake.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::time::{Duration, SystemTime};

use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use serde_json::json;
use sha2::{Digest, Sha256};
use wrapt_runner_pairing::{
    ClientHandshake, Error, HandshakeError, HelloResponse, JoinError, JoinRequest, JoinResponse,
    LinkDirection, LinkInfo, MachineKey, MachineSession, Metadata, PROTOCOL_V2, PROTOCOL_V2_TOKEN,
    PairingToken, PublicKey, canonical_json,
};

fn meta() -> Metadata {
    Metadata {
        hostname: "build-1.example".into(),
        kind: "docker".into(),
        backend_identity: "docker:ABCD:1234".into(),
        capabilities: json!({"docker_in_thread": false, "cross_thread": false, "arch": ["amd64"]}),
        docker_host: "unix:///var/run/docker.sock".into(),
        k8s: None,
        link: Some(vec![1]),
    }
}

fn at(secs: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000 + secs)
}

struct Run {
    session: MachineSession,
    key: MachineKey,
    token: PairingToken,
    wrapt_key: String,
}

fn setup() -> Run {
    let token = PairingToken::generate().unwrap();
    let wrapt_key = MachineKey::generate().unwrap().public_line();
    let session = MachineSession::with_token(&token, PublicKey::parse(&wrapt_key).unwrap(), at(0));
    Run {
        session,
        key: MachineKey::generate().unwrap(),
        token,
        wrapt_key,
    }
}

fn link(r: &Run, direction: LinkDirection) -> LinkInfo {
    LinkInfo {
        direction,
        wrapt_key: r.wrapt_key.clone(),
    }
}

type Done = (ClientHandshake, JoinResponse, wrapt_runner_pairing::Joined);

/// A token handshake with `token`; `tamper` changes the join before the machine sees it.
fn run_with(
    r: &mut Run,
    token: &PairingToken,
    link: &LinkInfo,
    tamper: impl FnOnce(&mut JoinRequest),
) -> Result<Done, JoinError> {
    let mut client = ClientHandshake::new_token(token, "pair-1", link.clone()).unwrap();
    let hello = r.session.hello(&client.hello_request(), &r.key, at(1))?;
    assert_eq!(hello.protocol, PROTOCOL_V2_TOKEN);
    let mut join = client.join_request(&hello).unwrap();
    tamper(&mut join);
    let (resp, joined) = r.session.join(&join, &meta(), &r.key, at(2))?;
    Ok((client, resp, joined))
}

fn run(r: &mut Run) -> Result<Done, JoinError> {
    let token = r.token.clone();
    let l = link(r, LinkDirection::WraptDials);
    run_with(r, &token, &l, |_| {})
}

#[test]
fn token_handshake_succeeds_and_both_sides_agree() {
    let mut r = setup();
    let (client, resp, joined) = run(&mut r).unwrap();
    assert_eq!(joined.pairing_id, "pair-1");
    assert_eq!(joined.core_url, "");
    assert_eq!(
        joined.link,
        Some(LinkInfo {
            direction: LinkDirection::WraptDials,
            wrapt_key: r.wrapt_key.clone()
        })
    );
    let v = client.finish(&resp).unwrap();
    assert_eq!(v.fingerprint, r.key.fingerprint());
    assert_eq!(v.metadata.link, Some(vec![1]));
}

#[test]
fn another_token_is_code_invalid_and_records_nothing() {
    let mut r = setup();
    let other = PairingToken::generate().unwrap();
    let l = link(&r, LinkDirection::WraptDials);
    let err = run_with(&mut r, &other, &l, |_| {}).unwrap_err();
    assert_eq!(err, JoinError::CodeInvalid);
    // The right token still joins: nothing rotated, nothing burned.
    run(&mut r).unwrap();
}

#[test]
fn tampered_fields_fail_the_wrapt_mac() {
    for case in 0..3 {
        let mut r = setup();
        let token = r.token.clone();
        let l = link(&r, LinkDirection::WraptDials);
        let err = run_with(&mut r, &token, &l, |j| match case {
            0 => j.pairing_id = "pair-2".into(),
            1 => j.core_url = "https://evil.example".into(),
            _ => j.wrapt_nonce = "AAAAAAAAAAAAAAAAAAAAAA".into(),
        })
        .unwrap_err();
        assert!(
            matches!(err, JoinError::CodeInvalid | JoinError::NoHandshake),
            "{err:?}"
        );
    }
    // The direction and the label are under the MAC too: a client that signed another label
    // never verifies against the token machine.
    let mut r = setup();
    let token = r.token.clone();
    let l = link(&r, LinkDirection::WraptDials);
    let err = run_with(&mut r, &token, &l, |j| {
        j.link.as_mut().unwrap().direction = LinkDirection::RunnerDials;
    })
    .unwrap_err();
    assert_eq!(err, JoinError::Malformed);
}

#[test]
fn link_missing_or_runner_dials_is_malformed() {
    let mut r = setup();
    let token = r.token.clone();
    let l = link(&r, LinkDirection::WraptDials);
    assert_eq!(
        run_with(&mut r, &token, &l, |j| j.link = None).unwrap_err(),
        JoinError::Malformed
    );
    let mut r = setup();
    let l = link(&r, LinkDirection::RunnerDials);
    assert_eq!(
        run_with(&mut r, &token, &l, |_| {}).unwrap_err(),
        JoinError::Malformed
    );
}

#[test]
fn protocols_do_not_cross() {
    // A token machine refuses pair.v1 and pair.v2.
    let mut r = setup();
    let code = wrapt_runner_pairing::PairingCode::generate().unwrap();
    let v1 = ClientHandshake::new(code.clone(), "https://c.example", "p").unwrap();
    assert_eq!(
        r.session
            .hello(&v1.hello_request(), &r.key, at(1))
            .unwrap_err(),
        JoinError::ProtocolMismatch
    );
    let v2 = ClientHandshake::new_v2(code, "", "p", link(&r, LinkDirection::WraptDials)).unwrap();
    let mut hello = v2.hello_request();
    assert_eq!(hello.protocol, PROTOCOL_V2);
    assert_eq!(
        r.session.hello(&hello, &r.key, at(1)).unwrap_err(),
        JoinError::ProtocolMismatch
    );
    hello.protocol = "pair.v9".into();
    assert_eq!(
        r.session.hello(&hello, &r.key, at(1)).unwrap_err(),
        JoinError::ProtocolMismatch
    );

    // A code machine refuses pair.v2-token.
    let mut code_session = MachineSession::new(at(0)).unwrap();
    let t = ClientHandshake::new_token(&r.token, "p", link(&r, LinkDirection::WraptDials)).unwrap();
    assert_eq!(
        code_session
            .hello(&t.hello_request(), &r.key, at(1))
            .unwrap_err(),
        JoinError::ProtocolMismatch
    );
    // And a token session never shows a code.
    assert!(matches!(r.session.current_code(at(0)), Err(Error::NoCode)));
}

#[test]
fn a_code_mac_never_verifies_as_a_token_mac() {
    // The same fields, signed under a code handshake, fail against a token machine, and the
    // client of one mode refuses the other's hello.
    let mut r = setup();
    let code = wrapt_runner_pairing::PairingCode::generate().unwrap();
    let l = link(&r, LinkDirection::WraptDials);
    let mut v2 = ClientHandshake::new_v2(code, "", "pair-1", l.clone()).unwrap();
    let mut token_client = ClientHandshake::new_token(&r.token, "pair-1", l).unwrap();
    let hello = r
        .session
        .hello(&token_client.hello_request(), &r.key, at(1))
        .unwrap();
    assert_eq!(
        v2.join_request(&hello).unwrap_err(),
        HandshakeError::Protocol
    );
    // A MAC from another key (here: garbage of the right size) is a wrong MAC.
    let mut join = token_client.join_request(&hello).unwrap();
    join.wrapt_mac = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".into();
    assert_eq!(
        r.session.join(&join, &meta(), &r.key, at(2)).unwrap_err(),
        JoinError::CodeInvalid
    );
}

#[test]
fn ten_wrong_joins_leave_the_token_usable() {
    let mut r = setup();
    for _ in 0..10 {
        let other = PairingToken::generate().unwrap();
        let l = link(&r, LinkDirection::WraptDials);
        assert_eq!(
            run_with(&mut r, &other, &l, |_| {}).unwrap_err(),
            JoinError::CodeInvalid
        );
    }
    run(&mut r).unwrap();
}

#[test]
fn a_join_does_not_consume_the_session() {
    let mut r = setup();
    run(&mut r).unwrap();
    // A re-join (Wrapt retries) works again.
    let (client, resp, _) = run(&mut r).unwrap();
    client.finish(&resp).unwrap();
}

#[test]
fn another_wrapt_key_is_refused_and_records_nothing() {
    let mut r = setup();
    let token = r.token.clone();
    let l = LinkInfo {
        direction: LinkDirection::WraptDials,
        wrapt_key: MachineKey::generate().unwrap().public_line(),
    };
    let err = run_with(&mut r, &token, &l, |_| {}).unwrap_err();
    assert_eq!(err, JoinError::WraptKeyMismatch);
    // The provisioned key still joins.
    run(&mut r).unwrap();
}

#[test]
fn the_machine_signs_the_metadata_and_a_change_fails() {
    let mut r = setup();
    let (client, resp, _) = run(&mut r).unwrap();
    let mut bad = resp.clone();
    bad.metadata = canonical_json(&Metadata {
        hostname: "evil.example".into(),
        ..meta()
    });
    assert_eq!(client.finish(&bad).unwrap_err(), HandshakeError::MacInvalid);
    // A wrong key's signature over the right text fails once the MAC is right: tampering with
    // the signature alone is rejected.
    let mut bad = resp;
    bad.signature = URL_SAFE_NO_PAD.encode([0_u8; 64]);
    assert_eq!(
        client.finish(&bad).unwrap_err(),
        HandshakeError::SignatureInvalid
    );
}

#[test]
fn nothing_on_the_wire_reveals_the_token() {
    let mut r = setup();
    let token = r.token.clone();
    let l = link(&r, LinkDirection::WraptDials);
    let mut client = ClientHandshake::new_token(&token, "pair-1", l).unwrap();
    let hello_req = client.hello_request();
    let hello: HelloResponse = r.session.hello(&hello_req, &r.key, at(1)).unwrap();
    let join = client.join_request(&hello).unwrap();
    let (resp, _) = r.session.join(&join, &meta(), &r.key, at(2)).unwrap();

    let captured = [
        serde_json::to_string(&hello_req).unwrap(),
        serde_json::to_string(&hello).unwrap(),
        serde_json::to_string(&join).unwrap(),
        serde_json::to_string(&resp).unwrap(),
    ];
    let text = token.as_str();
    let body = text.strip_prefix("wrpt_pair_").unwrap();
    let bytes = URL_SAFE_NO_PAD.decode(body).unwrap();
    let digest = Sha256::digest(text.as_bytes());
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    let needles = [
        text.to_string(),
        "wrpt_pair_".to_string(),
        body.to_string(),
        URL_SAFE_NO_PAD.encode(&bytes),
        STANDARD.encode(&bytes),
        hex.clone(),
        hex.to_uppercase(),
        URL_SAFE_NO_PAD.encode(digest),
        STANDARD.encode(digest),
    ];
    for message in &captured {
        for needle in &needles {
            assert!(
                !message.contains(needle.as_str()),
                "{message} contains {needle}"
            );
        }
    }
}

#[test]
fn debug_prints_no_secret() {
    let r = setup();
    let client =
        ClientHandshake::new_token(&r.token, "p", link(&r, LinkDirection::WraptDials)).unwrap();
    assert_eq!(format!("{client:?}"), "ClientHandshake(<redacted>)");
    assert_eq!(format!("{:?}", r.token), "PairingToken(<redacted>)");
}

#[cfg(all(feature = "server", feature = "client"))]
mod transport {
    use std::{
        net::SocketAddr,
        sync::{Arc, Mutex},
    };

    use super::{
        LinkDirection, LinkInfo, MachineKey, MachineSession, PairingToken, PublicKey, at, meta,
    };
    use wrapt_runner_pairing::{
        Joined,
        client::{PairError, pair_with_token},
        server::machine_router_with_interval,
    };

    fn http() -> reqwest::Client {
        let _ = rustls::crypto::ring::default_provider().install_default();
        reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap()
    }

    #[tokio::test]
    async fn token_pairing_over_loopback() {
        let token = PairingToken::generate().unwrap();
        let wrapt = MachineKey::generate().unwrap().public_line();
        let key = Arc::new(MachineKey::generate().unwrap());
        let session = Arc::new(Mutex::new(MachineSession::with_token(
            &token,
            PublicKey::parse(&wrapt).unwrap(),
            at(0),
        )));
        let joined = Arc::new(Mutex::new(Vec::<Joined>::new()));
        let sink = joined.clone();
        let app = machine_router_with_interval(
            session,
            key.clone(),
            meta,
            move |j| sink.lock().unwrap().push(j),
            || at(1),
            std::time::Duration::ZERO,
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await;
        });
        let link = |k: &str| LinkInfo {
            direction: LinkDirection::WraptDials,
            wrapt_key: k.to_string(),
        };
        // Another token: 403 code_invalid.
        let other = PairingToken::generate().unwrap();
        let r = pair_with_token(&http(), &addr.to_string(), &other, "p", link(&wrapt)).await;
        assert!(matches!(r, Err(PairError::CodeInvalid)), "{r:?}");
        // Another Wrapt key: 403 wrapt_key_mismatch.
        let stranger = MachineKey::generate().unwrap().public_line();
        let r = pair_with_token(&http(), &addr.to_string(), &token, "p", link(&stranger)).await;
        assert!(matches!(r, Err(PairError::WraptKeyMismatch)), "{r:?}");
        assert!(joined.lock().unwrap().is_empty());
        // The right token and key.
        let v = pair_with_token(&http(), &addr.to_string(), &token, "pair-9", link(&wrapt))
            .await
            .unwrap();
        assert_eq!(v.fingerprint, key.fingerprint());
        let got = joined.lock().unwrap().clone();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].pairing_id, "pair-9");
        assert_eq!(got[0].link, Some(link(&wrapt)));
    }
}

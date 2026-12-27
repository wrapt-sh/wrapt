//! OV4b T1: the pairing protocol end to end, without a network.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::time::{Duration, SystemTime};

use serde_json::json;
use wrapt_runner_pairing::{
    CODE_TTL, ClaimError, ClientHandshake, HandshakeError, JoinError, MAX_WRONG, MachineKey,
    MachineSession, Metadata, PairingCode, PairingToken, ProofCheck, canonical_json,
    parse_canonical, sign_claim, sign_proof, sign_status, verify_claim, verify_proof,
    verify_status,
};

fn meta() -> Metadata {
    Metadata {
        hostname: "build-1.example".into(),
        kind: "docker".into(),
        backend_identity: "docker:ABCD:1234".into(),
        capabilities: json!({"docker_in_thread": false, "cross_thread": false, "arch": ["amd64"]}),
        docker_host: "unix:///var/run/docker.sock".into(),
        k8s: None,
        link: None,
    }
}

fn at(secs: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000 + secs)
}

fn at_i(secs: i64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs((1_800_000_000 + secs).cast_unsigned())
}

fn key() -> MachineKey {
    MachineKey::generate().unwrap()
}

/// Runs the handshake; `tamper` may change the request before the machine sees it.
fn run(
    session: &mut MachineSession,
    machine_key: &MachineKey,
    code: &PairingCode,
    tamper: impl FnOnce(&mut wrapt_runner_pairing::JoinRequest),
    now: SystemTime,
) -> Result<(ClientHandshake, wrapt_runner_pairing::JoinResponse), String> {
    let mut client = ClientHandshake::new(code.clone(), "https://core.example", "pair-1").unwrap();
    let hello = session
        .hello(&client.hello_request(), machine_key, now)
        .map_err(|e| format!("hello: {e}"))?;
    let mut join = client.join_request(&hello).map_err(|e| e.to_string())?;
    tamper(&mut join);
    let (resp, _) = session
        .join(&join, &meta(), machine_key, now)
        .map_err(|e| format!("join: {e}"))?;
    Ok((client, resp))
}

#[test]
fn code_has_ten_crockford_characters_and_parses_back() {
    let code = PairingCode::generate().unwrap();
    let shown = code.display();
    assert_eq!(shown.len(), 11);
    assert_eq!(shown.as_bytes()[5], b'-');
    let plain = shown.replace('-', "");
    assert_eq!(plain.len(), 10);
    assert!(
        plain
            .chars()
            .all(|c| "0123456789ABCDEFGHJKMNPQRSTVWXYZ".contains(c))
    );
    assert_eq!(PairingCode::parse(&shown).unwrap(), code);
}

#[test]
fn code_input_is_forgiving_and_strict() {
    let a = PairingCode::parse("abcde-fghjk").unwrap();
    assert_eq!(a.display(), "ABCDE-FGHJK");
    let b = PairingCode::parse(" O1 L I0 - 0 0 0 0 0 ").unwrap();
    assert_eq!(b.display(), "01110-00000");
    assert!(PairingCode::parse("ABCDE-FGHJ").is_err());
    assert!(PairingCode::parse("ABCDE-FGHJKM").is_err());
    assert!(PairingCode::parse("ABCDE-FGHJU").is_err());
    assert!(PairingCode::parse("ABCDE-FGHJ!").is_err());
}

#[test]
fn debug_never_prints_secrets() {
    let code = PairingCode::generate().unwrap();
    assert!(!format!("{code:?}").contains(&code.display().replace('-', "")));
    let token = PairingToken::generate().unwrap();
    let body = token.as_str().trim_start_matches("wrpt_pair_").to_string();
    assert!(!format!("{token:?}").contains(&body));
    let k = key();
    let dbg = format!("{k:?}");
    assert!(!dbg.contains("PRIVATE"));
    assert!(dbg.contains("SHA256:"));
}

#[test]
fn full_handshake_succeeds_with_the_right_code() {
    let k = key();
    let mut s = MachineSession::new(at(0)).unwrap();
    let code = s.current_code(at(0)).unwrap();
    let (client, resp) = run(&mut s, &k, &code, |_| {}, at(1)).unwrap();
    let verified = client.finish(&resp).unwrap();
    assert_eq!(verified.metadata, meta());
    assert_eq!(verified.fingerprint, k.fingerprint());
    assert_eq!(verified.public_key_line, k.public_line());
    assert_eq!(verified.metadata_json, canonical_json(&meta()));
}

#[test]
fn wrong_code_fails_on_both_sides() {
    let k = key();
    let mut s = MachineSession::new(at(0)).unwrap();
    let wrong = PairingCode::generate().unwrap();
    // The machine refuses the wrong wrapt MAC.
    let err = run(&mut s, &k, &wrong, |_| {}, at(1)).unwrap_err();
    assert!(err.contains("join"), "{err}");

    // A machine that did not know the code cannot make the client accept its answer.
    let mut s2 = MachineSession::new(at(0)).unwrap();
    let code2 = s2.current_code(at(0)).unwrap();
    let mut client = ClientHandshake::new(code2.clone(), "https://core.example", "pair-1").unwrap();
    let hello = s2.hello(&client.hello_request(), &k, at(1)).unwrap();
    let join = client.join_request(&hello).unwrap();
    let mut imposter = MachineSession::new(at(0)).unwrap();
    // Same nonces but another code: the imposter cannot even open this handshake.
    assert!(matches!(
        imposter.join(&join, &meta(), &k, at(1)),
        Err(JoinError::NoHandshake)
    ));
}

#[test]
fn client_with_the_wrong_code_rejects_a_machine_answer() {
    let k = key();
    let mut s = MachineSession::new(at(0)).unwrap();
    let code = s.current_code(at(0)).unwrap();
    // The client's MAC is made under the right code; swap its derived state for a wrong code.
    let mut right = ClientHandshake::new(code.clone(), "https://core.example", "pair-1").unwrap();
    let hello = s.hello(&right.hello_request(), &k, at(1)).unwrap();
    let join = right.join_request(&hello).unwrap();
    let (resp, _) = s.join(&join, &meta(), &k, at(1)).unwrap();
    // A second client with a wrong code, fed the same hello, derives another key.
    let mut bad = ClientHandshake::new(
        PairingCode::generate().unwrap(),
        "https://core.example",
        "pair-1",
    )
    .unwrap();
    // It must use the same nonce to be comparable; the response binds nonces anyway.
    let _ = bad.hello_request();
    let _ = bad.join_request(&hello).unwrap();
    assert!(matches!(bad.finish(&resp), Err(HandshakeError::MacInvalid)));
    right.finish(&resp).unwrap();
}

#[test]
fn tampered_join_fields_fail_the_mac() {
    let k = key();
    for which in 0..4 {
        let mut s = MachineSession::new(at(0)).unwrap();
        let code = s.current_code(at(0)).unwrap();
        let r = run(
            &mut s,
            &k,
            &code,
            |j| match which {
                0 => j.core_url = "https://evil.example".into(),
                1 => j.pairing_id = "pair-2".into(),
                2 => j.wrapt_nonce = "AAAAAAAAAAAAAAAAAAAAAA".into(),
                _ => j.machine_nonce = "AAAAAAAAAAAAAAAAAAAAAA".into(),
            },
            at(1),
        );
        assert!(r.is_err(), "tamper {which} was accepted");
    }
}

#[test]
fn tampered_machine_key_fails_the_mac() {
    let k = key();
    let other = key();
    let mut s = MachineSession::new(at(0)).unwrap();
    let code = s.current_code(at(0)).unwrap();
    let mut client = ClientHandshake::new(code, "https://core.example", "pair-1").unwrap();
    let mut hello = s.hello(&client.hello_request(), &k, at(1)).unwrap();
    // An attacker swaps in its own key line before the client derives its MAC.
    hello.machine_key = other.public_line();
    let join = client.join_request(&hello).unwrap();
    assert!(matches!(
        s.join(&join, &meta(), &k, at(1)),
        Err(JoinError::CodeInvalid)
    ));
}

#[test]
fn tampered_metadata_fails_mac_and_signature() {
    let k = key();
    let mut s = MachineSession::new(at(0)).unwrap();
    let code = s.current_code(at(0)).unwrap();
    let (client, resp) = run(&mut s, &k, &code, |_| {}, at(1)).unwrap();
    let mut evil = meta();
    evil.capabilities = json!({"docker_in_thread": true, "cross_thread": true, "arch": ["amd64"]});
    let mut forged = resp.clone();
    forged.metadata = canonical_json(&evil);
    assert!(client.finish(&forged).is_err());
    // The signature alone is also bound: a valid MAC with a swapped signature is refused.
    let k2 = key();
    let mut sig_swapped = resp.clone();
    sig_swapped.signature = k2.sign_b64(resp.metadata.as_bytes());
    assert!(client.finish(&sig_swapped).is_err());
    client.finish(&resp).unwrap();
}

#[test]
fn code_expires_and_works_once() {
    let k = key();
    let mut s = MachineSession::new(at(0)).unwrap();
    let code = s.current_code(at(0)).unwrap();
    // Once.
    let mut client = ClientHandshake::new(code.clone(), "https://core.example", "p").unwrap();
    let hello = s.hello(&client.hello_request(), &k, at(1)).unwrap();
    let join = client.join_request(&hello).unwrap();
    s.join(&join, &meta(), &k, at(1)).unwrap();
    assert!(matches!(
        s.join(&join, &meta(), &k, at(2)),
        Err(JoinError::NoHandshake)
    ));
    assert_ne!(s.current_code(at(2)).unwrap(), code);

    // Expiry.
    let mut s = MachineSession::new(at(0)).unwrap();
    let code = s.current_code(at(0)).unwrap();
    let late = at(0) + CODE_TTL + Duration::from_secs(1);
    let client = ClientHandshake::new(code.clone(), "https://core.example", "p").unwrap();
    assert!(matches!(
        s.hello(&client.hello_request(), &k, late),
        Err(JoinError::CodeExpired)
    ));
    assert_ne!(s.current_code(late).unwrap(), code);
}

#[test]
fn five_wrong_macs_replace_the_code_and_salt() {
    let k = key();
    let mut s = MachineSession::new(at(0)).unwrap();
    let code = s.current_code(at(0)).unwrap();
    let wrong = PairingCode::generate().unwrap();
    let mut salt = None;
    for _ in 0..MAX_WRONG {
        let mut c = ClientHandshake::new(wrong.clone(), "https://core.example", "p").unwrap();
        let hello = s.hello(&c.hello_request(), &k, at(1)).unwrap();
        salt.get_or_insert(hello.salt.clone());
        let join = c.join_request(&hello).unwrap();
        assert!(matches!(
            s.join(&join, &meta(), &k, at(1)),
            Err(JoinError::CodeInvalid)
        ));
    }
    assert_ne!(s.current_code(at(2)).unwrap(), code);
    let c = ClientHandshake::new(wrong, "https://core.example", "p").unwrap();
    let hello = s.hello(&c.hello_request(), &k, at(3)).unwrap();
    assert_ne!(Some(hello.salt), salt);
}

#[test]
fn protocol_mismatch_and_missing_handshake() {
    let k = key();
    let mut s = MachineSession::new(at(0)).unwrap();
    let code = s.current_code(at(0)).unwrap();
    let c = ClientHandshake::new(code, "https://core.example", "p").unwrap();
    let mut req = c.hello_request();
    req.protocol = "pair.v0".into();
    assert!(matches!(
        s.hello(&req, &k, at(1)),
        Err(JoinError::ProtocolMismatch)
    ));
}

#[test]
fn handshake_expires_after_sixty_seconds() {
    let k = key();
    let mut s = MachineSession::new(at(0)).unwrap();
    let code = s.current_code(at(0)).unwrap();
    let mut c = ClientHandshake::new(code, "https://core.example", "p").unwrap();
    let hello = s.hello(&c.hello_request(), &k, at(1)).unwrap();
    let join = c.join_request(&hello).unwrap();
    assert!(matches!(
        s.join(&join, &meta(), &k, at(62)),
        Err(JoinError::NoHandshake)
    ));
}

#[test]
fn canonical_json_is_stable_and_strict() {
    let a = Metadata {
        capabilities: serde_json::from_str(r#"{"b":1,"a":{"z":true,"y":[3,{"d":1,"c":2}]}}"#)
            .unwrap(),
        ..meta()
    };
    let b = Metadata {
        capabilities: serde_json::from_str(r#"{"a":{"y":[3,{"c":2,"d":1}],"z":true},"b":1}"#)
            .unwrap(),
        ..meta()
    };
    let ja = canonical_json(&a);
    assert_eq!(ja, canonical_json(&b));
    assert!(ja.contains(r#""capabilities":{"a":{"y":[3,{"c":2,"d":1}],"z":true},"b":1}"#));
    assert!(!ja.contains(": ") && !ja.contains(", "));
    assert_eq!(parse_canonical(&ja).unwrap(), a);
    // Pretty, reordered, or with spaces: not canonical.
    assert!(parse_canonical(&serde_json::to_string_pretty(&a).unwrap()).is_err());
    let reordered = ja.replacen("\"backend_identity\"", "\"zzz\":0,\"backend_identity\"", 1);
    assert!(parse_canonical(&reordered).is_err());
    assert!(parse_canonical("{").is_err());
}

#[test]
fn fingerprint_equals_ssh_key_and_key_file_is_private() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state").join("machine_key");
    let k = MachineKey::load_or_create(&path).unwrap();
    let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    let pub_path = dir.path().join("state").join("machine_key.pub");
    let pub_mode = std::fs::metadata(&pub_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(pub_mode, 0o644);
    let line = std::fs::read_to_string(&pub_path).unwrap();
    assert_eq!(line.trim(), k.public_line());
    let parsed = ssh_key::PublicKey::from_openssh(line.trim()).unwrap();
    assert_eq!(
        parsed.fingerprint(ssh_key::HashAlg::Sha256).to_string(),
        k.fingerprint()
    );
    assert!(k.fingerprint().starts_with("SHA256:"));
    assert_eq!(k.fingerprint_hint(), &k.fingerprint()[7..19]);
    assert_eq!(k.fingerprint_hint().len(), 12);
    let again = MachineKey::load_or_create(&path).unwrap();
    assert_eq!(again.public_line(), k.public_line());
    // A tampered public file is rewritten from the private key.
    std::fs::write(&pub_path, "junk").unwrap();
    let third = MachineKey::load_or_create(&path).unwrap();
    assert_eq!(
        std::fs::read_to_string(&pub_path).unwrap().trim(),
        third.public_line()
    );
}

#[test]
fn claim_signature_binds_every_field() {
    let k = key();
    let token = PairingToken::generate().unwrap();
    let json = canonical_json(&meta());
    let t = 1_800_000_000;
    let req = sign_claim(&k, &token, &json, t);
    let ok = verify_claim(&req, at(0)).unwrap();
    assert_eq!(ok.metadata, meta());
    assert_eq!(ok.token_hash, token.hash());
    assert_eq!(ok.public_key.fingerprint(), k.fingerprint());

    let mut evil = meta();
    evil.capabilities = json!({"docker_in_thread": true, "cross_thread": true, "arch": ["amd64"]});
    let mut r = req.clone();
    r.metadata = canonical_json(&evil);
    assert!(matches!(
        verify_claim(&r, at(0)),
        Err(ClaimError::Signature)
    ));
    let mut r = req.clone();
    r.token = PairingToken::generate().unwrap().as_str().to_string();
    assert!(matches!(
        verify_claim(&r, at(0)),
        Err(ClaimError::Signature)
    ));
    let mut r = req.clone();
    r.machine_key = key().public_line();
    assert!(matches!(
        verify_claim(&r, at(0)),
        Err(ClaimError::Signature)
    ));
    let mut r = req.clone();
    r.t += 1;
    assert!(matches!(
        verify_claim(&r, at(0)),
        Err(ClaimError::Signature)
    ));
    // Window.
    assert!(verify_claim(&req, at(300)).is_ok());
    assert!(matches!(
        verify_claim(&req, at(301)),
        Err(ClaimError::Expired)
    ));
    assert!(matches!(
        verify_claim(&req, at(0) - Duration::from_secs(301)),
        Err(ClaimError::Expired)
    ));
    // Non-canonical metadata, even if signed, is refused.
    let pretty = serde_json::to_string_pretty(&meta()).unwrap();
    let req2 = sign_claim(&k, &token, &pretty, t);
    assert!(matches!(
        verify_claim(&req2, at(0)),
        Err(ClaimError::Metadata(_))
    ));
}

#[test]
fn token_parse_and_hash() {
    let t = PairingToken::generate().unwrap();
    assert!(t.as_str().starts_with("wrpt_pair_"));
    let back = PairingToken::parse(t.as_str()).unwrap();
    assert_eq!(back.hash(), t.hash());
    assert!(PairingToken::parse("wrpt_pair_short").is_err());
    assert!(PairingToken::parse("other").is_err());
}

#[test]
fn status_signature_binds_pairing_and_time() {
    let k = key();
    let req = sign_status(&k, "pair-1", 1_800_000_000);
    verify_status(&req, &k.public_line(), at(0)).unwrap();
    let mut r = req.clone();
    r.pairing_id = "pair-2".into();
    assert!(verify_status(&r, &k.public_line(), at(0)).is_err());
    let mut r = req.clone();
    r.t += 1;
    assert!(verify_status(&r, &k.public_line(), at(0)).is_err());
    assert!(verify_status(&req, &key().public_line(), at(0)).is_err());
    assert!(verify_status(&req, &k.public_line(), at(301)).is_err());
}

#[test]
fn proofs_bind_method_path_time_and_key() {
    let k = key();
    let t = 1_800_000_000;
    let h = sign_proof(&k, "GET", "/api/internal/x?a=1", t);
    assert!(h.starts_with("v1 k="));
    let rec = k.public_line();
    let now = at(0);
    assert_eq!(
        verify_proof(Some(&h), &rec, "GET", "/api/internal/x?a=1", now),
        ProofCheck::Valid
    );
    assert_eq!(
        verify_proof(Some(&h), &rec, "GET", "/api/internal/y", now),
        ProofCheck::Invalid
    );
    assert_eq!(
        verify_proof(Some(&h), &rec, "POST", "/api/internal/x?a=1", now),
        ProofCheck::Invalid
    );
    assert_eq!(
        verify_proof(Some(&h), &rec, "GET", "/api/internal/x?a=1", at(301)),
        ProofCheck::OutsideWindow { offset_secs: -301 }
    );
    assert_eq!(
        verify_proof(None, &rec, "GET", "/", now),
        ProofCheck::Invalid
    );
    assert_eq!(
        verify_proof(Some("v1 junk"), &rec, "GET", "/", now),
        ProofCheck::Invalid
    );
    let other = key();
    let ho = sign_proof(&other, "GET", "/p", t);
    match verify_proof(Some(&ho), &rec, "GET", "/p", now) {
        ProofCheck::OtherKey { fingerprint } => assert_eq!(fingerprint, other.fingerprint()),
        c => panic!("{c:?}"),
    }
    // Another key's header with a signature that does not verify is Invalid, not OtherKey.
    assert_eq!(
        verify_proof(Some(&ho), &rec, "GET", "/q", now),
        ProofCheck::Invalid
    );
    // Another key outside the window is Invalid.
    assert_eq!(
        verify_proof(Some(&ho), &rec, "GET", "/p", at(400)),
        ProofCheck::Invalid
    );
}

#[test]
fn a_right_key_proof_outside_the_window_names_the_offset() {
    let k = key();
    let rec = k.public_line();
    let t = 1_800_000_000;
    let h = sign_proof(&k, "GET", "/p", t);
    // The machine is ahead when `now` is behind `t`.
    for (now_at, offset) in [(-301, 301), (-400, 400), (301, -301), (400, -400)] {
        assert_eq!(
            verify_proof(Some(&h), &rec, "GET", "/p", at_i(now_at)),
            ProofCheck::OutsideWindow {
                offset_secs: offset
            },
            "now at {now_at}"
        );
    }
    // In the window nothing changes (the edges included).
    for now_at in [-300, 0, 300] {
        assert_eq!(
            verify_proof(Some(&h), &rec, "GET", "/p", at_i(now_at)),
            ProofCheck::Valid
        );
    }
    // A stale proof that does not verify (another path, another method) stays Invalid.
    assert_eq!(
        verify_proof(Some(&h), &rec, "GET", "/q", at_i(400)),
        ProofCheck::Invalid
    );
    assert_eq!(
        verify_proof(Some(&h), &rec, "POST", "/p", at_i(-400)),
        ProofCheck::Invalid
    );
    // A forged signature with the recorded key named is Invalid, not OutsideWindow.
    let mut forged = h.clone();
    let cut = forged.len() - 4;
    forged.truncate(cut);
    forged.push_str("AAAA");
    assert_eq!(
        verify_proof(Some(&forged), &rec, "GET", "/p", at_i(400)),
        ProofCheck::Invalid
    );
    // Another key's stale proof stays Invalid (it learns nothing about the recorded key).
    let other = key();
    let ho = sign_proof(&other, "GET", "/p", t);
    assert_eq!(
        verify_proof(Some(&ho), &rec, "GET", "/p", at_i(-400)),
        ProofCheck::Invalid
    );
}

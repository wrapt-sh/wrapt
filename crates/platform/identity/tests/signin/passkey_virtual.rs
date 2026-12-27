//! The virtual authenticator of the passkey tests (OS6h plan P14) against `webauthn-rs` itself: what
//! it produces must be accepted by the library the server uses, and what it signs for another
//! origin or tampers with must not be. No database needed.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use support::virtual_authenticator::{AuthenticatorRefusal, VirtualAuthenticator};
use webauthn_rs::prelude::{
    CreationChallengeResponse, Passkey, PasskeyRegistration, Url, Uuid, Webauthn, WebauthnBuilder,
    WebauthnError,
};

const ORIGIN: &str = "https://wrapt.example";

fn webauthn() -> Webauthn {
    let origin = Url::parse(ORIGIN).unwrap();
    WebauthnBuilder::new("wrapt.example", &origin)
        .unwrap()
        .rp_name("Wrapt")
        .build()
        .unwrap()
}

/// The registration options of the library, asking for a resident key the way the service does.
fn start(
    w: &Webauthn,
    user: Uuid,
    exclude: Option<Vec<webauthn_rs::prelude::CredentialID>>,
) -> (CreationChallengeResponse, PasskeyRegistration) {
    let (ccr, state) = w
        .start_passkey_registration(user, "tom@wrapt.example", "Tom Becker", exclude)
        .unwrap();
    let mut value = serde_json::to_value(&ccr).unwrap();
    let sel = &mut value["publicKey"]["authenticatorSelection"];
    sel["requireResidentKey"] = true.into();
    sel["residentKey"] = "required".into();
    (serde_json::from_value(value).unwrap(), state)
}

fn register(w: &Webauthn, va: &mut VirtualAuthenticator, user: Uuid) -> Passkey {
    let (ccr, state) = start(w, user, None);
    let reg = va.create(&ccr).unwrap();
    w.finish_passkey_registration(&reg, &state).unwrap()
}

#[test]
fn a_created_credential_is_accepted_and_carries_the_user_handle() {
    let w = webauthn();
    let mut va = VirtualAuthenticator::new(ORIGIN);
    let user = Uuid::now_v7();
    let passkey = register(&w, &mut va, user);
    assert_eq!(
        passkey.cred_id().as_slice(),
        va.last_credential_id().as_slice()
    );
}

#[test]
fn a_discoverable_assertion_is_accepted_and_names_the_user() {
    let w = webauthn();
    let mut va = VirtualAuthenticator::new(ORIGIN);
    let user = Uuid::now_v7();
    let passkey = register(&w, &mut va, user);

    let (rcr, state) = w.start_discoverable_authentication().unwrap();
    assert!(rcr.public_key.allow_credentials.is_empty());
    let assertion = va.get(&rcr).unwrap();
    let (who, cred_id) = w.identify_discoverable_authentication(&assertion).unwrap();
    assert_eq!(who, user);
    assert_eq!(cred_id, passkey.cred_id().as_slice());
    let result = w
        .finish_discoverable_authentication_v2(&assertion, state, &passkey)
        .unwrap();
    assert_eq!(result.counter(), 1);
    assert!(result.user_verified());
}

#[test]
fn the_counter_is_settable_and_can_stay_at_zero() {
    let w = webauthn();
    let mut va = VirtualAuthenticator::new(ORIGIN);
    let passkey = register(&w, &mut va, Uuid::now_v7());
    let id = va.last_credential_id();

    va.set_next_counter(&id, 7);
    let (rcr, state) = w.start_discoverable_authentication().unwrap();
    let a = va.get(&rcr).unwrap();
    let r = w
        .finish_discoverable_authentication_v2(&a, state, &passkey)
        .unwrap();
    assert_eq!(r.counter(), 7);

    // It continues from the fixed value.
    let (rcr, state) = w.start_discoverable_authentication().unwrap();
    let a = va.get(&rcr).unwrap();
    let r = w
        .finish_discoverable_authentication_v2(&a, state, &passkey)
        .unwrap();
    assert_eq!(r.counter(), 8);

    va.set_counter_step(0);
    va.set_next_counter(&id, 0);
    let (rcr, state) = w.start_discoverable_authentication().unwrap();
    let a = va.get(&rcr).unwrap();
    let r = w
        .finish_discoverable_authentication_v2(&a, state, &passkey)
        .unwrap();
    assert_eq!(r.counter(), 0);
}

#[test]
fn a_ceremony_signed_for_another_origin_is_refused_by_the_library() {
    let w = webauthn();
    let mut va = VirtualAuthenticator::new(ORIGIN);
    let (ccr, state) = start(&w, Uuid::now_v7(), None);
    let reg = va.create_for_origin(&ccr, "https://phish.example").unwrap();
    assert!(matches!(
        w.finish_passkey_registration(&reg, &state),
        Err(WebauthnError::InvalidRPOrigin)
    ));

    let passkey = register(&w, &mut va, Uuid::now_v7());
    let (rcr, state) = w.start_discoverable_authentication().unwrap();
    let a = va.get_for_origin(&rcr, "https://phish.example").unwrap();
    assert!(matches!(
        w.finish_discoverable_authentication_v2(&a, state, &passkey),
        Err(WebauthnError::InvalidRPOrigin)
    ));
}

#[test]
fn a_tampered_signature_is_refused() {
    let w = webauthn();
    let mut va = VirtualAuthenticator::new(ORIGIN);
    let passkey = register(&w, &mut va, Uuid::now_v7());
    let (rcr, state) = w.start_discoverable_authentication().unwrap();
    let a = va.get(&rcr).unwrap();
    let mut wire = serde_json::to_value(&a).unwrap();
    let sig = wire["response"]["signature"].as_str().unwrap().to_owned();
    let flipped = if sig.starts_with('A') { 'B' } else { 'A' };
    wire["response"]["signature"] = format!("{flipped}{}", &sig[1..]).into();
    let bad = serde_json::from_value(wire).unwrap();
    assert!(
        w.finish_discoverable_authentication_v2(&bad, state, &passkey)
            .is_err()
    );
}

#[test]
fn an_excluded_credential_is_refused_like_a_real_authenticator_does() {
    let w = webauthn();
    let mut va = VirtualAuthenticator::new(ORIGIN);
    let passkey = register(&w, &mut va, Uuid::now_v7());
    let (ccr, _state) = start(&w, Uuid::now_v7(), Some(vec![passkey.cred_id().clone()]));
    assert_eq!(va.create(&ccr).unwrap_err(), AuthenticatorRefusal::Excluded);
}

#[test]
fn no_resident_key_means_no_discoverable_assertion() {
    let w = webauthn();
    let mut va = VirtualAuthenticator::new(ORIGIN);
    // The library's own options do not ask for a resident key: the key is not discoverable.
    let (ccr, state) = w
        .start_passkey_registration(Uuid::now_v7(), "tom@wrapt.example", "Tom Becker", None)
        .unwrap();
    let reg = va.create(&ccr).unwrap();
    w.finish_passkey_registration(&reg, &state).unwrap();
    let (rcr, _state) = w.start_discoverable_authentication().unwrap();
    assert_eq!(
        va.get(&rcr).unwrap_err(),
        AuthenticatorRefusal::NoCredential
    );
}

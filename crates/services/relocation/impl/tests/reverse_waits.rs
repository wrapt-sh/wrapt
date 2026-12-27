//! The server's waits for a computer (OV4g plan D8) keep the pasted code, which the claim proves
//! (plan `2026-12-14-move-key-verifier` D5); a wait made before that kept only `K` and fails with
//! a plain sentence instead of a claim that cannot prove the code. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use uuid::Uuid;
use wrapt_core::time::Clock;
use wrapt_relocation::crypto::{Key32, Sealer, SetupCode, SetupKey, sha256};
use wrapt_relocation::reverse::{Lookup, OLD_WAIT, WaitClaim, WaitState, Waits};
use wrapt_testkit::{TestDb, manual_clock};

const CODE: &str = "wsetup_the-computers-fictional-code";

fn sealer() -> Sealer {
    Sealer::new(Key32::new([4u8; 32]))
}

async fn waits(test: &TestDb) -> Waits {
    let clock: Arc<dyn Clock> = manual_clock();
    Waits::new(test.db().clone(), clock, Ok(sealer()))
}

fn live(lookup: Lookup) -> Uuid {
    match lookup {
        Lookup::Live(matched) => matched.id,
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_wait_keeps_the_pasted_code_and_its_claim_returns_it() {
    let test = TestDb::new().await.unwrap();
    let waits = waits(&test).await;
    let (id, _) = waits
        .create(Uuid::now_v7(), &SetupCode::parse(CODE))
        .await
        .unwrap();
    // The computer dials with the rendezvous of its own code.
    let rendezvous = SetupKey::from_token(CODE).rendezvous();
    assert_eq!(live(waits.find(&rendezvous).await.unwrap()), id);
    let WaitClaim::Claimed(claimed) = waits.claim(id).await.unwrap() else {
        panic!("claimed")
    };
    assert!(!claimed.code.is_move_key());
    assert_eq!(claimed.code.published_hash(), sha256(CODE.as_bytes()));
    assert_eq!(claimed.code.text(), CODE);
    // The code is sealed at rest.
    let sealed: Vec<u8> =
        sqlx::query_scalar("SELECT key_sealed FROM relocation.reverse_wait WHERE id = $1")
            .bind(id)
            .fetch_one(test.admin())
            .await
            .unwrap();
    assert!(!sealed.windows(CODE.len()).any(|w| w == CODE.as_bytes()));
}

#[tokio::test]
async fn a_wait_made_before_the_proof_fails_with_a_sentence_instead_of_a_claim() {
    let test = TestDb::new().await.unwrap();
    let waits = waits(&test).await;
    // What an earlier release stored: the rendezvous hashed and `K` sealed as `reverse-key`.
    let id = Uuid::now_v7();
    let k = SetupKey::from_token(CODE);
    let sealed = sealer()
        .seal(
            "reverse-key",
            "relocation.reverse_wait",
            &id.to_string(),
            &k.to_bytes(),
        )
        .unwrap();
    sqlx::query(
        "INSERT INTO relocation.reverse_wait (id, rendezvous_hash, key_sealed, key_nonce, state, \
         created_by, created_at, expires_at, updated_at) \
         VALUES ($1, $2, $3, $4, 'waiting', $5, now(), now() + interval '15 minutes', now())",
    )
    .bind(id)
    .bind(sha256(&k.rendezvous()).to_vec())
    .bind(&sealed.ciphertext)
    .bind(&sealed.nonce)
    .bind(Uuid::now_v7())
    .execute(test.admin())
    .await
    .unwrap();
    assert_eq!(live(waits.find(&k.rendezvous()).await.unwrap()), id);
    assert!(
        matches!(waits.claim(id).await.unwrap(), WaitClaim::Outdated),
        "no claim"
    );
    let view = waits.view().await.unwrap().unwrap();
    assert_eq!(view.state, WaitState::Failed);
    assert_eq!(view.error.as_deref(), Some(OLD_WAIT));
    // The computer's next dial is not matched: the administrator pastes the code again, and
    // the new wait (which keeps the code) is the one the dial matches.
    assert!(matches!(
        waits.find(&k.rendezvous()).await.unwrap(),
        Lookup::Unknown
    ));
    let (again, _) = waits
        .create(Uuid::now_v7(), &SetupCode::parse(CODE))
        .await
        .unwrap();
    assert_eq!(live(waits.find(&k.rendezvous()).await.unwrap()), again);
    assert!(matches!(
        waits.claim(again).await.unwrap(),
        WaitClaim::Claimed(_)
    ));
}

#[tokio::test]
async fn the_same_code_can_be_pasted_again_while_its_wait_is_open() {
    let test = TestDb::new().await.unwrap();
    let waits = waits(&test).await;
    let code = SetupCode::parse(CODE);
    let (first, _) = waits.create(Uuid::now_v7(), &code).await.unwrap();
    let (second, _) = waits.create(Uuid::now_v7(), &code).await.unwrap();
    assert_ne!(first, second);
    let rendezvous = SetupKey::from_token(CODE).rendezvous();
    assert_eq!(live(waits.find(&rendezvous).await.unwrap()), second);
    assert!(matches!(
        waits.claim(first).await.unwrap(),
        WaitClaim::Taken
    ));
}

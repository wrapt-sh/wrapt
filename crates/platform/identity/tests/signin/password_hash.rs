//! Password hashing (OS6a, ADR-0120 section 3): argon2id in a PHC string with its parameters, a
//! verify that reports whether the hash should be upgraded, a bounded number of concurrent hashes and
//! a dummy verification for unknown emails. Needs `WRAPT_TEST_DATABASE_URL` only for the fixture
//! test.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;

use wrapt_identity::PasswordConfig;
use wrapt_identity::password::hash::Hasher;

const PASSWORD: &str = "plum-orbit-7q-lantern";
const OTHER: &str = "plum-orbit-7q-lantern!";

fn fast() -> PasswordConfig {
    // The cheapest parameters argon2 accepts, to keep the tests quick.
    PasswordConfig {
        memory_kib: 8,
        iterations: 1,
        parallelism: 1,
        ..PasswordConfig::default()
    }
}

#[test]
fn the_defaults_are_the_owasp_baseline() {
    let c = PasswordConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.min_length, 12);
    assert_eq!(c.memory_kib, 19_456);
    assert_eq!(c.iterations, 2);
    assert_eq!(c.parallelism, 1);
    assert_eq!(c.max_concurrent_hashes, 4);
}

#[tokio::test]
async fn a_hash_verifies_and_a_wrong_password_does_not() {
    let h = Hasher::new(&PasswordConfig::default());
    let phc = h.hash(PASSWORD).await.unwrap();
    let ok = h.verify(PASSWORD, &phc).await.unwrap();
    assert!(ok.ok);
    assert!(!ok.needs_upgrade);
    let bad = h.verify(OTHER, &phc).await.unwrap();
    assert!(!bad.ok);
    assert!(
        !bad.needs_upgrade,
        "a failed verification never asks for an upgrade"
    );
}

#[tokio::test]
async fn the_phc_string_carries_argon2id_and_its_parameters_and_a_random_salt() {
    let h = Hasher::new(&PasswordConfig::default());
    let a = h.hash(PASSWORD).await.unwrap();
    let b = h.hash(PASSWORD).await.unwrap();
    assert!(a.starts_with("$argon2id$v=19$m=19456,t=2,p=1$"), "{a}");
    assert_ne!(a, b, "a fresh salt each time");
    assert!(!a.contains(PASSWORD));
}

#[tokio::test]
async fn a_hash_with_weaker_parameters_verifies_and_asks_for_an_upgrade() {
    let weak = Hasher::new(&fast());
    let phc = weak.hash(PASSWORD).await.unwrap();
    assert!(phc.contains("$m=8,t=1,p=1$"), "{phc}");
    let current = Hasher::new(&PasswordConfig::default());
    let v = current.verify(PASSWORD, &phc).await.unwrap();
    assert!(v.ok);
    assert!(v.needs_upgrade);
    // Each parameter alone triggers it.
    let more_time = Hasher::new(&PasswordConfig {
        iterations: 3,
        ..fast()
    });
    assert!(
        more_time
            .verify(PASSWORD, &phc)
            .await
            .unwrap()
            .needs_upgrade
    );
    let more_lanes = Hasher::new(&PasswordConfig {
        parallelism: 2,
        ..fast()
    });
    assert!(
        more_lanes
            .verify(PASSWORD, &phc)
            .await
            .unwrap()
            .needs_upgrade
    );
    // A hasher with the same parameters does not.
    assert!(!weak.verify(PASSWORD, &phc).await.unwrap().needs_upgrade);
}

#[tokio::test]
async fn a_stronger_hash_does_not_ask_for_a_downgrade() {
    let strong = Hasher::new(&PasswordConfig::default());
    let phc = strong.hash(PASSWORD).await.unwrap();
    let weak = Hasher::new(&fast());
    let v = weak.verify(PASSWORD, &phc).await.unwrap();
    assert!(v.ok);
    assert!(!v.needs_upgrade);
}

#[tokio::test]
async fn a_hash_that_is_not_a_phc_string_or_not_argon2id_never_verifies() {
    let h = Hasher::new(&fast());
    for junk in [
        "",
        "not a hash",
        "$argon2id$v=19$m=8,t=1,p=1$",
        "$argon2i$v=19$m=8,t=1,p=1$c29tZXNhbHQ$aGFzaGhhc2hoYXNoaGFzaA",
        "$2b$12$abcdefghijklmnopqrstuuABCDEFGHIJKLMNOPQRSTUVWXYZ01234",
    ] {
        let v = h.verify(PASSWORD, junk).await.unwrap();
        assert!(!v.ok, "{junk}");
        assert!(!v.needs_upgrade, "{junk}");
    }
}

#[tokio::test]
async fn the_dummy_verification_does_the_work_and_never_succeeds() {
    let h = Hasher::new(&PasswordConfig::default());
    let before = h.verifications();
    h.dummy_verify(PASSWORD).await;
    h.dummy_verify("").await;
    assert_eq!(h.verifications(), before + 2);
    // A real verification counts the same way.
    let phc = h.hash(PASSWORD).await.unwrap();
    h.verify(PASSWORD, &phc).await.unwrap();
    assert_eq!(h.verifications(), before + 3);
}

#[tokio::test]
async fn the_semaphore_bounds_concurrent_hashes() {
    let h = Arc::new(Hasher::new(&PasswordConfig {
        max_concurrent_hashes: 2,
        ..fast()
    }));
    let mut tasks = Vec::new();
    for i in 0..8 {
        let h = h.clone();
        tasks.push(tokio::spawn(async move {
            h.hash(&format!("a-long-enough-password-{i}"))
                .await
                .unwrap()
        }));
    }
    for t in tasks {
        t.await.unwrap();
    }
    assert!(h.peak_in_flight() >= 1);
    assert!(h.peak_in_flight() <= 2, "peak {}", h.peak_in_flight());
}

#[tokio::test]
async fn the_identity_exposes_one_hasher_built_from_its_configuration() {
    let f = support::fixture().await;
    let phc = f.identity.password_hasher().hash(PASSWORD).await.unwrap();
    assert!(
        f.identity
            .password_hasher()
            .verify(PASSWORD, &phc)
            .await
            .unwrap()
            .ok
    );
}

#[tokio::test]
async fn a_cancelled_request_does_not_free_the_slot_of_a_hash_that_is_still_running() {
    // One slot, and a hash slow enough to still be running when its request is dropped.
    let h = Arc::new(Hasher::new(&PasswordConfig {
        memory_kib: 32_768,
        iterations: 3,
        max_concurrent_hashes: 1,
        ..PasswordConfig::default()
    }));
    let first = tokio::spawn({
        let h = h.clone();
        async move { h.hash(PASSWORD).await }
    });
    // Let the hash start, then drop the request that awaits it (a client that went away).
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    first.abort();
    assert!(first.await.unwrap_err().is_cancelled());
    // Another request now: it must wait for the abandoned hash, not run beside it.
    let second = h.hash(OTHER).await.unwrap();
    assert!(second.starts_with("$argon2id$"));
    assert_eq!(
        h.peak_in_flight(),
        1,
        "the abandoned hash and the next one ran at once"
    );
    assert_eq!(h.in_flight(), 0, "a cancelled request leaked its count");
}

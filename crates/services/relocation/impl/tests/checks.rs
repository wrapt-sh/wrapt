//! What the checks keep on the attempt (plan D7, D13): the draft attempt with the target's facts,
//! the provider tests (state hash, sealed verifier, single use, ten minutes), the decisions about
//! host threads, and the sealed verifier of a test the target finishes. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_relocation::checks::{
    NewProviderTest, begin_provider_test, decide_thread, draft_attempt, finish_provider_test,
    open_provider_test_verifier, passed_providers, pending_provider_test, provider_test_request,
    provider_test_status, thread_decisions, threads_to_end,
};
use wrapt_relocation::crypto::{Key32, Sealer};
use wrapt_relocation_api::ThreadDecision;
use wrapt_testkit::{TestDb, manual_clock};

const ORIGIN: &str = "https://new.example";

struct World {
    test: TestDb,
    clock: Arc<wrapt_core::time::ManualClock>,
    sealer: Sealer,
    attempt: Uuid,
}

impl World {
    async fn new() -> Self {
        let test = TestDb::new().await.unwrap();
        let attempt = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO relocation.attempt (id, state, target_origin, target_facts, created_at, updated_at)
             VALUES ($1, 'draft', $2, $3, now(), now())",
        )
        .bind(attempt)
        .bind(ORIGIN)
        .bind(serde_json::json!({
            "file_providers": [{"kind": "google", "slug": "google",
                                "issuer": "https://accounts.example", "client_id": "client.example"}],
            "sign_in": {"password": true, "passkey": false, "magic_link": false}
        }))
        .execute(test.admin())
        .await
        .unwrap();
        Self {
            test,
            clock: manual_clock(),
            sealer: Sealer::new(Key32::new([5; 32])),
            attempt,
        }
    }

    fn cx(&self) -> Ctx {
        Ctx::system("relocation.tests", self.clock.clone())
    }
}

#[tokio::test]
async fn the_draft_attempt_carries_the_targets_origin_and_facts() {
    let w = World::new().await;
    let draft = draft_attempt(w.test.db(), &w.cx()).await.unwrap().unwrap();
    assert_eq!(draft.id, w.attempt);
    assert_eq!(draft.target_origin.as_deref(), Some(ORIGIN));
    let facts = draft.target_facts.unwrap();
    assert!(facts.sign_in.password && !facts.sign_in.passkey);
    assert_eq!(facts.file_providers[0].client_id, "client.example");
    // An attempt that has started is not a draft.
    sqlx::query("UPDATE relocation.attempt SET state = 'freezing'")
        .execute(w.test.admin())
        .await
        .unwrap();
    assert!(draft_attempt(w.test.db(), &w.cx()).await.unwrap().is_none());
}

#[tokio::test]
async fn a_provider_test_is_found_by_its_state_settles_once_and_forgets_the_verifier() {
    let w = World::new().await;
    let provider = Uuid::now_v7();
    begin_provider_test(
        w.test.db(),
        &w.cx(),
        &w.sealer,
        &NewProviderTest {
            attempt: w.attempt,
            provider,
            origin: ORIGIN,
            state: "state-1",
            verifier: "verifier-secret",
        },
    )
    .await
    .unwrap();
    // The verifier is sealed, never in clear.
    let (sealed, nonce): (Vec<u8>, Vec<u8>) =
        sqlx::query_as("SELECT verifier_sealed, verifier_nonce FROM relocation.provider_test")
            .fetch_one(w.test.admin())
            .await
            .unwrap();
    assert!(!String::from_utf8_lossy(&sealed).contains("verifier-secret") && nonce.len() == 12);

    assert!(
        pending_provider_test(w.test.db(), &w.cx(), &w.sealer, "another-state")
            .await
            .unwrap()
            .is_none()
    );
    let pending = pending_provider_test(w.test.db(), &w.cx(), &w.sealer, "state-1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(pending.verifier, "verifier-secret");
    assert_eq!(
        (pending.provider_id, pending.origin.as_str()),
        (provider, ORIGIN)
    );
    assert!(
        passed_providers(w.test.db(), &w.cx(), w.attempt, ORIGIN)
            .await
            .unwrap()
            .is_empty()
    );

    assert!(
        finish_provider_test(w.test.db(), &w.cx(), pending.id, true, None)
            .await
            .unwrap()
    );
    assert_eq!(
        passed_providers(w.test.db(), &w.cx(), w.attempt, ORIGIN)
            .await
            .unwrap(),
        [provider]
    );
    // A replayed callback finds nothing pending and changes nothing.
    assert!(
        pending_provider_test(w.test.db(), &w.cx(), &w.sealer, "state-1")
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        !finish_provider_test(w.test.db(), &w.cx(), pending.id, false, Some("late"))
            .await
            .unwrap()
    );
    let still: Option<Vec<u8>> =
        sqlx::query_scalar("SELECT verifier_sealed FROM relocation.provider_test")
            .fetch_one(w.test.admin())
            .await
            .unwrap();
    assert!(
        still.is_none(),
        "the sealed verifier is dropped when the test settles"
    );
    // A test for another origin is not a pass for this one.
    assert!(
        passed_providers(w.test.db(), &w.cx(), w.attempt, "https://other.example")
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn a_failed_test_keeps_its_reason_and_a_stale_state_is_refused() {
    let w = World::new().await;
    let provider = Uuid::now_v7();
    begin_provider_test(
        w.test.db(),
        &w.cx(),
        &w.sealer,
        &NewProviderTest {
            attempt: w.attempt,
            provider,
            origin: ORIGIN,
            state: "s",
            verifier: "v",
        },
    )
    .await
    .unwrap();
    let pending = pending_provider_test(w.test.db(), &w.cx(), &w.sealer, "s")
        .await
        .unwrap()
        .unwrap();
    finish_provider_test(
        w.test.db(),
        &w.cx(),
        pending.id,
        false,
        Some("refused the address"),
    )
    .await
    .unwrap();
    assert_eq!(
        provider_test_status(w.test.db(), &w.cx(), w.attempt, provider, ORIGIN)
            .await
            .unwrap(),
        Some(("failed".to_owned(), Some("refused the address".to_owned())))
    );
    assert!(
        passed_providers(w.test.db(), &w.cx(), w.attempt, ORIGIN)
            .await
            .unwrap()
            .is_empty()
    );

    // A new start replaces the earlier one; after ten minutes its state is no longer accepted.
    begin_provider_test(
        w.test.db(),
        &w.cx(),
        &w.sealer,
        &NewProviderTest {
            attempt: w.attempt,
            provider,
            origin: ORIGIN,
            state: "s2",
            verifier: "v2",
        },
    )
    .await
    .unwrap();
    sqlx::query(
        "UPDATE relocation.provider_test SET started_at = started_at - interval '601 seconds'",
    )
    .execute(w.test.admin())
    .await
    .unwrap();
    assert!(
        pending_provider_test(w.test.db(), &w.cx(), &w.sealer, "s2")
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn decisions_about_threads_are_kept_changed_and_listed_for_the_freeze() {
    let w = World::new().await;
    assert!(
        thread_decisions(w.test.db(), &w.cx(), w.attempt)
            .await
            .unwrap()
            .is_empty()
    );
    decide_thread(w.test.db(), &w.cx(), w.attempt, "TH-2", ThreadDecision::End)
        .await
        .unwrap();
    decide_thread(
        w.test.db(),
        &w.cx(),
        w.attempt,
        "TH-7",
        ThreadDecision::LeaveSuspended,
    )
    .await
    .unwrap();
    decide_thread(w.test.db(), &w.cx(), w.attempt, "TH-7", ThreadDecision::End)
        .await
        .unwrap();
    let all = thread_decisions(w.test.db(), &w.cx(), w.attempt)
        .await
        .unwrap();
    assert_eq!(all.len(), 2);
    assert_eq!(all["TH-7"], ThreadDecision::End);
    decide_thread(
        w.test.db(),
        &w.cx(),
        w.attempt,
        "TH-9",
        ThreadDecision::LeaveSuspended,
    )
    .await
    .unwrap();
    assert_eq!(
        threads_to_end(w.test.db(), &w.cx()).await.unwrap(),
        ["TH-2", "TH-7"]
    );
    sqlx::query("UPDATE relocation.attempt SET state = 'cancelled'")
        .execute(w.test.admin())
        .await
        .unwrap();
    assert!(
        threads_to_end(w.test.db(), &w.cx())
            .await
            .unwrap()
            .is_empty()
    );
}

#[test]
fn the_verifier_for_the_target_opens_only_with_the_wrap_key_and_its_state() {
    let k = Key32::new([1; 32]);
    let request = provider_test_request(&k, "google", "state-a", "pkce-verifier").unwrap();
    assert_eq!(
        (request.provider_slug.as_str(), request.state.as_str()),
        ("google", "state-a")
    );
    assert!(!request.sealed_verifier.contains("pkce-verifier"));
    assert_eq!(
        open_provider_test_verifier(&k, &request).unwrap(),
        "pkce-verifier"
    );
    assert!(open_provider_test_verifier(&Key32::new([2; 32]), &request).is_err());
    let mut moved = request.clone();
    moved.state = "state-b".to_owned();
    assert!(open_provider_test_verifier(&k, &moved).is_err());
}

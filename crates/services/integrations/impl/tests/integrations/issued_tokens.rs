//! ADR-0057 control 6: issued provider tokens are kept sealed, revoked through the connector's
//! capability with bounded retries, audited, and deleted by the privacy sweeper after expiry.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::collections::{BTreeMap, VecDeque};
use std::time::Duration;

use secrecy::SecretString;
use sqlx::Row as _;
use support::World;
use uuid::Uuid;
use wrapt_core::time::Timestamp;
use wrapt_integrations::privacy::IntegrationsPrivacy;
use wrapt_integrations::{ISSUED_TOKENS_KIND, issued_tokens_job, issued_tokens_schedule};
use wrapt_integrations_api::ConnectionId;
use wrapt_integrations_api::domain::RevokeReason;
use wrapt_integrations_api::sdk::{
    ConnectorError, NewTrackedToken, RevocationSummary, TrackedTokenQuery, TrackedTokenState,
};
use wrapt_integrations_api::{IntegrationsError, IntegrationsService as _};
use wrapt_privacy_api::{Cutoffs, LegalHolds, PrivacyCtx, PrivacyHandler as _};

const HOUR: i64 = 3600;

fn new_token(
    connection: ConnectionId,
    holder: &str,
    token: &str,
    restricted: bool,
    ttl: i64,
    now: Timestamp,
) -> NewTrackedToken {
    NewTrackedToken {
        connection,
        holder: holder.to_owned(),
        account: "4242".to_owned(),
        resources: vec!["acme-example/api".to_owned()],
        permissions: BTreeMap::from([("contents".to_owned(), "write".to_owned())]),
        restricted,
        expires_at: Timestamp::from_jiff(
            now.as_jiff()
                .checked_add(jiff::SignedDuration::from_secs(ttl))
                .unwrap(),
        ),
        token: SecretString::from(token.to_owned()),
    }
}

async fn record(
    w: &World,
    conn: ConnectionId,
    holder: &str,
    token: &str,
    restricted: bool,
    ttl: i64,
) -> Uuid {
    w.svc
        .host()
        .record_tracked_token(
            &w.system(),
            "fake",
            new_token(conn, holder, token, restricted, ttl, w.now()),
        )
        .await
        .unwrap()
}

async fn revoke(w: &World, ids: &[Uuid], reason: RevokeReason) -> RevocationSummary {
    w.svc
        .host()
        .revoke_tracked_tokens(&w.system(), ids, reason)
        .await
        .unwrap()
}

struct Stored {
    state: String,
    attempts: i32,
    last_error: Option<String>,
    next_attempt_at: Option<Timestamp>,
    reason: Option<String>,
    sealed: bool,
}

async fn row(w: &World, id: Uuid) -> Stored {
    let r = sqlx::query(
        "SELECT state, attempts, last_error, next_attempt_at, revoke_reason, \
         (ciphertext IS NOT NULL AND nonce IS NOT NULL AND wrapped_dek IS NOT NULL \
          AND key_ref IS NOT NULL AND enc_version IS NOT NULL) AS sealed \
         FROM integrations.issued_token WHERE id = $1",
    )
    .bind(id)
    .fetch_one(w.test.admin())
    .await
    .unwrap();
    Stored {
        state: r.get("state"),
        attempts: r.get("attempts"),
        last_error: r.get("last_error"),
        next_attempt_at: r.get("next_attempt_at"),
        reason: r.get("revoke_reason"),
        sealed: r.get("sealed"),
    }
}

fn script(w: &World, answers: Vec<Result<(), ConnectorError>>) {
    *w.connectors.fake.state().revoke_script.lock().unwrap() = VecDeque::from(answers);
}

fn calls(w: &World) -> Vec<String> {
    w.connectors
        .fake
        .state()
        .revoke_calls
        .lock()
        .unwrap()
        .clone()
}

async fn audit(w: &World, outcome: &str) -> Vec<serde_json::Value> {
    sqlx::query_scalar(
        "SELECT details FROM audit.entry WHERE action = 'integrations.issued_token.revoked' \
         AND outcome = $1 ORDER BY id",
    )
    .bind(outcome)
    .fetch_all(w.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn the_token_is_never_stored_in_clear_and_is_cleared_when_revoked() {
    let w = World::new().await;
    let conn = w.connect_fake("org-1").await;
    let token = "ghs_fictional_clear_check_1";
    let id = record(&w, conn, "TH-1", token, true, HOUR).await;
    assert!(row(&w, id).await.sealed);
    let stored: Vec<String> =
        sqlx::query_scalar("SELECT row_to_json(t)::text FROM integrations.issued_token t")
            .fetch_all(w.test.admin())
            .await
            .unwrap();
    assert_eq!(stored.len(), 1);
    assert!(
        !stored[0].contains(token),
        "the row holds the token in clear"
    );
    // an UPDATE that settles the row but keeps the sealed columns breaks the CHECK
    let err = sqlx::query("UPDATE integrations.issued_token SET state = 'revoked' WHERE id = $1")
        .bind(id)
        .execute(w.test.admin())
        .await
        .unwrap_err();
    assert_eq!(
        err.as_database_error().unwrap().code().as_deref(),
        Some("23514")
    );
    // the store opens it back: the revoker gets exactly the stored token
    let summary = revoke(&w, &[id], RevokeReason::ThreadEnded).await;
    assert_eq!(
        summary,
        RevocationSummary {
            requested: 1,
            revoked: 1,
            pending: 0
        }
    );
    assert_eq!(calls(&w), [token]);
    let r = row(&w, id).await;
    assert_eq!(r.state, "revoked");
    assert!(!r.sealed, "the sealed columns are cleared when final");
    let entries: Vec<String> = sqlx::query_scalar("SELECT to_jsonb(e)::text FROM audit.entry e")
        .fetch_all(w.test.admin())
        .await
        .unwrap();
    assert!(
        entries.iter().all(|e| !e.contains(token)),
        "an audit entry holds the token"
    );
    let stored: Vec<String> =
        sqlx::query_scalar("SELECT row_to_json(t)::text FROM integrations.issued_token t")
            .fetch_all(w.test.admin())
            .await
            .unwrap();
    assert!(stored.iter().all(|s| !s.contains(token)));
}

#[tokio::test]
async fn queries_never_return_a_secret_and_filter() {
    let w = World::new().await;
    let c1 = w.connect_fake("org-1").await;
    let c2 = w.connect_fake("org-2").await;
    let a = record(&w, c1, "TH-1", "ghs_fictional_q_a", true, HOUR).await;
    let _b = record(&w, c2, "TH-2", "ghs_fictional_q_b", false, HOUR).await;
    let host = w.svc.host();
    let all = host
        .tracked_tokens(&w.system(), &TrackedTokenQuery::provider("fake"))
        .await
        .unwrap();
    assert_eq!(all.len(), 2);
    assert!(!format!("{all:?}").contains("ghs_fictional_q_"));
    let q = TrackedTokenQuery {
        provider: "fake".into(),
        holder: Some("TH-1".into()),
        resource: Some("ACME-example/API".into()),
        restricted: Some(true),
        connection: Some(c1),
        states: vec![TrackedTokenState::Live],
        ..TrackedTokenQuery::default()
    };
    let one = host.tracked_tokens(&w.system(), &q).await.unwrap();
    assert_eq!(one.len(), 1);
    assert_eq!(one[0].id, a);
    assert_eq!(one[0].holder, "TH-1");
    assert_eq!(one[0].resources, ["acme-example/api"]);
    assert_eq!(one[0].attempts, 0);
    // unexpired only by default
    w.advance(2 * HOUR);
    assert!(
        host.tracked_tokens(&w.system(), &TrackedTokenQuery::provider("fake"))
            .await
            .unwrap()
            .is_empty()
    );
    let q = TrackedTokenQuery {
        include_expired: true,
        ..TrackedTokenQuery::provider("fake")
    };
    assert_eq!(host.tracked_tokens(&w.system(), &q).await.unwrap().len(), 2);
}

#[tokio::test]
async fn revoking_calls_the_revoker_once_per_token_and_audits_each() {
    let w = World::new().await;
    let conn = w.connect_fake("org-1").await;
    let a = record(&w, conn, "TH-1", "ghs_fictional_two_a", true, HOUR).await;
    let b = record(&w, conn, "TH-1", "ghs_fictional_two_b", false, HOUR).await;
    let summary = revoke(&w, &[a, b], RevokeReason::ThreadEnded).await;
    assert_eq!(
        summary,
        RevocationSummary {
            requested: 2,
            revoked: 2,
            pending: 0
        }
    );
    let mut seen = calls(&w);
    seen.sort();
    assert_eq!(seen, ["ghs_fictional_two_a", "ghs_fictional_two_b"]);
    for id in [a, b] {
        let r = row(&w, id).await;
        assert_eq!(
            (r.state.as_str(), r.reason.as_deref()),
            ("revoked", Some("thread_ended"))
        );
    }
    let ok = audit(&w, "success").await;
    assert_eq!(ok.len(), 2);
    assert_eq!(ok[0]["reason"], "thread_ended");
    assert_eq!(ok[0]["holder"], "TH-1");
    assert_eq!(ok[0]["provider"], "fake");
    assert_eq!(ok[0]["account"], "4242");
    assert_eq!(ok[0]["resources"][0], "acme-example/api");
    // a second request changes nothing and calls nothing
    let again = revoke(&w, &[a, b], RevokeReason::ClassGained).await;
    assert_eq!(again, RevocationSummary::default());
    assert_eq!(calls(&w).len(), 2);
}

#[tokio::test]
async fn a_failed_attempt_is_retried_by_the_job_later() {
    let w = World::new().await;
    let conn = w.connect_fake("org-1").await;
    let id = record(&w, conn, "TH-1", "ghs_fictional_retry", true, 3 * HOUR).await;
    script(&w, vec![Err(ConnectorError::Transient("boom".into()))]);
    let t0 = w.now();
    let summary = revoke(&w, &[id], RevokeReason::ClassGained).await;
    assert_eq!(
        summary,
        RevocationSummary {
            requested: 1,
            revoked: 0,
            pending: 1
        }
    );
    let r = row(&w, id).await;
    assert_eq!((r.state.as_str(), r.attempts), ("revoking", 1));
    assert_eq!(r.last_error.as_deref(), Some("transient"));
    assert!(r.next_attempt_at.unwrap() > t0, "the next attempt is later");
    assert!(r.sealed, "the token stays sealed while it can be revoked");
    let failed = audit(&w, "failed").await;
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0]["attempt"], 1);
    assert_eq!(failed[0]["error"], "transient");
    // not due yet
    w.advance(30);
    w.svc.run_issued_tokens().await.unwrap();
    assert_eq!(calls(&w).len(), 1);
    // due: the job retries and settles
    w.advance(90);
    w.svc.run_issued_tokens().await.unwrap();
    assert_eq!(calls(&w).len(), 2);
    let r = row(&w, id).await;
    assert_eq!(r.state, "revoked");
    assert!(!r.sealed);
    assert_eq!(audit(&w, "success").await.len(), 1);
}

#[tokio::test]
async fn a_token_is_revoked_after_its_connection_is_disconnected() {
    let w = World::new().await;
    let conn = w.connect_fake("org-1").await;
    let id = record(&w, conn, "TH-1", "ghs_fictional_disc_a", false, 3 * HOUR).await;
    w.svc.disconnect(&w.admin(), conn).await.unwrap();
    let summary = revoke(&w, &[id], RevokeReason::ThreadEnded).await;
    assert_eq!(
        summary,
        RevocationSummary {
            requested: 1,
            revoked: 1,
            pending: 0
        }
    );
    assert_eq!(calls(&w), ["ghs_fictional_disc_a"]);
    assert_eq!(row(&w, id).await.state, "revoked");
}

#[tokio::test]
async fn a_pending_revocation_is_retried_after_its_connection_is_disconnected() {
    let w = World::new().await;
    let conn = w.connect_fake("org-1").await;
    let id = record(&w, conn, "TH-1", "ghs_fictional_disc_b", false, 3 * HOUR).await;
    script(&w, vec![Err(ConnectorError::Transient("boom".into()))]);
    let summary = revoke(&w, &[id], RevokeReason::ThreadEnded).await;
    assert_eq!(summary.pending, 1);
    w.svc.disconnect(&w.admin(), conn).await.unwrap();
    w.advance(120);
    w.svc.run_issued_tokens().await.unwrap();
    assert_eq!(calls(&w).len(), 2, "the retry reached the revoker");
    let r = row(&w, id).await;
    assert_eq!(r.state, "revoked");
    assert!(!r.sealed);
}

#[tokio::test]
async fn a_revoking_row_past_expiry_is_settled_expired_without_a_call() {
    let w = World::new().await;
    let conn = w.connect_fake("org-1").await;
    let id = record(&w, conn, "TH-1", "ghs_fictional_expiring", true, 600).await;
    let live = record(&w, conn, "TH-2", "ghs_fictional_live_past", true, 600).await;
    script(&w, vec![Err(ConnectorError::Transient("boom".into()))]);
    revoke(&w, &[id], RevokeReason::ThreadEnded).await;
    assert_eq!(calls(&w).len(), 1);
    w.advance(601);
    w.svc.run_issued_tokens().await.unwrap();
    assert_eq!(calls(&w).len(), 1, "an expired token is not revoked");
    for id in [id, live] {
        let r = row(&w, id).await;
        assert_eq!(r.state, "expired");
        assert!(!r.sealed);
    }
    let failed = audit(&w, "failed").await;
    let last = failed.last().unwrap();
    assert_eq!(last["error"], "expired_unrevoked");
    assert_eq!(last["holder"], "TH-1");
    assert_eq!(
        failed.len(),
        2,
        "one failed attempt and the expiry; the live row adds none"
    );
}

#[tokio::test]
async fn retries_stop_at_twelve_attempts() {
    let w = World::new().await;
    let conn = w.connect_fake("org-1").await;
    let id = record(&w, conn, "TH-1", "ghs_fictional_cap", true, 10 * HOUR).await;
    script(
        &w,
        (0..30)
            .map(|_| Err(ConnectorError::Transient("down".into())))
            .collect(),
    );
    revoke(&w, &[id], RevokeReason::ThreadEnded).await;
    for _ in 0..20 {
        w.advance(11 * 60);
        w.svc.run_issued_tokens().await.unwrap();
    }
    assert_eq!(calls(&w).len(), 12);
    let r = row(&w, id).await;
    assert_eq!((r.state.as_str(), r.attempts), ("revoking", 12));
    // after expiry it is settled expired, still without another call
    w.advance(11 * HOUR);
    w.svc.run_issued_tokens().await.unwrap();
    assert_eq!(calls(&w).len(), 12);
    assert_eq!(row(&w, id).await.state, "expired");
    let failed = audit(&w, "failed").await;
    assert_eq!(failed.last().unwrap()["error"], "expired_unrevoked");
}

#[tokio::test]
async fn a_claimed_row_is_not_called_by_a_concurrent_attempt() {
    let w = World::new().await;
    let conn = w.connect_fake("org-1").await;
    let id = record(&w, conn, "TH-1", "ghs_fictional_claim", true, HOUR).await;
    *w.connectors.fake.state().revoke_delay.lock().unwrap() = Duration::from_millis(400);
    let host = w.svc.host();
    let cx = w.system();
    let ids = [id];
    let (a, b) = tokio::join!(
        host.revoke_tracked_tokens(&cx, &ids, RevokeReason::ThreadEnded),
        host.revoke_tracked_tokens(&cx, &ids, RevokeReason::ThreadEnded),
    );
    a.unwrap();
    b.unwrap();
    assert_eq!(calls(&w).len(), 1, "one attempt held the claim");
    assert_eq!(row(&w, id).await.state, "revoked");
}

#[tokio::test]
async fn the_sweep_asks_only_connections_with_live_restricted_tokens() {
    let w = World::new().await;
    let c1 = w.connect_fake("org-1").await;
    let c2 = w.connect_fake("org-2").await;
    let restricted = record(&w, c1, "TH-1", "ghs_fictional_sweep_a", true, HOUR).await;
    let unrestricted = record(&w, c2, "TH-2", "ghs_fictional_sweep_b", false, HOUR).await;
    // the connector names both; only the restricted token of the asked connection may be revoked
    *w.connectors.fake.state().stale_ids.lock().unwrap() = vec![restricted, unrestricted];
    w.svc.run_issued_tokens().await.unwrap();
    let asked = w
        .connectors
        .fake
        .state()
        .stale_calls
        .lock()
        .unwrap()
        .clone();
    assert_eq!(asked, [(c1.as_uuid(), vec![restricted])]);
    let r = row(&w, restricted).await;
    assert_eq!(
        (r.state.as_str(), r.reason.as_deref()),
        ("revoked", Some("repository_public"))
    );
    assert_eq!(row(&w, unrestricted).await.state, "live");
    assert_eq!(calls(&w), ["ghs_fictional_sweep_a"]);
    // nothing restricted is live any more: the next run asks nobody
    w.svc.run_issued_tokens().await.unwrap();
    assert_eq!(
        w.connectors.fake.state().stale_calls.lock().unwrap().len(),
        1
    );
}

#[tokio::test]
async fn a_rate_limited_answer_is_honoured() {
    let w = World::new().await;
    let conn = w.connect_fake("org-1").await;
    let id = record(&w, conn, "TH-1", "ghs_fictional_rate", true, 3 * HOUR).await;
    script(
        &w,
        vec![Err(ConnectorError::RateLimited {
            retry_after: Duration::from_secs(300),
        })],
    );
    let t0 = w.now();
    revoke(&w, &[id], RevokeReason::ThreadEnded).await;
    let r = row(&w, id).await;
    assert_eq!(r.last_error.as_deref(), Some("rate_limited"));
    let next = r.next_attempt_at.unwrap();
    assert!(
        next.as_jiff().duration_since(t0.as_jiff()).as_secs() >= 300,
        "not at the one-minute backoff"
    );
    w.advance(120);
    w.svc.run_issued_tokens().await.unwrap();
    assert_eq!(calls(&w).len(), 1);
    w.advance(181);
    w.svc.run_issued_tokens().await.unwrap();
    assert_eq!(calls(&w).len(), 2);
    assert_eq!(row(&w, id).await.state, "revoked");
}

#[tokio::test]
async fn a_token_without_a_store_key_or_connection_fails_closed() {
    let w = World::new().await;
    let unknown = ConnectionId::new();
    let err = w
        .svc
        .host()
        .record_tracked_token(
            &w.system(),
            "fake",
            new_token(unknown, "TH-1", "ghs_fictional_x", true, HOUR, w.now()),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        IntegrationsError::Unavailable | IntegrationsError::Internal | IntegrationsError::NotFound
    ));
}

fn cutoffs(w: &World, days: i64) -> Cutoffs {
    Cutoffs {
        now: w.now(),
        before: BTreeMap::from([(
            "integrations.issued_token".to_owned(),
            Timestamp::from_jiff(
                w.now()
                    .as_jiff()
                    .checked_sub(jiff::SignedDuration::from_secs(days * 24 * 3600))
                    .unwrap(),
            ),
        )]),
        holds: LegalHolds::empty(),
    }
}

#[tokio::test]
async fn the_sweeper_deletes_only_old_final_rows() {
    let w = World::new().await;
    let conn = w.connect_fake("org-1").await;
    let day = 24 * HOUR;
    let revoked_old = record(&w, conn, "TH-1", "ghs_fictional_ret_a", true, HOUR).await;
    let expired_old = record(&w, conn, "TH-2", "ghs_fictional_ret_b", true, HOUR).await;
    let live = record(&w, conn, "TH-3", "ghs_fictional_ret_c", true, 500 * day).await;
    let pending = record(&w, conn, "TH-4", "ghs_fictional_ret_d", true, 500 * day).await;
    revoke(&w, &[revoked_old], RevokeReason::ThreadEnded).await;
    script(&w, vec![Err(ConnectorError::Transient("down".into()))]);
    revoke(&w, &[pending], RevokeReason::ThreadEnded).await;
    w.advance(2 * HOUR);
    w.svc.run_issued_tokens().await.unwrap();
    assert_eq!(row(&w, expired_old).await.state, "expired");
    w.advance(400 * day);
    let recent = record(&w, conn, "TH-5", "ghs_fictional_ret_e", true, HOUR).await;
    revoke(&w, &[recent], RevokeReason::ThreadEnded).await;
    let p = IntegrationsPrivacy::new(w.svc.clone());
    let pcx = PrivacyCtx::system("integrations", w.clock.clone(), LegalHolds::empty(), None);
    // without the cutoff nothing goes
    let none = p
        .expire(
            &pcx,
            &Cutoffs {
                now: w.now(),
                before: BTreeMap::new(),
                holds: LegalHolds::empty(),
            },
        )
        .await
        .unwrap();
    assert_eq!(none.total_deleted(), 0);
    let report = p.expire(&pcx, &cutoffs(&w, 365)).await.unwrap();
    assert_eq!(report.total_deleted(), 2);
    let left: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM integrations.issued_token")
        .fetch_all(w.test.admin())
        .await
        .unwrap();
    assert_eq!(left.len(), 3);
    for id in [live, pending, recent] {
        assert!(left.contains(&id));
    }
}

#[test]
fn the_job_and_its_schedule_are_declared() {
    assert_eq!(ISSUED_TOKENS_KIND, "integrations.issued_tokens");
    let schedule = issued_tokens_schedule();
    assert_eq!(schedule.kind, ISSUED_TOKENS_KIND);
    assert_eq!(schedule.cron, "* * * * *");
    let _ = issued_tokens_job;
}

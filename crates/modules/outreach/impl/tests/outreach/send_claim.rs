//! D1: the `sending` claim of a person's send is durable before the Gmail call (ADR-0110 §11,
//! M1), the purge fence still waits for the send to be recorded, and the Mail pool needs two
//! connections for it. Needs `WRAPT_TEST_DATABASE_URL`.

use std::sync::Arc;
use std::time::Duration;

use tokio::time::timeout;
use wrapt_core::Ctx;
use wrapt_integrations_api::{EmailState, MailInvalid, MailSendError};
use wrapt_outreach_api::{
    OutreachError, OutreachSendBody, OutreachService, SendErrorCode, SendOutcome, SendStatus,
};

use crate::support::apply_fx::{ApplyFx, Mode};
use crate::support::user;

const KEY: &str = "claim-key-1";
/// The in-flight window of a claim (`service::IN_FLIGHT_SECONDS`), in seconds.
const IN_FLIGHT: i64 = 120;

fn body() -> OutreachSendBody {
    OutreachSendBody {
        to: vec!["ana@acme.example".to_owned()],
        cc: Vec::new(),
        subject: "Hello from the example team".to_owned(),
        body_md: "Hi Ana, a short note.".to_owned(),
        source_ref: None,
        subject_refs: Vec::new(),
    }
}

async fn world() -> ApplyFx {
    let fx = ApplyFx::new().await;
    fx.connections.set(user(1), Some(EmailState::Enabled));
    fx
}

fn spawn_send(
    svc: Arc<dyn OutreachService>,
    cx: Ctx,
) -> tokio::task::JoinHandle<Result<SendOutcome, OutreachError>> {
    tokio::spawn(async move { svc.send(&cx, KEY, body()).await })
}

/// `(status, error_code, fingerprint present)` of the committed rows, read on the admin pool.
async fn rows(fx: &ApplyFx) -> Vec<(String, Option<String>, String)> {
    sqlx::query_as(
        "SELECT status, error_code, idempotency_key FROM outreach.send_request ORDER BY created_at",
    )
    .fetch_all(fx.fx.test.admin())
    .await
    .unwrap()
}

async fn wait_entered(fx: &ApplyFx) {
    timeout(Duration::from_secs(10), fx.mail.entered.notified())
        .await
        .expect("the send reached the provider call");
}

/// Aborts the task as a crash would: its futures and the hold's transaction are dropped.
async fn crash(task: tokio::task::JoinHandle<Result<SendOutcome, OutreachError>>) {
    task.abort();
    let _ = task.await;
    // Let the dropped transaction's rollback reach the database.
    tokio::time::sleep(Duration::from_millis(300)).await;
}

#[tokio::test]
async fn a_crash_inside_the_gmail_call_leaves_a_committed_claim_and_a_retry_sends_nothing_twice() {
    let fx = world().await;
    let svc = wrapt_outreach::service(fx.deps.clone());
    fx.mail.script([Mode::Block { receipt: true }]);
    let task = spawn_send(svc.clone(), fx.cx(1));
    wait_entered(&fx).await;
    crash(task).await;

    let found = rows(&fx).await;
    assert_eq!(found.len(), 1, "the claim survived the crash");
    assert_eq!(found[0].0, "sending");
    let print: String = sqlx::query_scalar("SELECT request_fingerprint FROM outreach.send_request")
        .fetch_one(fx.fx.test.admin())
        .await
        .unwrap();
    assert!(!print.is_empty());

    // Inside the in-flight window the retry waits.
    let early = svc.send(&fx.cx(1), KEY, body()).await.unwrap_err();
    assert_eq!(early, OutreachError::InFlight);
    assert_eq!(fx.mail.call_count(), 1);

    // Past it, the stored receipt settles the row; Gmail is not called again.
    fx.fx
        .clock
        .advance(jiff::SignedDuration::from_secs(IN_FLIGHT + 1));
    let again = svc.send(&fx.cx(1), KEY, body()).await.unwrap();
    assert!(again.replayed);
    assert_eq!(again.request.status, SendStatus::Sent);
    assert_eq!(fx.mail.call_count(), 1, "no second Gmail call");
    assert_eq!(fx.mail.delivered_count(), 1);
}

#[tokio::test]
async fn a_crash_with_a_lost_receipt_ends_unknown_outcome_and_never_resends() {
    let fx = world().await;
    let svc = wrapt_outreach::service(fx.deps.clone());
    fx.mail.script([Mode::Block { receipt: false }]);
    let task = spawn_send(svc.clone(), fx.cx(1));
    wait_entered(&fx).await;
    crash(task).await;
    assert_eq!(rows(&fx).await.len(), 1, "the claim survived the crash");

    fx.fx
        .clock
        .advance(jiff::SignedDuration::from_secs(IN_FLIGHT + 1));
    let again = svc.send(&fx.cx(1), KEY, body()).await.unwrap();
    assert!(again.replayed);
    assert_eq!(again.request.status, SendStatus::Failed);
    assert_eq!(
        again.request.error_code,
        Some(SendErrorCode::UnknownOutcome)
    );
    assert_eq!(fx.mail.call_count(), 1, "no second Gmail call");
}

#[tokio::test]
async fn a_purge_waits_for_a_send_in_flight_and_a_send_after_it_never_reaches_gmail() {
    let fx = world().await;
    let svc = wrapt_outreach::service(fx.deps.clone());
    fx.mail.script([Mode::Block { receipt: true }]);
    let send = spawn_send(svc.clone(), fx.cx(1));
    wait_entered(&fx).await;

    let db = fx.deps.db.clone();
    let system = fx.system();
    let mut purge = Box::pin(wrapt_outreach::testkit::set_purge_fence(&db, &system));
    assert!(
        timeout(Duration::from_millis(700), &mut purge)
            .await
            .is_err(),
        "the purge waits while the send is in the provider call"
    );
    assert!(!send.is_finished());

    fx.mail.proceed.notify_one();
    let sent = timeout(Duration::from_secs(10), send)
        .await
        .expect("the send finished")
        .unwrap()
        .unwrap();
    assert_eq!(sent.request.status, SendStatus::Sent);
    timeout(Duration::from_secs(10), purge)
        .await
        .expect("the purge completed once the send was recorded")
        .unwrap();
    let found = rows(&fx).await;
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].0, "sent");

    // Fenced: a new send does not reach Gmail.
    let calls = fx.mail.call_count();
    let err = svc
        .send(&fx.cx(1), "another-key", body())
        .await
        .unwrap_err();
    assert_eq!(err, OutreachError::Unavailable);
    assert_eq!(fx.mail.call_count(), calls);
}

#[tokio::test]
async fn a_send_on_a_mail_pool_of_one_connection_fails_fast_before_gmail_and_claims_nothing() {
    let fx = world().await.with_a_pool_of(1, 500).await;
    let svc = wrapt_outreach::service(fx.deps.clone());
    let result = timeout(Duration::from_secs(10), svc.send(&fx.cx(1), KEY, body()))
        .await
        .expect("a pool of one never hangs the send");
    assert_eq!(result.unwrap_err(), OutreachError::Unavailable);
    assert_eq!(fx.mail.call_count(), 0, "Gmail was not reached");
    assert!(rows(&fx).await.is_empty(), "no claim");
}

#[tokio::test]
async fn a_send_on_a_mail_pool_of_two_connections_completes() {
    let fx = world().await.with_a_pool_of(2, 500).await;
    let svc = wrapt_outreach::service(fx.deps.clone());
    let sent = timeout(Duration::from_secs(10), svc.send(&fx.cx(1), KEY, body()))
        .await
        .expect("the send finished")
        .unwrap();
    assert_eq!(sent.request.status, SendStatus::Sent);
    assert_eq!(fx.mail.call_count(), 1);
}

/// A send the provider boundary refuses before anything is sent leaves no claim behind, and the
/// same key sends once when the cause is gone.
#[tokio::test]
async fn a_refused_send_removes_its_claim_and_the_same_key_sends_once_afterwards() {
    let refusals = [
        (MailSendError::NotEnabled, OutreachError::MailNotEnabled),
        (MailSendError::NeedsReauth, OutreachError::ReconnectNeeded),
        (MailSendError::Forbidden, OutreachError::PrincipalNotAllowed),
        (
            MailSendError::Invalid(MailInvalid::SubjectLength),
            OutreachError::invalid("/body", "subject_length", "The message is not valid."),
        ),
    ];
    for (refusal, expected) in refusals {
        let fx = world().await;
        let svc = wrapt_outreach::service(fx.deps.clone());
        fx.mail.script([Mode::Fail(refusal.clone())]);
        let err = svc.send(&fx.cx(1), KEY, body()).await.unwrap_err();
        assert_eq!(
            std::mem::discriminant(&err),
            std::mem::discriminant(&expected),
            "{refusal:?}"
        );
        assert!(rows(&fx).await.is_empty(), "no claim after {refusal:?}");
        let sent = svc.send(&fx.cx(1), KEY, body()).await.unwrap();
        assert!(!sent.replayed, "{refusal:?}: the retry is a fresh send");
        assert_eq!(sent.request.status, SendStatus::Sent);
        assert_eq!(fx.mail.delivered_count(), 1);
    }
}

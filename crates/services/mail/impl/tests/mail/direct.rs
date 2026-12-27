//! G3.4, 5, 7, 8, 10: direct attempts and caller-owned eligibility.
#![allow(clippy::unwrap_used)]
use crate::g3;

use futures_core::future::BoxFuture;
use g3::*;
use serde_json::json;
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec};
use wrapt_mail::testing::{Mailpit, ScriptedTransport, fresh_recipient};
use wrapt_mail::{MAX_SEND_ATTEMPTS, Mail, SmtpTransport};
use wrapt_mail_api::{EmailError, EmailSender, EmailStatus, Mailbox, codes};
use wrapt_testkit::jobs::jobs_of_kind;

#[tokio::test]
async fn direct_mailpit_delivery_and_retry_return_the_stored_provider_id() {
    let Some(pit) =
        Mailpit::require("direct_mailpit_delivery_and_retry_return_the_stored_provider_id")
    else {
        return;
    };
    let smtp = SmtpTransport::new(
        &pit.smtp_config(),
        Mailbox::new("wrapt@wrapt.example", None).unwrap(),
    )
    .unwrap();
    let e = env(Arc::new(smtp)).await;
    let recipient = fresh_recipient();
    let mut input = message("mailpit.direct");
    input.to = Mailbox::new(&recipient, None).unwrap();
    let first = e.mail.send(&e.cx, input.clone()).await.unwrap();
    let again = e.mail.send(&e.cx, input).await.unwrap();
    assert!(first.created && !again.created);
    assert_eq!(first.id, again.id);
    assert_eq!(first.provider_message_id, again.provider_message_id);
    let messages = pit.wait_for_to(&recipient, 1, Duration::from_secs(5)).await;
    assert_eq!(messages.len(), 1);
    assert_eq!(
        first.provider_message_id.as_deref(),
        Some(messages[0].id.as_str())
    );
    assert_eq!(
        messages[0].message_id,
        format!("{}@wrapt.example", first.id)
    );
    assert_cleared(&row(&e.test, first.id).await);
    assert_eq!(
        jobs_of_kind(&e.jobs, &e.db, "mail.send")
            .await
            .unwrap()
            .len(),
        0
    );
}

#[tokio::test]
async fn direct_transients_exhaust_on_the_tenth_call_and_never_resend_afterwards() {
    let transport = Arc::new(ScriptedTransport::new(vec![transient()]));
    let e = env(transport.clone()).await;
    for _ in 1..MAX_SEND_ATTEMPTS {
        assert_eq!(
            e.mail.send(&e.cx, message("exhaust")).await,
            Err(EmailError::Transient {
                code: codes::SMTP_TRANSIENT
            })
        );
    }
    for _ in 0..2 {
        assert_eq!(
            e.mail.send(&e.cx, message("exhaust")).await,
            Err(EmailError::Rejected {
                code: codes::ATTEMPTS_EXHAUSTED
            })
        );
    }
    assert_eq!(
        transport.calls(),
        usize::try_from(MAX_SEND_ATTEMPTS).unwrap()
    );
    let id = transport.sent()[0];
    let row = row(&e.test, id).await;
    assert_eq!(
        (row.status.as_str(), row.error.as_deref()),
        ("failed", Some(codes::ATTEMPTS_EXHAUSTED))
    );
    assert_eq!(row.smtp.as_deref(), Some("450 4.2.1"));
    assert_cleared(&row);
}

#[tokio::test]
async fn direct_permanent_error_and_unknown_stored_code_are_rejected_without_resend() {
    let transport = Arc::new(ScriptedTransport::new(vec![permanent()]));
    let e = env(transport.clone()).await;
    assert_eq!(
        e.mail.send(&e.cx, message("reject")).await,
        Err(EmailError::Rejected {
            code: codes::SMTP_REJECTED
        })
    );
    let id = transport.sent()[0];
    sqlx::query("UPDATE mail.message SET last_error_code = 'legacy_code' WHERE id = $1")
        .bind(id.as_uuid())
        .execute(e.test.admin())
        .await
        .unwrap();
    assert_eq!(
        e.mail.send(&e.cx, message("reject")).await,
        Err(EmailError::Rejected { code: "unknown" })
    );
    assert_eq!(transport.calls(), 1);
    assert_cleared(&row(&e.test, id).await);
}

#[tokio::test]
async fn concurrent_direct_send_returns_remaining_lease_without_another_transport_call() {
    let (transport, gate) = ScriptedTransport::new(vec![accepted()]).with_gate();
    let transport = Arc::new(transport);
    let e = env(transport.clone()).await;
    let mail = e.mail.clone();
    let cx = e.cx.clone();
    let first = tokio::spawn(async move { mail.send(&cx, message("inflight")).await });
    tokio::time::timeout(Duration::from_secs(5), gate.wait_until_blocked())
        .await
        .unwrap();
    advance(&e.clock, 7);
    let timing = wrapt_mail::SendTiming::from_config(e.mail.snapshot().config());
    assert_eq!(
        e.mail.send(&e.cx, message("inflight")).await,
        Err(EmailError::InFlight {
            retry_after: timing.lease - Duration::from_secs(7)
        })
    );
    assert_eq!(transport.calls(), 1);
    gate.release();
    assert!(first.await.unwrap().unwrap().created);
    assert!(
        !e.mail
            .send(&e.cx, message("inflight"))
            .await
            .unwrap()
            .created
    );
    assert_eq!(transport.calls(), 1);
}

struct ConditionalDelivery {
    sender: Arc<dyn EmailSender>,
    eligible: Arc<AtomicBool>,
}
impl JobHandler for ConditionalDelivery {
    fn run<'a>(&'a self, cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            if !self.eligible.load(Ordering::SeqCst) {
                return Ok(());
            }
            match self.sender.send(cx.cx(), message("conditional")).await {
                Ok(_) => Ok(()),
                Err(EmailError::Transient { code }) => Err(JobError::retryable(code)),
                Err(EmailError::InFlight { retry_after }) => Err(JobError::snooze(retry_after)),
                Err(_) => Err(JobError::permanent("delivery", "delivery")),
            }
        })
    }
}

async fn conditional(keep_eligible: bool) {
    let transport = Arc::new(ScriptedTransport::new(vec![transient(), accepted()]));
    let mut e = env(transport.clone()).await;
    let eligible = Arc::new(AtomicBool::new(true));
    e.jobs = builder(&e.mail, e.clock.clone())
        .job_kind(
            JobSpec {
                kind: "fx.deliver",
                queue: "default",
                max_attempts: 3,
                timeout: Duration::from_secs(30),
                critical: false,
            },
            Arc::new(ConditionalDelivery {
                sender: e.mail.sender(),
                eligible: eligible.clone(),
            }),
        )
        .build()
        .unwrap();
    // This fixture exercises direct send only; its original weak jobs binding is irrelevant.
    sync(&e.jobs, &e.db, &e.clock).await;
    draft(&e, "fx.deliver", json!({})).await;
    assert_eq!(once(&e).await.retried, 1);
    let id = transport.sent()[0];
    assert_eq!(row(&e.test, id).await.status, "pending");
    eligible.store(keep_eligible, Ordering::SeqCst);
    drain(&e).await;
    assert_eq!(count(&e.test).await, 1);
    if keep_eligible {
        assert_eq!(transport.calls(), 2);
        assert_eq!(
            e.mail.get(&e.cx, id).await.unwrap().status,
            EmailStatus::Sent
        );
    } else {
        assert_eq!(transport.calls(), 1);
        assert_eq!(row(&e.test, id).await.status, "pending");
        advance(&e.clock, 24 * 3600 + 1);
        let report = e
            .mail
            .core()
            .sweep(&e.cx, plus(now(&e), -90 * 86400))
            .await
            .unwrap();
        assert_eq!(report.abandoned, 1);
        let row = row(&e.test, id).await;
        assert_eq!(row.error.as_deref(), Some(codes::ABANDONED));
        assert_cleared(&row);
    }
}

#[tokio::test]
async fn caller_rechecks_conditions_and_abandons_a_now_ineligible_direct_message() {
    conditional(false).await;
}

#[tokio::test]
async fn caller_retries_a_still_eligible_direct_message() {
    conditional(true).await;
}

#[tokio::test]
async fn a_stale_attempt_cannot_overwrite_privacy_erasure_or_a_newer_attempt() {
    for delete in [true, false] {
        let (transport, gate) = ScriptedTransport::new(vec![accepted()]).with_gate();
        let transport = Arc::new(transport);
        let e = env(transport.clone()).await;
        let mail = e.mail.clone();
        let cx = e.cx.clone();
        let send = tokio::spawn(async move { mail.send(&cx, message("erased.inflight")).await });
        tokio::time::timeout(Duration::from_secs(5), gate.wait_until_blocked())
            .await
            .unwrap();
        let privacy = wrapt_mail::MailPrivacy::new(e.db.clone(), e.clock.clone());
        let mut ids = wrapt_privacy_api::SubjectIdentifiers::new(
            wrapt_privacy_api::SubjectKind::ExternalPerson,
        );
        ids.emails = vec!["MAYA@WRAPT.EXAMPLE".to_owned()];
        let mode = if delete {
            wrapt_privacy_api::EraseMode::Delete
        } else {
            wrapt_privacy_api::EraseMode::Pseudonymize
        };
        let cx = wrapt_privacy_api::PrivacyCtx::system(
            "mail",
            e.clock.clone(),
            wrapt_privacy_api::LegalHolds::empty(),
            None,
        );
        wrapt_privacy_api::PrivacyHandler::erase(&privacy, &cx, &ids, mode)
            .await
            .unwrap();
        gate.release();
        assert_eq!(
            send.await.unwrap(),
            Err(if delete {
                EmailError::NotFound
            } else {
                EmailError::Rejected {
                    code: codes::ERASED,
                }
            })
        );
    }
    // The late receipt from attempt one cannot record over a reclaimed attempt two.
    let (transport, gate) = ScriptedTransport::new(vec![accepted()]).with_gate();
    let transport = Arc::new(transport);
    let e = env(transport.clone()).await;
    let mail = e.mail.clone();
    let cx = e.cx.clone();
    let first = tokio::spawn(async move { mail.send(&cx, message("stale")).await });
    tokio::time::timeout(Duration::from_secs(5), gate.wait_until_blocked())
        .await
        .unwrap();
    advance(&e.clock, 111);
    let newer = Arc::new(ScriptedTransport::new(vec![Ok(
        wrapt_mail::TransportReceipt {
            provider_message_id: Some("NEWER".to_owned()),
        },
    )]));
    let mail = Mail::new(e.db.clone(), e.clock.clone(), config(), Some(newer.clone())).unwrap();
    let delivered = mail.send(&e.cx, message("stale")).await.unwrap();
    gate.release();
    assert_eq!(
        first.await.unwrap().unwrap().provider_message_id,
        delivered.provider_message_id
    );
    assert_eq!(
        row(&e.test, delivered.id).await.provider.as_deref(),
        Some("NEWER")
    );
    assert_eq!(newer.calls(), 1);
}

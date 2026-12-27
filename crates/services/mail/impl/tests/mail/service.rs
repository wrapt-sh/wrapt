//! G3.1, 12, 13: storage, idempotency and authorization.
#![allow(clippy::unwrap_used)]
use crate::g3;

use g3::*;
use std::sync::Arc;
use wrapt_core::{Actor, Ctx, principal::SYSTEM_USER_ID};
use wrapt_mail::testing::ScriptedTransport;
use wrapt_mail::{Mail, MailConfig, SendTiming};
use wrapt_mail_api::{Delivery, EmailError, EmailId, EmailSender, EmailStatus, Mailbox};
use wrapt_testkit::jobs::jobs_of_kind;

#[tokio::test]
async fn enqueue_is_idempotent_and_rejects_content_or_cross_mode_reuse() {
    let e = env(Arc::new(ScriptedTransport::new(vec![accepted()]))).await;
    let first = e.mail.enqueue(&e.cx, message("one")).await.unwrap();
    let again = e.mail.enqueue(&e.cx, message("one")).await.unwrap();
    assert!(first.created && !again.created);
    assert_eq!(first.id, again.id);
    assert_eq!(first.status, EmailStatus::Pending);
    assert_eq!(count(&e.test).await, 1);
    let jobs = jobs_of_kind(&e.jobs, &e.db, "mail.send").await.unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(
        jobs[0].unique_key.as_deref(),
        Some(format!("mail.send:{}", first.id).as_str())
    );
    assert_eq!(jobs[0].actor["type"], "system");
    assert_eq!(jobs[0].actor["component"], "mail");
    assert_eq!(jobs[0].correlation_id, e.cx.correlation_id());
    let stored = row(&e.test, first.id).await;
    assert_eq!(stored.requester, e.cx.actor().user_id().as_uuid());
    assert_eq!(stored.requester_kind, "user");
    assert_eq!(stored.correlation, e.cx.correlation_id().as_uuid());
    assert_eq!(
        (stored.created, stored.updated, stored.attempts),
        (now(&e), now(&e), 0)
    );
    let mut changed = message("one");
    changed.subject.push('!');
    assert_eq!(
        e.mail.enqueue(&e.cx, changed).await,
        Err(EmailError::IdempotencyKeyReused)
    );
    assert_eq!(
        e.mail.send(&e.cx, message("one")).await,
        Err(EmailError::IdempotencyKeyReused)
    );
    e.mail.send(&e.cx, message("direct")).await.unwrap();
    assert_eq!(
        e.mail.enqueue(&e.cx, message("direct")).await,
        Err(EmailError::IdempotencyKeyReused)
    );
    let view = e.mail.get(&e.cx, first.id).await.unwrap();
    assert_eq!(
        (
            view.template.as_str(),
            view.delivery,
            view.status,
            view.attempts
        ),
        ("mail.test", Delivery::Queued, EmailStatus::Pending, 0)
    );
    assert_eq!(
        (
            view.provider_message_id,
            view.error_code,
            view.smtp_status,
            view.sent_at,
            view.failed_at
        ),
        (None, None, None, None, None)
    );
    assert_eq!(
        e.mail.get(&e.cx, EmailId::new()).await,
        Err(EmailError::NotFound)
    );
}

#[tokio::test]
async fn concurrent_enqueues_create_one_row_and_one_job() {
    let e = env(Arc::new(ScriptedTransport::new(vec![]))).await;
    let a = e.mail.clone();
    let cx = e.cx.clone();
    let b = e.mail.clone();
    let other = e.cx.clone();
    let (a, b) = tokio::join!(
        tokio::spawn(async move { a.enqueue(&cx, message("race")).await }),
        tokio::spawn(async move { b.enqueue(&other, message("race")).await })
    );
    let (a, b) = (a.unwrap().unwrap(), b.unwrap().unwrap());
    assert_eq!(a.id, b.id);
    assert_ne!(a.created, b.created);
    assert_eq!(count(&e.test).await, 1);
    assert_eq!(
        jobs_of_kind(&e.jobs, &e.db, "mail.send")
            .await
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn fingerprint_covers_all_parts_presence_and_case_folded_address() {
    let e = env(Arc::new(ScriptedTransport::new(vec![]))).await;
    let first = e.mail.enqueue(&e.cx, message("fingerprint")).await.unwrap();
    let mut same = message("fingerprint");
    same.to = Mailbox::new("MAYA@WRAPT.EXAMPLE", Some("Maya Example")).unwrap();
    assert_eq!(e.mail.enqueue(&e.cx, same).await.unwrap().id, first.id);
    for part in 0..6 {
        let mut changed = message("fingerprint");
        match part {
            0 => changed.template = "mail.other".to_owned(),
            1 => {
                changed.to = Mailbox::new("other@wrapt.example", Some("Maya Example")).unwrap();
            }
            2 => changed.to = Mailbox::new("maya@wrapt.example", None).unwrap(),
            3 => changed.subject.push('!'),
            4 => changed.text.push('!'),
            _ => changed.html = None,
        }
        assert_eq!(
            e.mail.enqueue(&e.cx, changed).await,
            Err(EmailError::IdempotencyKeyReused)
        );
    }
    let mut absent = message("presence");
    absent.to = Mailbox::new("maya@wrapt.example", None).unwrap();
    e.mail.enqueue(&e.cx, absent).await.unwrap();
    let mut present = message("presence");
    present.to = Mailbox::new("maya@wrapt.example", Some("")).unwrap();
    assert_eq!(
        e.mail.enqueue(&e.cx, present).await,
        Err(EmailError::IdempotencyKeyReused)
    );
}

#[tokio::test]
async fn disabled_and_agents_store_nothing_and_agents_are_refused_first() {
    let e = env(Arc::new(ScriptedTransport::new(vec![]))).await;
    let mail = Mail::new(e.db.clone(), e.clock.clone(), MailConfig::default(), None).unwrap();
    assert_eq!(
        mail.send(&e.cx, message("off")).await,
        Err(EmailError::Disabled)
    );
    assert_eq!(
        mail.enqueue(&e.cx, message("off")).await,
        Err(EmailError::Disabled)
    );
    for mail in [&mail, &e.mail] {
        let agent = agent(&e.cx);
        let mut invalid = message("agent");
        invalid.subject.clear();
        assert_eq!(
            mail.send(&agent, invalid.clone()).await,
            Err(EmailError::Forbidden)
        );
        assert_eq!(
            mail.enqueue(&agent, invalid).await,
            Err(EmailError::Forbidden)
        );
        assert_eq!(
            mail.get(&agent, EmailId::new()).await,
            Err(EmailError::Forbidden)
        );
    }
    assert_eq!(count(&e.test).await, 0);
}

#[tokio::test]
async fn missing_or_dropped_jobs_roll_back_storage_and_second_binding_is_ignored() {
    let e = env(Arc::new(ScriptedTransport::new(vec![]))).await;
    let mail = Mail::new(
        e.db.clone(),
        e.clock.clone(),
        config(),
        Some(Arc::new(ScriptedTransport::new(vec![]))),
    )
    .unwrap();
    assert_eq!(
        mail.enqueue(&e.cx, message("unbound")).await,
        Err(EmailError::Unavailable("jobs"))
    );
    let jobs = builder(&mail, e.clock.clone()).build().unwrap();
    mail.bind_jobs(&jobs);
    drop(jobs);
    mail.bind_jobs(&e.jobs);
    assert_eq!(
        mail.enqueue(&e.cx, message("dropped")).await,
        Err(EmailError::Unavailable("jobs"))
    );
    assert_eq!(count(&e.test).await, 0);
}

#[tokio::test]
async fn service_revalidates_and_reparses_addresses_and_records_actor_kinds() {
    let e = env(Arc::new(ScriptedTransport::new(vec![]))).await;
    let mut invalid = message("invalid");
    invalid.subject = "bad\r\nheader".to_owned();
    assert!(matches!(
        e.mail.enqueue(&e.cx, invalid).await,
        Err(EmailError::Invalid {
            field: "subject",
            ..
        })
    ));
    let mut invalid = message("address");
    invalid.to = Mailbox::new("maya@bad..example", None).unwrap();
    assert_eq!(
        e.mail.send(&e.cx, invalid).await,
        Err(EmailError::Invalid {
            field: "to",
            rule: "address_syntax"
        })
    );
    assert_eq!(count(&e.test).await, 0);
    for (actor, key) in [
        (
            Actor::System {
                user_id: SYSTEM_USER_ID,
                component: "test.mail".to_owned(),
            },
            "system",
        ),
        (
            Actor::Integration {
                user_id: SYSTEM_USER_ID,
                integration: "fixture".to_owned(),
            },
            "integration",
        ),
    ] {
        let cx = Ctx::builder(
            actor,
            wrapt_core::principal::Principal::system(),
            e.clock.clone(),
        )
        .build()
        .unwrap();
        let id = e.mail.enqueue(&cx, message(key)).await.unwrap().id;
        let row = row(&e.test, id).await;
        assert_eq!(row.requester_kind, key);
        assert_eq!(row.requester, SYSTEM_USER_ID.as_uuid());
    }
}

#[tokio::test]
async fn construction_and_timing_are_content_free() {
    let e = env(Arc::new(ScriptedTransport::new(vec![]))).await;
    assert!(Mail::new(e.db.clone(), e.clock.clone(), config(), None).is_err());
    let mut invalid = config();
    invalid.from = Some("sensitive@".to_owned());
    let Err(err) = Mail::new(
        e.db.clone(),
        e.clock.clone(),
        invalid,
        Some(Arc::new(ScriptedTransport::new(vec![]))),
    ) else {
        panic!("invalid sender accepted");
    };
    assert!(!format!("{err:?} {err}").contains("sensitive"));
    let timing = SendTiming::from_config(e.mail.snapshot().config());
    assert_eq!(timing.attempt_budget, e.mail.attempt_budget());
    assert_eq!(
        timing.job_timeout,
        timing.attempt_budget + std::time::Duration::from_secs(30)
    );
    assert_eq!(
        timing.lease,
        timing.job_timeout + std::time::Duration::from_secs(60)
    );
    let disabled =
        Mail::from_config(e.db.clone(), e.clock.clone(), &MailConfig::default()).unwrap();
    assert_eq!(
        disabled.send(&e.cx, message("disabled")).await,
        Err(EmailError::Disabled)
    );
}

#[tokio::test]
async fn a_weak_sender_works_while_mail_lives_and_releases_the_transport_after() {
    let e = env(Arc::new(ScriptedTransport::new(vec![]))).await;
    let transport = Arc::new(ScriptedTransport::new(vec![accepted(), accepted()]));
    let mail = Mail::new(
        e.db.clone(),
        e.clock.clone(),
        config(),
        Some(transport.clone()),
    )
    .unwrap();
    let weak = mail.weak_sender();
    let strong = mail.sender();

    let via_weak = weak.send(&e.cx, message("weak")).await.unwrap();
    let via_strong = strong.send(&e.cx, message("strong")).await.unwrap();
    assert!(via_weak.created && via_strong.created);
    assert_eq!(transport.calls(), 2);
    // The same key answers the same way through either handle.
    let again = weak.send(&e.cx, message("strong")).await.unwrap();
    assert_eq!((again.id, again.created), (via_strong.id, false));
    let budget = mail.attempt_budget();
    assert_eq!(weak.attempt_budget(), budget);
    weak.get(&e.cx, via_weak.id).await.unwrap();

    drop(strong);
    assert!(Arc::strong_count(&transport) > 1);
    drop(mail);
    assert_eq!(
        Arc::strong_count(&transport),
        1,
        "the weak sender holds no transport"
    );
    let gone = EmailError::Unavailable("mail");
    assert_eq!(weak.send(&e.cx, message("late")).await, Err(gone.clone()));
    assert_eq!(
        weak.enqueue(&e.cx, message("late")).await.unwrap_err(),
        gone
    );
    assert_eq!(weak.get(&e.cx, via_weak.id).await.unwrap_err(), gone);
    assert_eq!(weak.attempt_budget(), budget);
}

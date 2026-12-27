//! D4: the mail state is swappable at run time, ordered by generation, and followed by workers.
#![allow(clippy::unwrap_used)]
use crate::g3;

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use futures_core::future::BoxFuture;
use g3::*;
use tokio::sync::Notify;
use wrapt_core::time::ManualClock;
use wrapt_mail::{
    Candidate, ConfigSource, FILE_GENERATION, Mail, MailConfig, Reconfigured, SourceError,
    testing::ScriptedTransport,
};
use wrapt_mail_api::{EmailError, EmailSender};

struct Off {
    test: wrapt_testkit::TestDb,
    clock: Arc<ManualClock>,
    cx: wrapt_core::Ctx,
    mail: Mail,
}

async fn off() -> Off {
    let test = wrapt_testkit::TestDb::new().await.unwrap();
    let db = test.db().with_statement_timeout(Duration::from_secs(60));
    let clock = wrapt_testkit::manual_clock();
    let cx = wrapt_testkit::user_ctx(clock.clone());
    let mail = Mail::new(db, clock.clone(), MailConfig::default(), None).unwrap();
    Off {
        test,
        clock,
        cx,
        mail,
    }
}

fn candidate(generation: u64) -> Candidate {
    Candidate {
        generation,
        config: config(),
    }
}

#[tokio::test]
async fn a_send_after_reconfigure_uses_the_new_transport_and_the_old_one_is_dropped() {
    let e = off().await;
    assert_eq!(
        e.mail.send(&e.cx, message("a")).await,
        Err(EmailError::Disabled)
    );
    let first = Arc::new(ScriptedTransport::new(vec![accepted()]));
    let outcome = e
        .mail
        .reconfigure_with_transport(candidate(1), Some(first.clone()))
        .await;
    assert_eq!(outcome, Ok(Reconfigured::Installed));
    e.mail.send(&e.cx, message("b")).await.unwrap();
    assert_eq!(first.calls(), 1);

    let second = Arc::new(ScriptedTransport::new(vec![accepted()]));
    e.mail
        .reconfigure_with_transport(candidate(2), Some(second.clone()))
        .await
        .unwrap();
    e.mail.send(&e.cx, message("c")).await.unwrap();
    assert_eq!((first.calls(), second.calls()), (1, 1));
    let weak = Arc::downgrade(&first);
    drop(first);
    assert!(
        weak.upgrade().is_none(),
        "the replaced transport is released"
    );
    drop(e.test);
}

#[tokio::test]
async fn a_failed_build_keeps_the_old_state_with_a_field_only_error() {
    let e = off().await;
    let transport = Arc::new(ScriptedTransport::new(vec![accepted()]));
    e.mail
        .reconfigure_with_transport(candidate(1), Some(transport.clone()))
        .await
        .unwrap();
    let mut broken = config();
    broken.smtp = None;
    let error = e
        .mail
        .reconfigure(Candidate {
            generation: 2,
            config: broken,
        })
        .await
        .unwrap_err();
    assert_eq!(error.field, "smtp");
    let state = e.mail.snapshot();
    assert_eq!(state.generation(), 1);
    assert!(e.mail.is_enabled());
    e.mail.send(&e.cx, message("kept")).await.unwrap();
    assert_eq!(transport.calls(), 1);
}

#[tokio::test]
async fn disabling_makes_store_answer_disabled() {
    let e = off().await;
    e.mail
        .reconfigure_with_transport(
            candidate(1),
            Some(Arc::new(ScriptedTransport::new(vec![accepted()]))),
        )
        .await
        .unwrap();
    e.mail
        .reconfigure(Candidate {
            generation: 2,
            config: MailConfig::default(),
        })
        .await
        .unwrap();
    assert!(!e.mail.is_enabled());
    assert_eq!(
        e.mail.enqueue(&e.cx, message("x")).await,
        Err(EmailError::Disabled)
    );
}

#[tokio::test]
async fn an_enabled_file_configuration_cannot_be_replaced_by_a_lower_candidate() {
    let e = off().await;
    let mail = Mail::new(
        e.test.db().clone(),
        e.clock.clone(),
        config(),
        Some(Arc::new(ScriptedTransport::new(vec![accepted()]))),
    )
    .unwrap();
    assert_eq!(mail.snapshot().generation(), FILE_GENERATION);
    assert_eq!(
        mail.reconfigure(Candidate {
            generation: 7,
            config: MailConfig::default(),
        })
        .await,
        Ok(Reconfigured::Stale)
    );
    assert!(mail.is_enabled());
}

struct Counting {
    calls: AtomicUsize,
    answer: Mutex<Option<(u64, bool)>>,
}

impl Counting {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            calls: AtomicUsize::new(0),
            answer: Mutex::new(None),
        })
    }
    fn say(&self, answer: Option<(u64, bool)>) {
        *self.answer.lock().unwrap() = answer;
    }
    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl ConfigSource for Counting {
    fn fetch(&self) -> BoxFuture<'_, Result<Option<Candidate>, SourceError>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let answer = *self.answer.lock().unwrap();
        Box::pin(async move {
            Ok(answer.map(|(generation, enabled)| Candidate {
                generation,
                config: if enabled {
                    config()
                } else {
                    MailConfig::default()
                },
            }))
        })
    }
}

#[tokio::test]
async fn refresh_follows_the_source_within_the_ttl_and_not_twice_inside_it() {
    let e = off().await;
    let source = Counting::new();
    e.mail.set_source(source.clone());

    // Silence keeps the state.
    e.mail.refresh_if_stale().await;
    assert_eq!((source.calls(), e.mail.is_enabled()), (1, false));

    source.say(Some((3, true)));
    e.mail.refresh_if_stale().await;
    assert_eq!(
        source.calls(),
        1,
        "inside the TTL the source is not asked again"
    );
    assert!(!e.mail.is_enabled());

    e.clock.advance(jiff::SignedDuration::from_secs(6));
    e.mail.refresh_if_stale().await;
    assert_eq!(source.calls(), 2);
    assert!(e.mail.is_enabled());
    assert_eq!(e.mail.snapshot().generation(), 3);

    // The same generation is not rebuilt; a later disable is followed after the TTL.
    source.say(Some((4, false)));
    e.clock.advance(jiff::SignedDuration::from_secs(6));
    e.mail.refresh_if_stale().await;
    assert!(!e.mail.is_enabled());

    // Silence again leaves the last state.
    source.say(None);
    e.clock.advance(jiff::SignedDuration::from_secs(6));
    e.mail.refresh_if_stale().await;
    assert_eq!(e.mail.snapshot().generation(), 4);
}

#[tokio::test]
async fn store_asks_the_source_first() {
    let e = off().await;
    let source = Counting::new();
    source.say(Some((1, true)));
    e.mail.set_source(source.clone());
    // The Smtp transport is built from the config but never reached: the record is stored.
    let receipt = e.mail.enqueue(&e.cx, message("q")).await;
    assert_eq!(source.calls(), 1);
    // Without bound jobs the enqueue answers Unavailable("jobs"), but not Disabled.
    assert_ne!(receipt, Err(EmailError::Disabled));
}

struct Gated {
    started: Notify,
    release: Notify,
    generation: u64,
}

impl ConfigSource for Gated {
    fn fetch(&self) -> BoxFuture<'_, Result<Option<Candidate>, SourceError>> {
        Box::pin(async move {
            self.started.notify_one();
            self.release.notified().await;
            Ok(Some(Candidate {
                generation: self.generation,
                config: config(),
            }))
        })
    }
}

#[tokio::test]
async fn an_older_candidate_finishing_late_cannot_undo_a_newer_one() {
    // The older refresh holds its fetch while the newer save arrives and finishes after it.
    let e = off().await;
    let gated = Arc::new(Gated {
        started: Notify::new(),
        release: Notify::new(),
        generation: 1,
    });
    e.mail.set_source(gated.clone());
    let refresh = {
        let mail = e.mail.clone();
        tokio::spawn(async move { mail.refresh_if_stale().await })
    };
    gated.started.notified().await;
    let save = {
        let mail = e.mail.clone();
        tokio::spawn(async move {
            mail.reconfigure_with_transport(
                candidate(2),
                Some(Arc::new(ScriptedTransport::new(vec![accepted()]))),
            )
            .await
        })
    };
    tokio::task::yield_now().await;
    gated.release.notify_one();
    refresh.await.unwrap();
    assert_eq!(save.await.unwrap(), Ok(Reconfigured::Installed));
    assert_eq!(e.mail.snapshot().generation(), 2);

    // And the other order: a refresh that returns an older generation after a newer install.
    e.clock.advance(jiff::SignedDuration::from_secs(6));
    let refresh = {
        let mail = e.mail.clone();
        tokio::spawn(async move { mail.refresh_if_stale().await })
    };
    gated.started.notified().await;
    gated.release.notify_one();
    refresh.await.unwrap();
    assert_eq!(e.mail.snapshot().generation(), 2);
    assert!(e.mail.is_enabled());
}

#[tokio::test]
async fn an_in_flight_send_finishes_with_the_state_it_started_with() {
    let e = off().await;
    let (transport, gate) = ScriptedTransport::new(vec![accepted()]).with_gate();
    let transport = Arc::new(transport);
    e.mail
        .reconfigure_with_transport(candidate(1), Some(transport.clone()))
        .await
        .unwrap();
    let send = {
        let mail = e.mail.clone();
        let cx = e.cx.clone();
        tokio::spawn(async move { mail.send(&cx, message("slow")).await })
    };
    gate.wait_until_blocked().await;
    e.mail
        .reconfigure(Candidate {
            generation: 2,
            config: MailConfig::default(),
        })
        .await
        .unwrap();
    assert!(!e.mail.is_enabled());
    gate.release();
    assert!(send.await.unwrap().is_ok());
}

#[tokio::test]
async fn weak_sender_releases_the_current_transport_when_the_service_drops() {
    let e = off().await;
    let transport = Arc::new(ScriptedTransport::new(vec![accepted()]));
    e.mail
        .reconfigure_with_transport(candidate(1), Some(transport.clone()))
        .await
        .unwrap();
    let weak_sender = e.mail.weak_sender();
    assert_eq!(weak_sender.attempt_budget(), Duration::from_secs(20));
    let Off { mail, cx, .. } = e;
    drop(mail);
    let weak = Arc::downgrade(&transport);
    drop(transport);
    assert!(weak.upgrade().is_none());
    assert_eq!(
        weak_sender.send(&cx, message("late")).await,
        Err(EmailError::Unavailable("mail"))
    );
}

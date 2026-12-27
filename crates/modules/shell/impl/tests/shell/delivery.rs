//! Notification delivery (plan D11): the channel trait with the in-app channel, and the
//! channels a type reaches for a user (registry defaults overridden by `notification_pref`).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use support::{Fx, user};
use wrapt_db::Db;
use wrapt_realtime::broadcast::BroadcastMessage;
use wrapt_shell::{
    DeliveryChannel, DeliveryError, InAppChannel, Notice, PublishFailed, Publisher,
    effective_channels, push::set_push_enabled, resolve_channels, resolve_channels_with_push,
};
use wrapt_shell_api::{Channel, InboxClass, ShellError};

use Channel::{EmailDigest, EmailImmediate, InApp, Push};

fn prefs(pairs: &[(Channel, bool)]) -> HashMap<Channel, bool> {
    pairs.iter().copied().collect()
}

#[test]
fn channels_are_the_defaults_overridden_by_class_then_type() {
    let defaults = [InApp, EmailImmediate];
    let none = prefs(&[]);
    assert_eq!(
        resolve_channels(&defaults, &none, &none),
        [InApp, EmailImmediate]
    );
    // a class switches a default off and another channel on
    let class = prefs(&[(EmailImmediate, false), (EmailDigest, true)]);
    assert_eq!(
        resolve_channels(&defaults, &class, &none),
        [InApp, EmailDigest]
    );
    // a type's own choice wins over its class
    let ty = prefs(&[(EmailImmediate, true), (EmailDigest, false), (Push, true)]);
    assert_eq!(
        resolve_channels(&defaults, &class, &ty),
        [InApp, EmailImmediate, Push]
    );
}

#[test]
fn in_app_cannot_be_switched_off() {
    let off = prefs(&[(InApp, false)]);
    assert_eq!(resolve_channels(&[InApp], &off, &off), [InApp]);
    // even a type that forgot to list it reaches the app
    assert_eq!(
        resolve_channels(&[EmailImmediate], &prefs(&[]), &off),
        [InApp, EmailImmediate]
    );
}

async fn set_pref(fx: &Fx, n: u128, key: &str, channel: &str, enabled: bool) {
    sqlx::query(
        "INSERT INTO shell.notification_pref (user_id, type_or_class, channel, enabled) \
         VALUES ($1, $2, $3, $4)",
    )
    .bind(user(n).as_uuid())
    .bind(key)
    .bind(channel)
    .bind(enabled)
    .execute(fx.test.admin())
    .await
    .unwrap();
}

#[tokio::test]
async fn stored_preferences_override_the_registry_per_user() {
    let fx = Fx::comments().await;
    let default = effective_channels(&fx.deps, user(2), "comments.mention")
        .await
        .unwrap();
    assert_eq!(default, [InApp, EmailImmediate, EmailDigest]);
    set_pref(&fx, 2, "mention", "email_immediate", false).await;
    assert_eq!(
        effective_channels(&fx.deps, user(2), "comments.mention")
            .await
            .unwrap(),
        [InApp, EmailDigest]
    );
    // another user and another class are untouched
    assert_eq!(
        effective_channels(&fx.deps, user(3), "comments.mention")
            .await
            .unwrap(),
        [InApp, EmailImmediate, EmailDigest]
    );
    assert_eq!(
        effective_channels(&fx.deps, user(2), "tasks.assigned")
            .await
            .unwrap(),
        [InApp]
    );
    // the type's own row wins over the class's
    set_pref(&fx, 2, "comments.mention", "email_immediate", true).await;
    assert_eq!(
        effective_channels(&fx.deps, user(2), "comments.mention")
            .await
            .unwrap(),
        [InApp, EmailImmediate, EmailDigest]
    );
    // an unknown type is an error, not an empty list
    let e = effective_channels(&fx.deps, user(2), "nope.nothing").await;
    assert!(matches!(e, Err(ShellError::UnknownType(_))), "{e:?}");
    // the class of the type is what a class key means
    let class: InboxClass = fx.deps.registry.spec("comments.reply").unwrap().class;
    assert_eq!(class, InboxClass::Mention);
    set_pref(&fx, 3, "mention", "push", true).await;
    assert_eq!(
        effective_channels(&fx.deps, user(3), "comments.reply")
            .await
            .unwrap(),
        [InApp, EmailDigest, Push]
    );
}

#[derive(Default)]
struct Recorder {
    sent: Mutex<Vec<BroadcastMessage>>,
    fail: bool,
}

#[async_trait]
impl Publisher for Recorder {
    async fn publish(&self, _db: &Db, messages: &[BroadcastMessage]) -> Result<(), PublishFailed> {
        if self.fail {
            return Err(PublishFailed("down".to_owned()));
        }
        self.sent.lock().unwrap().extend_from_slice(messages);
        Ok(())
    }
}

fn notice(type_id: &str) -> Notice {
    Notice {
        item_id: uuid::Uuid::now_v7(),
        type_id: type_id.to_owned(),
        class: InboxClass::Mention,
    }
}

#[tokio::test]
async fn the_in_app_channel_sends_one_kind_only_notice_per_delivery() {
    let fx = Fx::comments().await;
    let recorder = Arc::new(Recorder::default());
    let channel = InAppChannel::new(fx.deps.db.clone(), recorder.clone());
    assert_eq!(channel.channel(), InApp);
    let delivered = channel
        .deliver(
            &fx.ctx(2),
            user(2),
            &[notice("comments.mention"), notice("comments.reply")],
        )
        .await
        .unwrap();
    assert_eq!(delivered.items, 2);
    let sent = recorder.sent.lock().unwrap().clone();
    assert_eq!(sent.len(), 1, "one refetch notice covers the batch");
    match &sent[0] {
        BroadcastMessage::User {
            user_id,
            kind,
            reference,
            id,
            acl,
            entity_id,
        } => {
            assert_eq!(*user_id, user(2));
            assert_eq!(kind, "inbox.item.created");
            assert!(reference.is_none() && id.is_none() && acl.is_none() && entity_id.is_none());
        }
        other => panic!("{other:?}"),
    }
    // nothing to deliver, nothing sent
    let none = channel.deliver(&fx.ctx(2), user(2), &[]).await.unwrap();
    assert_eq!(none.items, 0);
    assert_eq!(recorder.sent.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_failing_publisher_is_a_transient_delivery_error() {
    let fx = Fx::comments().await;
    let recorder = Arc::new(Recorder {
        fail: true,
        ..Recorder::default()
    });
    let channel = InAppChannel::new(fx.deps.db.clone(), recorder);
    let e = channel
        .deliver(&fx.ctx(2), user(2), &[notice("comments.mention")])
        .await;
    assert!(matches!(e, Err(DeliveryError::Transient(_))), "{e:?}");
}

// The fake email sender of the SV8c tests behaves like SV4's service.

mod fake_sender {
    use super::Fx;
    use super::support;
    use support::email::{FakeSender, Scripted};
    use wrapt_mail_api::{EmailError, EmailMessage, EmailSender, Mailbox, codes};

    fn message(key: &str, text: &str) -> EmailMessage {
        EmailMessage::new(
            Mailbox::new("user2@wrapt.example", Some("Fictional user 2")).unwrap(),
            "Subject".to_owned(),
            text.to_owned(),
            None,
            "shell.immediate".to_owned(),
            key.to_owned(),
        )
        .unwrap()
    }

    #[tokio::test]
    async fn a_key_reused_with_other_content_is_refused() {
        let test_clock = wrapt_testkit::manual_clock();
        let cx = support::ctx_of(support::principal(1), &test_clock);
        let fake = FakeSender::new();
        fake.send(&cx, message("k1", "one")).await.unwrap();
        let err = fake.send(&cx, message("k1", "two")).await.unwrap_err();
        assert_eq!(err, EmailError::IdempotencyKeyReused);
        assert_eq!(fake.delivered().len(), 1);
        assert_eq!(fake.calls().len(), 2);
    }

    #[tokio::test]
    async fn a_sent_key_is_not_delivered_again() {
        let test_clock = wrapt_testkit::manual_clock();
        let cx = support::ctx_of(support::principal(1), &test_clock);
        let fake = FakeSender::new();
        let first = fake.send(&cx, message("k1", "one")).await.unwrap();
        assert!(first.created);
        let again = fake.send(&cx, message("k1", "one")).await.unwrap();
        assert!(!again.created);
        assert_eq!(again.id, first.id);
        assert_eq!(fake.delivered().len(), 1);
        assert_eq!(fake.calls().len(), 2);
    }

    #[tokio::test]
    async fn an_abandoned_key_is_rejected_with_its_code() {
        let test_clock = wrapt_testkit::manual_clock();
        let cx = support::ctx_of(support::principal(1), &test_clock);
        let fake = FakeSender::new();
        fake.script([Scripted::Transient(codes::TIMEOUT)]);
        let err = fake.send(&cx, message("k1", "one")).await.unwrap_err();
        assert_eq!(
            err,
            EmailError::Transient {
                code: codes::TIMEOUT
            }
        );
        fake.abandon("k1");
        let err = fake.send(&cx, message("k1", "one")).await.unwrap_err();
        assert_eq!(
            err,
            EmailError::Rejected {
                code: codes::ABANDONED
            }
        );
        assert!(fake.delivered().is_empty());
        // A new key (the shell's next mail generation) delivers.
        fake.send(&cx, message("k1:g1", "one")).await.unwrap();
        assert_eq!(fake.delivered().len(), 1);
    }

    #[tokio::test]
    async fn scripted_results_and_the_acceptance_window() {
        let test_clock = wrapt_testkit::manual_clock();
        let cx = support::ctx_of(support::principal(1), &test_clock);
        let fake = FakeSender::new();
        fake.script([Scripted::AcceptedThenTransient]);
        let m = message("k1", "one");
        assert!(matches!(
            fake.send(&cx, m.clone()).await,
            Err(EmailError::Transient { .. })
        ));
        assert_eq!(fake.delivered().len(), 1);
        // The key is still pending: the retry (default `Ok`) delivers the same message again.
        let ok = fake.send(&cx, m.clone()).await.unwrap();
        assert!(!ok.created);
        assert_eq!(fake.delivered(), vec![m.clone(), m]);
        fake.script([Scripted::Disabled, Scripted::Rejected(codes::SMTP_REJECTED)]);
        assert_eq!(
            fake.send(&cx, message("k2", "x")).await.unwrap_err(),
            EmailError::Disabled
        );
        assert_eq!(
            fake.send(&cx, message("k3", "x")).await.unwrap_err(),
            EmailError::Rejected {
                code: codes::SMTP_REJECTED
            }
        );
        assert_eq!(
            fake.send(&cx, message("k3", "x")).await.unwrap_err(),
            EmailError::Rejected {
                code: codes::SMTP_REJECTED
            }
        );
    }

    #[tokio::test]
    async fn an_agent_is_forbidden_and_other_calls_are_unsupported() {
        let fx = Fx::new().await;
        let fake = FakeSender::new();
        let err = fake
            .send(
                &fx.agent_ctx(1, "TH-1", &["tasks:read"]),
                message("k1", "one"),
            )
            .await
            .unwrap_err();
        assert_eq!(err, EmailError::Forbidden);
        assert!(fake.calls().is_empty());
        let cx = fx.ctx(1);
        assert!(matches!(
            fake.enqueue(&cx, message("k1", "one")).await,
            Err(EmailError::Unavailable(_))
        ));
        assert_eq!(
            fake.get(&cx, wrapt_mail_api::EmailId::new())
                .await
                .unwrap_err(),
            EmailError::NotFound
        );
        assert_eq!(fake.attempt_budget(), std::time::Duration::from_secs(1));
    }
}

// ---------------------------------------------------------------- opt-in routing (OS3f)

#[test]
fn push_enabled_adds_push_unless_an_explicit_choice_says_otherwise() {
    let defaults = [InApp];
    let none = prefs(&[]);
    assert_eq!(
        resolve_channels_with_push(&defaults, &none, &none, false),
        [InApp]
    );
    assert_eq!(
        resolve_channels_with_push(&defaults, &none, &none, true),
        [InApp, Push]
    );
    // an explicit per-type or per-class "off" is kept
    let off = prefs(&[(Push, false)]);
    assert_eq!(
        resolve_channels_with_push(&defaults, &none, &off, true),
        [InApp]
    );
    assert_eq!(
        resolve_channels_with_push(&defaults, &off, &none, true),
        [InApp]
    );
    // an explicit "on" with push off globally is kept too
    let on = prefs(&[(Push, true)]);
    assert_eq!(
        resolve_channels_with_push(&defaults, &none, &on, false),
        [InApp, Push]
    );
    // the type's explicit choice wins over the class's
    assert_eq!(
        resolve_channels_with_push(&defaults, &off, &on, true),
        [InApp, Push]
    );
    // the order stays the declaration order
    assert_eq!(
        resolve_channels_with_push(&[InApp, EmailDigest], &none, &none, true),
        [InApp, EmailDigest, Push]
    );
}

#[tokio::test]
async fn enabling_push_routes_every_type_with_in_app_to_push_and_keeps_overrides() {
    let fx = Fx::comments().await;
    let before = effective_channels(&fx.deps, user(2), "tasks.assigned")
        .await
        .unwrap();
    assert_eq!(before, [InApp]);
    set_push_enabled(&fx.deps, user(2), true).await.unwrap();
    assert_eq!(
        effective_channels(&fx.deps, user(2), "tasks.assigned")
            .await
            .unwrap(),
        [InApp, Push]
    );
    // An explicit per-type override off is preserved.
    set_pref(&fx, 2, "tasks.assigned", "push", false).await;
    assert_eq!(
        effective_channels(&fx.deps, user(2), "tasks.assigned")
            .await
            .unwrap(),
        [InApp]
    );
    // Another person is untouched, and disabling again clears only the switch.
    assert_eq!(
        effective_channels(&fx.deps, user(3), "comments.mention")
            .await
            .unwrap(),
        [InApp, EmailImmediate, EmailDigest]
    );
    set_pref(&fx, 2, "comments.mention", "email_immediate", false).await;
    set_push_enabled(&fx.deps, user(2), false).await.unwrap();
    assert_eq!(
        effective_channels(&fx.deps, user(2), "comments.mention")
            .await
            .unwrap(),
        [InApp, EmailDigest]
    );
}

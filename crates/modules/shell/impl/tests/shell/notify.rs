//! `shell.notify` (plan D9): a kind-only `user:me` notice per item event, sent before the
//! handler returns.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use wrapt_db::Db;
use wrapt_shell::{PublishFailed, Publisher};
use wrapt_shell_api::NewComment;

use support::{ASSIGNED, Fx, draft, user};
use wrapt_realtime::broadcast::{
    BroadcastMessage, Broadcaster, PgBroadcaster, PgBroadcasterConfig, Received,
};
use wrapt_shell::inbox_service;

#[tokio::test]
async fn each_item_event_sends_one_kind_only_notice_to_the_recipient() {
    let fx = Fx::new().await;
    let (b, task) = PgBroadcaster::spawn(
        &fx.deps.db,
        PgBroadcasterConfig {
            listener_application_name: "shell-notify-test".to_owned(),
            ..PgBroadcasterConfig::default()
        },
        std::future::pending(),
    );
    let mut rx = b.subscribe();
    tokio::time::sleep(Duration::from_millis(500)).await;
    let svc = inbox_service(fx.deps.clone());
    let out = svc
        .raise(&fx.ctx(1), draft(ASSIGNED, &[user(2)], None, "hello"))
        .await
        .unwrap();
    assert_eq!(out.raised.len(), 1);
    let report = fx.drain().await;
    assert_eq!(report.handled["shell.notify"], 1);
    let got = loop {
        let r = tokio::time::timeout(Duration::from_secs(10), rx.recv())
            .await
            .unwrap()
            .unwrap();
        if !matches!(r, Received::Discontinuity) {
            break r;
        }
    };
    match got {
        Received::Message(m) => match &*m {
            BroadcastMessage::User {
                user_id,
                kind,
                reference,
                id,
                acl,
                ..
            } => {
                assert_eq!(*user_id, user(2));
                assert_eq!(kind, "inbox.item.created");
                assert!(reference.is_none() && id.is_none() && acl.is_none());
            }
            other => panic!("{other:?}"),
        },
        Received::Discontinuity => panic!("discontinuity"),
    }
    drop(task);
}

/// A publisher that fails its first `fail` calls, then records what it is given.
struct Flaky {
    fail: AtomicUsize,
    calls: AtomicUsize,
    sent: Mutex<Vec<BroadcastMessage>>,
}

impl Flaky {
    fn new(fail: usize) -> Arc<Self> {
        Arc::new(Self {
            fail: AtomicUsize::new(fail),
            calls: AtomicUsize::new(0),
            sent: Mutex::new(Vec::new()),
        })
    }
}

#[async_trait]
impl Publisher for Flaky {
    async fn publish(&self, _db: &Db, messages: &[BroadcastMessage]) -> Result<(), PublishFailed> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let left = self.fail.load(Ordering::SeqCst);
        if left > 0 {
            self.fail.store(left - 1, Ordering::SeqCst);
            return Err(PublishFailed("the database is away".to_owned()));
        }
        self.sent.lock().unwrap().extend_from_slice(messages);
        Ok(())
    }
}

fn new_comment(subject: &support::Entity, body: &str) -> NewComment {
    NewComment {
        subject: subject.reference.clone(),
        parent_id: None,
        body_md: body.to_owned(),
        anchor: None,
    }
}

#[tokio::test]
async fn a_failing_publisher_makes_the_handler_retry_until_the_notice_is_sent() {
    let flaky = Flaky::new(1);
    let fx = Fx::comments_publishing(flaky.clone()).await;
    let t = fx.entity("T-1").await;
    let svc = fx.comments_svc();
    let c = svc
        .create(&fx.ctx(1), new_comment(&t, "hello"))
        .await
        .unwrap();
    let report = fx.drain().await;
    // the first attempt failed, the retry sent the notice, the event counts once
    assert_eq!(flaky.calls.load(Ordering::SeqCst), 2);
    assert_eq!(report.handled["shell.notify"], 1);
    assert_eq!(report.parked["shell.notify"], 0);
    assert!(report.blocked.is_empty(), "{report:?}");
    let sent = flaky.sent.lock().unwrap().clone();
    assert_eq!(sent.len(), 1, "{sent:?}");
    match &sent[0] {
        BroadcastMessage::Activity {
            id,
            reference,
            kind,
            notable,
            subject_id,
            ..
        } => {
            assert_eq!(id, &c.id.to_string());
            assert_eq!(reference, "tx:T-1");
            assert_eq!(kind, "comments.comment.created");
            assert!(!notable);
            assert_eq!(*subject_id, t.id);
        }
        other => panic!("{other:?}"),
    }
    // the cursor moved past the event: a drain sends nothing more
    fx.drain().await;
    assert_eq!(flaky.sent.lock().unwrap().len(), 1);
    // a replay handles the event again and sends the notice again (at least once)
    fx.replay("shell.notify").await;
    assert_eq!(flaky.sent.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn comment_events_publish_their_kind_for_the_activity_topic_of_the_subject() {
    let fx = Fx::comments().await;
    let (b, task) = PgBroadcaster::spawn(
        &fx.deps.db,
        PgBroadcasterConfig {
            listener_application_name: "shell-notify-comments-test".to_owned(),
            ..PgBroadcasterConfig::default()
        },
        std::future::pending(),
    );
    let mut rx = b.subscribe();
    tokio::time::sleep(Duration::from_millis(500)).await;
    let t = fx
        .restricted_entity("T-2", &[support::user(1), support::user(2)])
        .await;
    let svc = fx.comments_svc();
    let c = svc
        .create(&fx.ctx(1), new_comment(&t, "one"))
        .await
        .unwrap();
    svc.edit(&fx.ctx(1), c.id, "two".into(), None)
        .await
        .unwrap();
    svc.delete(&fx.ctx(1), c.id).await.unwrap();
    let report = fx.drain().await;
    assert_eq!(report.handled["shell.notify"], 3);
    let mut kinds = Vec::new();
    while kinds.len() < 3 {
        let r = tokio::time::timeout(Duration::from_secs(10), rx.recv())
            .await
            .unwrap()
            .unwrap();
        let Received::Message(m) = r else { continue };
        let BroadcastMessage::Activity {
            id,
            reference,
            kind,
            acl,
            subject_id,
            notable,
            ..
        } = &*m
        else {
            continue;
        };
        // routing and authorization name the commented entity, with its own ACL
        assert_eq!(id, &c.id.to_string());
        assert_eq!(reference, "tx:T-2");
        assert_eq!(*subject_id, t.id);
        assert!(!notable);
        assert_eq!(acl.visibility, wrapt_events::Visibility::Restricted);
        assert_eq!(acl.principals.len(), 2);
        kinds.push(kind.clone());
    }
    assert_eq!(
        kinds,
        [
            "comments.comment.created",
            "comments.comment.edited",
            "comments.comment.deleted"
        ]
    );
    drop(task);
}

#[tokio::test]
async fn closing_and_reopening_a_thread_publish_their_kinds_for_the_activity_topic() {
    let fx = Fx::comments().await;
    let (b, task) = PgBroadcaster::spawn(
        &fx.deps.db,
        PgBroadcasterConfig {
            listener_application_name: "shell-notify-resolve-test".to_owned(),
            ..PgBroadcasterConfig::default()
        },
        std::future::pending(),
    );
    let mut rx = b.subscribe();
    tokio::time::sleep(Duration::from_millis(500)).await;
    let t = fx
        .restricted_entity("T-3", &[support::user(1), support::user(2)])
        .await;
    let svc = fx.comments_svc();
    let c = svc
        .create(&fx.ctx(1), new_comment(&t, "one"))
        .await
        .unwrap();
    svc.resolve(&fx.ctx(2), c.id, true).await.unwrap();
    svc.resolve(&fx.ctx(2), c.id, false).await.unwrap();
    let report = fx.drain().await;
    assert_eq!(report.handled["shell.notify"], 3);
    let mut kinds = Vec::new();
    while kinds.len() < 3 {
        let r = tokio::time::timeout(Duration::from_secs(10), rx.recv())
            .await
            .unwrap()
            .unwrap();
        let Received::Message(m) = r else { continue };
        let BroadcastMessage::Activity {
            id,
            reference,
            kind,
            acl,
            subject_id,
            ..
        } = &*m
        else {
            continue;
        };
        // the thread's root, on the commented entity with its own ACL
        assert_eq!(id, &c.id.to_string());
        assert_eq!(reference, "tx:T-3");
        assert_eq!(*subject_id, t.id);
        assert_eq!(acl.visibility, wrapt_events::Visibility::Restricted);
        kinds.push(kind.clone());
    }
    assert_eq!(
        kinds,
        [
            "comments.comment.created",
            "comments.comment.closed",
            "comments.comment.reopened"
        ]
    );
    drop(task);
}

//! `InboxService::raise` and `resolve` (plan D5, D6, D7): draft validation, recipients, the read
//! rule at creation, dedupe, and the creation events.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use support::{APPROVAL, ASSIGNED, Fx, GUEST, OVERDUE, SUGGESTED, SUSPENDED, draft, user};
use wrapt_core::principal::DataClass;
use wrapt_events::Visibility;
use wrapt_shell::inbox_service;
use wrapt_shell_api::{InboxEvent, RaiseKind, ShellError};

#[tokio::test]
async fn an_unknown_type_is_refused() {
    let fx = Fx::new().await;
    let svc = inbox_service(fx.deps.clone());
    let err = svc
        .raise(&fx.ctx(1), draft("tasks.nope", &[user(2)], None, "x"))
        .await
        .unwrap_err();
    assert_eq!(err, ShellError::UnknownType("tasks.nope".to_owned()));
    assert_eq!(fx.item_count().await, 0);
}

#[tokio::test]
async fn a_bad_draft_is_refused_and_creates_nothing() {
    let fx = Fx::new().await;
    let svc = inbox_service(fx.deps.clone());
    let mut long = draft(SUGGESTED, &[user(2)], None, "x");
    long.body_md = "a".repeat(2049);
    let mut test = draft(SUGGESTED, &[user(2)], None, "x");
    test.test = true;
    for (what, d) in [
        ("a body over 2 KB", long),
        ("a test draft", test),
        ("an empty title", draft(SUGGESTED, &[user(2)], None, "")),
        (
            "a title over 300 characters",
            draft(SUGGESTED, &[user(2)], None, &"t".repeat(301)),
        ),
        ("no recipient", draft(SUGGESTED, &[], None, "x")),
    ] {
        let err = svc.raise(&fx.ctx(1), d).await.unwrap_err();
        assert!(matches!(err, ShellError::Invalid(_)), "{what}: {err:?}");
    }
    // a body of exactly 2 KB is fine
    let mut exact = draft(SUGGESTED, &[user(2)], None, "x");
    exact.body_md = "a".repeat(2048);
    svc.raise(&fx.ctx(1), exact).await.unwrap();
    assert_eq!(fx.item_count().await, 1);
}

#[tokio::test]
async fn items_go_to_each_recipient_once() {
    let fx = Fx::new().await;
    let svc = inbox_service(fx.deps.clone());
    let subject = fx.entity("plan").await;
    let out = svc
        .raise(
            &fx.ctx(1),
            draft(
                SUGGESTED,
                &[user(2), user(3), user(2)],
                Some(&subject),
                "Review the plan",
            ),
        )
        .await
        .unwrap();
    assert_eq!(out.raised.len(), 2);
    assert!(out.dropped.is_empty());
    assert!(out.raised.iter().all(|r| r.kind == RaiseKind::Created));
    for n in [2, 3] {
        let items = fx.items_of(n).await;
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].title, "Review the plan");
        assert_eq!(items[0].subject_ref.as_deref(), Some("tx:plan"));
        assert_eq!(items[0].state, "open");
    }
}

#[tokio::test]
async fn a_recipient_who_cannot_read_the_subject_is_dropped() {
    let fx = Fx::new().await;
    let svc = inbox_service(fx.deps.clone());
    // restricted to users 2 and 3
    let secret = fx.restricted_entity("secret", &[user(2), user(3)]).await;
    let out = svc
        .raise(
            &fx.ctx(1),
            draft(
                SUGGESTED,
                &[user(2), user(4), user(GUEST)],
                Some(&secret),
                "x",
            ),
        )
        .await
        .unwrap_err();
    // the caller (user 1) cannot read it either: the draft is refused, nothing is created
    assert!(matches!(out, ShellError::Invalid(_)), "{out:?}");
    assert_eq!(fx.item_count().await, 0);

    // raised by the system, the recipients are filtered one by one
    let out = svc
        .raise(
            &fx.system_ctx(),
            draft(
                SUGGESTED,
                &[user(2), user(4), user(GUEST)],
                Some(&secret),
                "x",
            ),
        )
        .await
        .unwrap();
    assert_eq!(out.raised.len(), 1);
    assert_eq!(out.raised[0].recipient_id, user(2));
    assert_eq!(out.dropped.len(), 2);
    assert_eq!(fx.items_of(4).await.len(), 0);
    assert_eq!(fx.items_of(GUEST).await.len(), 0);
}

#[tokio::test]
async fn a_guest_in_the_acl_receives_and_a_guest_outside_an_org_entity_does_not() {
    let fx = Fx::new().await;
    let svc = inbox_service(fx.deps.clone());
    let named = fx
        .entity_in(
            "named",
            "tasks",
            Visibility::Restricted,
            &[user(GUEST)],
            None,
        )
        .await;
    let org = fx.entity("org").await;
    let a = svc
        .raise(
            &fx.system_ctx(),
            draft(SUGGESTED, &[user(GUEST)], Some(&named), "named"),
        )
        .await
        .unwrap();
    let b = svc
        .raise(
            &fx.system_ctx(),
            draft(SUGGESTED, &[user(GUEST)], Some(&org), "org"),
        )
        .await
        .unwrap();
    assert_eq!(a.raised.len(), 1);
    assert!(b.raised.is_empty() && b.dropped == vec![user(GUEST)]);
}

#[tokio::test]
async fn a_recipient_needs_the_data_class_of_the_subject() {
    let fx = Fx::new().await;
    let svc = inbox_service(fx.deps.clone());
    let revenue = fx
        .entity_in(
            "mrr",
            "revenue",
            Visibility::Org,
            &[],
            Some(DataClass::Revenue),
        )
        .await;
    fx.grant(3, DataClass::Revenue).await;
    let out = svc
        .raise(
            &fx.system_ctx(),
            draft(SUGGESTED, &[user(2), user(3)], Some(&revenue), "MRR moved"),
        )
        .await
        .unwrap();
    assert_eq!(out.raised.len(), 1);
    assert_eq!(out.raised[0].recipient_id, user(3));
    assert_eq!(out.dropped, vec![user(2)]);
}

#[tokio::test]
async fn an_inactive_or_unknown_recipient_is_dropped() {
    let fx = Fx::new().await;
    let svc = inbox_service(fx.deps.clone());
    let unknown = wrapt_core::id::UserId::new();
    let out = svc
        .raise(
            &fx.ctx(1),
            draft(
                SUGGESTED,
                &[user(SUSPENDED), unknown, user(2)],
                None,
                "hello",
            ),
        )
        .await
        .unwrap();
    assert_eq!(out.raised.len(), 1);
    assert_eq!(out.dropped.len(), 2);
    assert_eq!(fx.item_count().await, 1);
}

#[tokio::test]
async fn a_subject_that_does_not_exist_or_is_deleted_is_refused() {
    let fx = Fx::new().await;
    let svc = inbox_service(fx.deps.clone());
    let missing = support::Entity {
        id: uuid::Uuid::now_v7(),
        reference: "tx:missing".parse().unwrap(),
    };
    let err = svc
        .raise(
            &fx.ctx(1),
            draft(SUGGESTED, &[user(2)], Some(&missing), "x"),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, ShellError::Invalid(_)), "{err:?}");
    let gone = fx.entity("gone").await;
    fx.delete_entity(&gone).await;
    let err = svc
        .raise(&fx.ctx(1), draft(SUGGESTED, &[user(2)], Some(&gone), "x"))
        .await
        .unwrap_err();
    assert!(matches!(err, ShellError::Invalid(_)), "{err:?}");
    assert_eq!(fx.item_count().await, 0);
}

#[tokio::test]
async fn a_second_draft_with_the_same_dedupe_key_updates_the_open_item() {
    let fx = Fx::new().await;
    let svc = inbox_service(fx.deps.clone());
    let subject = fx.entity("deploy").await;
    let mut first = draft(SUGGESTED, &[user(2)], Some(&subject), "Deploy failed");
    first.dedupe_key = Some("deploy:1".to_owned());
    let mut second = draft(SUGGESTED, &[user(2)], Some(&subject), "Deploy failed twice");
    second.dedupe_key = Some("deploy:1".to_owned());
    second.body_md = "second run".to_owned();
    second.due_at = Some(fx.in_hours(5));
    let a = svc.raise(&fx.ctx(1), first).await.unwrap();
    let b = svc.raise(&fx.ctx(1), second).await.unwrap();
    assert_eq!(a.raised[0].kind, RaiseKind::Created);
    assert_eq!(b.raised[0].kind, RaiseKind::Updated);
    assert_eq!(a.raised[0].item_id, b.raised[0].item_id);
    let items = fx.items_of(2).await;
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].title, "Deploy failed twice");
    assert_eq!(items[0].body_md, "second run");
    // an update emits no creation event
    let created = fx
        .event_types()
        .await
        .iter()
        .filter(|t| *t == "inbox.item.created")
        .count();
    assert_eq!(created, 1);
    // another recipient's item with the same key is a different item
    let mut other = draft(SUGGESTED, &[user(3)], Some(&subject), "Deploy failed");
    other.dedupe_key = Some("deploy:1".to_owned());
    svc.raise(&fx.ctx(1), other).await.unwrap();
    assert_eq!(fx.item_count().await, 2);
}

#[tokio::test]
async fn a_done_item_does_not_absorb_a_new_draft_with_its_key() {
    let fx = Fx::new().await;
    let svc = inbox_service(fx.deps.clone());
    let mut d = draft(SUGGESTED, &[user(2)], None, "again");
    d.dedupe_key = Some("k".to_owned());
    svc.raise(&fx.ctx(1), d.clone()).await.unwrap();
    sqlx::query("UPDATE shell.inbox_item SET state = 'done'")
        .execute(fx.test.admin())
        .await
        .unwrap();
    svc.raise(&fx.ctx(1), d).await.unwrap();
    assert_eq!(fx.item_count().await, 2);
}

#[tokio::test]
async fn creation_emits_an_event_restricted_to_the_recipient() {
    let fx = Fx::new().await;
    let svc = inbox_service(fx.deps.clone());
    let out = svc
        .raise(&fx.ctx(1), draft(ASSIGNED, &[user(2)], None, "Take this"))
        .await
        .unwrap();
    let id = out.raised[0].item_id;
    let row: (String, String, String, serde_json::Value, serde_json::Value) = sqlx::query_as(
        "SELECT type, subject_ref, module, acl, facets FROM events.outbox WHERE type = 'inbox.item.created'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(row.0, "inbox.item.created");
    assert_eq!(row.1, format!("inbox:{id}"));
    assert_eq!(row.2, "inbox");
    assert_eq!(row.3["visibility"], "restricted");
    assert_eq!(
        row.3["principals"],
        serde_json::json!([user(2).to_string()])
    );
    assert_eq!(row.4["type_id"], "tasks.assigned");
    assert_eq!(row.4["class"], "assignment");
}

#[tokio::test]
async fn resolve_resolves_exactly_the_items_with_that_key() {
    let fx = Fx::new().await;
    let svc = inbox_service(fx.deps.clone());
    let subject = fx.entity("host").await;
    let mut a = draft(OVERDUE, &[user(2)], Some(&subject), "disk");
    a.dedupe_key = Some("disk".to_owned());
    let mut b = draft(OVERDUE, &[user(2)], Some(&subject), "memory");
    b.dedupe_key = Some("memory".to_owned());
    let mut c = draft(OVERDUE, &[user(3)], Some(&subject), "disk for 3");
    c.dedupe_key = Some("disk".to_owned());
    for d in [a, b, c] {
        svc.raise(&fx.ctx(1), d).await.unwrap();
    }
    let n = svc.resolve(&fx.ctx(1), OVERDUE, "disk").await.unwrap();
    assert_eq!(n, 2, "both recipients' items with the key");
    let two = fx.items_of(2).await;
    assert_eq!(two[0].state, "resolved");
    assert_eq!(two[0].resolved_reason.as_deref(), Some("resolved"));
    assert_eq!(two[1].state, "open");
    assert_eq!(fx.items_of(3).await[0].state, "resolved");
    assert_eq!(svc.resolve(&fx.ctx(1), OVERDUE, "disk").await.unwrap(), 0);
    let resolved = fx
        .event_types()
        .await
        .iter()
        .filter(|t| *t == "inbox.item.resolved")
        .count();
    assert_eq!(resolved, 2);
    // a type nobody registered is an error
    let err = svc
        .resolve(&fx.ctx(1), "tasks.nope", "k")
        .await
        .unwrap_err();
    assert!(matches!(err, ShellError::UnknownType(_)));
    let _ = APPROVAL;
}

/// Whoever lost the answer asks again under the same name.
#[tokio::test]
async fn a_named_call_does_its_part_once_and_answers_the_same() {
    let fx = Fx::new().await;
    let svc = inbox_service(fx.deps.clone());
    let cx = fx.system_ctx();
    let secret = fx.restricted_entity("secret", &[user(2)]).await;
    let told = || draft(SUGGESTED, &[user(2), user(4)], Some(&secret), "yours");
    let name = uuid::Uuid::now_v7();
    let first = svc.raise_once(&cx, name, told()).await.unwrap();
    assert_eq!((first.raised.len(), &first.dropped), (1, &vec![user(4)]));
    assert_eq!(first.raised[0].kind, RaiseKind::Created);
    assert_eq!(svc.raise_once(&cx, name, told()).await.unwrap(), first);
    assert_eq!(fx.item_count().await, 1);

    let other = svc.raise_once(&cx, uuid::Uuid::now_v7(), told()).await;
    assert_ne!(other.unwrap().raised, first.raised);
    assert_eq!(fx.item_count().await, 2);
}

#[tokio::test]
async fn an_event_does_its_part_once_and_in_the_name_of_who_caused_it() {
    let fx = Fx::new().await;
    let svc = inbox_service(fx.deps.clone());
    let (a, b) = (fx.entity("task-a").await, fx.entity("task-b").await);
    for subject in [&a, &b] {
        let late = draft(OVERDUE, &[user(2)], Some(subject), "late");
        svc.raise(&fx.ctx(1), late).await.unwrap();
    }
    let event = InboxEvent {
        id: uuid::Uuid::now_v7(),
        event_type: "fx_widgets.widget.done".to_owned(),
        occurred_at: fx.in_hours(1),
        actor: wrapt_core::Actor::User { user_id: user(3) },
        subject_ref: a.reference.clone(),
    };
    let cx = fx.ctx(1);
    let told = || draft(ASSIGNED, &[user(2)], Some(&a), "yours");
    let once = || svc.on_event(&cx, event.clone(), vec![told()], vec![OVERDUE.to_owned()]);
    let first = once().await.unwrap();
    assert_eq!(first.raised.len(), 1);
    // What is late after the event is not ended by the event, also when it is read again.
    let mut later = draft(OVERDUE, &[user(2)], Some(&a), "late again");
    later.dedupe_key = Some("again".to_owned());
    svc.raise(&fx.ctx(1), later).await.unwrap();
    let again = once().await.unwrap();
    assert_eq!((again.raised.len(), again.dropped), (0, vec![]));

    let items = fx.items_of(2).await;
    let state = |title: &str, subject: &str| {
        let item = items
            .iter()
            .find(|i| i.title == title && i.subject_ref.as_deref() == Some(subject));
        item.unwrap().state.clone()
    };
    assert_eq!(items.len(), 4);
    assert_eq!(state("late", &a.reference.to_string()), "resolved");
    assert_eq!(state("late again", &a.reference.to_string()), "open");
    assert_eq!(state("late", &b.reference.to_string()), "open");
    let (by, from, ahead): (serde_json::Value, Option<uuid::Uuid>, bool) = sqlx::query_as(
        "SELECT actor, source_event_id, created_at > $1 FROM shell.inbox_item WHERE title = 'yours'",
    )
    .bind(fx.in_hours(0))
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(by["user_id"], user(3).to_string());
    assert_eq!(from, Some(event.id));
    assert!(!ahead, "an event cannot put an item into the future");

    let unknown = svc.on_event(&cx, event, vec![], vec!["tasks.nope".to_owned()]);
    assert!(matches!(unknown.await, Err(ShellError::UnknownType(_))));
}

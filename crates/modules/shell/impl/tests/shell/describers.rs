//! Every registered describer runs against a fixture event; a describer without a test fails.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use support::{
    EV_ASSIGNED, EV_BURSTY, EV_MAILED, EV_OVERDUE, EV_SUGGESTED, EV_WAITING, Fx, Payload, user,
};
use wrapt_core::actor::Actor;
use wrapt_shell_api::EventView;

fn view(event_type: &str, payload: &Payload) -> EventView {
    EventView {
        event_type: event_type.to_owned(),
        schema_version: 1,
        occurred_at: "2026-10-20T13:06:11Z".parse().unwrap(),
        actor: Actor::User { user_id: user(1) },
        subject_ref: "tx:thing".parse().unwrap(),
        subject_id: uuid::Uuid::now_v7(),
        subject_version: None,
        payload: serde_json::to_value(payload).unwrap(),
        facets: None,
    }
}

const EV_MENTIONED: &str = "graph.user.mentioned";
const EV_COMMENTED: &str = "comments.comment.created";

#[tokio::test]
async fn every_describer_of_the_registry_is_exercised() {
    let fx = Fx::comments().await;
    let fixtures = [
        EV_ASSIGNED,
        EV_SUGGESTED,
        EV_OVERDUE,
        EV_WAITING,
        EV_BURSTY,
        EV_MAILED,
    ];
    // the shell's own describers are exercised by the tests below
    let tested: Vec<&str> = fixtures
        .iter()
        .copied()
        .chain([EV_MENTIONED, EV_COMMENTED])
        .collect();
    let registry = &fx.deps.registry;
    let mut registered: Vec<&str> = registry
        .event_types()
        .into_iter()
        .filter(|t| registry.describers_for(t).count() > 0)
        .collect();
    registered.sort_unstable();
    let mut want = tested.clone();
    want.sort_unstable();
    assert_eq!(
        registered, want,
        "a describer without a test here fails this"
    );
    for event_type in fixtures {
        let drafts: Vec<_> = registry
            .describers_for(event_type)
            .flat_map(|d| d.describe(&view(event_type, &Payload::to(&[user(2)], "t"))))
            .collect();
        assert_eq!(drafts.len(), 1, "{event_type}");
        let d = &drafts[0];
        assert!(registry.spec(&d.type_id).is_some(), "{event_type}");
        assert_eq!(d.recipients, vec![user(2)]);
        assert_eq!(d.subject_ref.as_ref().unwrap().to_string(), "tx:thing");
        assert!(!d.test);
    }
}

#[test]
fn a_describer_ignores_a_payload_it_does_not_understand() {
    let ev = EventView {
        payload: serde_json::json!({"nope": 1}),
        ..view(EV_ASSIGNED, &Payload::to(&[], "x"))
    };
    use wrapt_shell_api::InboxDescriber;
    assert!(
        support::PayloadDescriber("tasks.assigned")
            .describe(&ev)
            .is_empty()
    );
}

fn shell_view(event_type: &str, actor: u128, payload: serde_json::Value) -> EventView {
    EventView {
        event_type: event_type.to_owned(),
        schema_version: 1,
        occurred_at: "2026-10-20T13:06:11Z".parse().unwrap(),
        actor: Actor::User {
            user_id: user(actor),
        },
        subject_ref: "T-205".parse().unwrap(),
        subject_id: uuid::Uuid::now_v7(),
        subject_version: None,
        payload,
        facets: None,
    }
}

fn describe(fx: &Fx, ev: &EventView) -> Vec<wrapt_shell_api::InboxDraft> {
    fx.deps
        .registry
        .describers_for(&ev.event_type)
        .flat_map(|d| d.describe(ev))
        .collect()
}

#[tokio::test]
async fn the_mention_describer_turns_a_comment_mention_into_a_mention_item() {
    let fx = Fx::comments().await;
    let comment = uuid::Uuid::now_v7();
    let ev = shell_view(
        EV_MENTIONED,
        1,
        serde_json::json!({"user_id": user(2).to_string(), "field": format!("comment:{comment}")}),
    );
    let drafts = describe(&fx, &ev);
    assert_eq!(drafts.len(), 1);
    let d = &drafts[0];
    assert_eq!(d.type_id, "comments.mention");
    assert_eq!(d.recipients, vec![user(2)]);
    assert_eq!(d.subject_ref.as_ref().unwrap().to_string(), "T-205");
    assert_eq!(
        d.dedupe_key.as_deref(),
        Some(format!("comment:{comment}").as_str())
    );
    assert_eq!(
        d.source_ref.as_deref(),
        Some(format!("comment:{comment}").as_str())
    );
    assert!(!d.test);
    assert!(fx.deps.registry.spec(&d.type_id).is_some());
    // a mention in some other module's field is not the shell's to describe
    let other = shell_view(
        EV_MENTIONED,
        1,
        serde_json::json!({"user_id": user(2).to_string(), "field": "description"}),
    );
    assert!(describe(&fx, &other).is_empty());
    // nobody is told about mentioning themself
    let own = shell_view(
        EV_MENTIONED,
        2,
        serde_json::json!({"user_id": user(2).to_string(), "field": format!("comment:{comment}")}),
    );
    assert!(describe(&fx, &own).is_empty());
    // a payload it does not understand
    let junk = shell_view(EV_MENTIONED, 1, serde_json::json!({"nope": 1}));
    assert!(describe(&fx, &junk).is_empty());
}

#[tokio::test]
async fn the_reply_describer_names_the_recipients_the_event_lists() {
    let fx = Fx::comments().await;
    let (id, root) = (uuid::Uuid::now_v7(), uuid::Uuid::now_v7());
    let payload = |parent: Option<uuid::Uuid>, recipients: &[u128]| {
        serde_json::json!({
            "id": id.to_string(),
            "parent_id": parent.map(|p| p.to_string()),
            "author_user_id": user(1).to_string(),
            "mentioned_user_ids": [],
            "reply_recipient_ids": recipients.iter().map(|n| user(*n).to_string()).collect::<Vec<_>>(),
        })
    };
    let drafts = describe(
        &fx,
        &shell_view(EV_COMMENTED, 1, payload(Some(root), &[2, 3])),
    );
    assert_eq!(drafts.len(), 1);
    let d = &drafts[0];
    assert_eq!(d.type_id, "comments.reply");
    assert_eq!(d.recipients, vec![user(2), user(3)]);
    assert_eq!(d.group_vars["thread"], root.to_string());
    assert_eq!(
        d.dedupe_key.as_deref(),
        Some(format!("comment:{id}").as_str())
    );
    assert!(fx.deps.registry.spec(&d.type_id).is_some());
    // a root comment, or a reply nobody needs to hear of, produces nothing
    assert!(describe(&fx, &shell_view(EV_COMMENTED, 1, payload(None, &[2]))).is_empty());
    assert!(describe(&fx, &shell_view(EV_COMMENTED, 1, payload(Some(root), &[]))).is_empty());
    assert!(describe(&fx, &shell_view(EV_COMMENTED, 1, serde_json::json!({}))).is_empty());
}

#[tokio::test]
async fn the_shell_registers_its_two_types_in_the_mention_class_with_default_channels() {
    use wrapt_shell_api::{Channel, InboxClass, Lifecycle};
    let fx = Fx::comments().await;
    let mention = fx.deps.registry.spec("comments.mention").unwrap();
    assert_eq!(mention.class, InboxClass::Mention);
    assert_eq!(mention.lifecycle, Lifecycle::Event);
    assert_eq!(
        mention.default_channels,
        &[
            Channel::InApp,
            Channel::EmailImmediate,
            Channel::EmailDigest
        ]
    );
    let reply = fx.deps.registry.spec("comments.reply").unwrap();
    assert_eq!(reply.class, InboxClass::Mention);
    assert_eq!(reply.lifecycle, Lifecycle::Event);
    assert_eq!(
        reply.default_channels,
        &[Channel::InApp, Channel::EmailDigest]
    );
    assert!(reply.group_key.is_some());
}

/// PL7-0 Major 4: the events of a module that is not enabled are described by nobody.
#[tokio::test]
async fn describers_of_a_module_that_is_not_enabled_describe_nothing() {
    let fx = Fx::new().await;
    let ev = shell_view(support::EV_ASSIGNED, 1, serde_json::json!({}));
    // No gate installed: the registered describer is returned.
    assert!(fx.deps.registry.describers_for(&ev.event_type).count() > 0);
    fx.deps.registry.set_kind_gate(std::sync::Arc::new(|name| {
        name.split('.').next() != Some("tasks")
    }));
    assert_eq!(fx.deps.registry.describers_for(&ev.event_type).count(), 0);
    assert!(describe(&fx, &ev).is_empty());
}

/// PL7-0 review Major 2: a describer is gated by the module that registered it, not by the
/// namespace of the event, so a shared event type reaches only the enabled owners' describers.
#[test]
fn a_shared_event_type_reaches_only_the_describers_of_enabled_owners() {
    use std::sync::Arc;
    use wrapt_shell::ShellRegistry;
    use wrapt_shell_api::InboxDescriber;

    struct Named;
    impl InboxDescriber for Named {
        fn describe(&self, _ev: &EventView) -> Vec<wrapt_shell_api::InboxDraft> {
            Vec::new()
        }
    }
    fn owners(registry: &ShellRegistry, event_type: &str) -> usize {
        registry.describers_for(event_type).count()
    }

    let registry = ShellRegistry::builder()
        .describer_of("notes", EV_MENTIONED, Arc::new(Named))
        .describer_of("tasks", EV_MENTIONED, Arc::new(Named))
        .describer_of("boards", EV_COMMENTED, Arc::new(Named))
        .describer_of("tasks", EV_COMMENTED, Arc::new(Named))
        .build()
        .unwrap();
    assert_eq!(owners(&registry, EV_MENTIONED), 2, "no gate: all run");
    let off = Arc::new(std::sync::Mutex::new(vec!["notes", "boards"]));
    {
        let off = off.clone();
        registry.set_kind_gate(Arc::new(move |name| {
            let module = name.split('.').next().unwrap_or(name);
            !off.lock().unwrap().contains(&module)
        }));
    }
    assert_eq!(owners(&registry, EV_MENTIONED), 1, "only Tasks' describer");
    assert_eq!(owners(&registry, EV_COMMENTED), 1, "only Tasks' describer");
    off.lock().unwrap().clear();
    off.lock().unwrap().push("tasks");
    assert_eq!(owners(&registry, EV_MENTIONED), 1, "only Notes' describer");
    assert_eq!(owners(&registry, EV_COMMENTED), 1, "only Boards' describer");
}

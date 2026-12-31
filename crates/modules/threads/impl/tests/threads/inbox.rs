//! The Threads Inbox types and pure describers (plan D18, C14): recipients, titles without
//! restricted content, dedupe keys, what resolves each item and the primary action. Fixture events
//! only; delivery and resolution belong to the shell (the app test `threads_inbox` runs both).

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_shell_api::{EventView, InboxClass, InboxDraft, Lifecycle, PrimaryAction, Severity};

use super::support::*;

fn thread_id() -> Uuid {
    Uuid::from_u128(12)
}

fn view_of(kind: &str, subject: &str, payload: Value, owner: Option<u128>) -> EventView {
    EventView {
        event_type: kind.into(),
        schema_version: 1,
        occurred_at: "2026-10-25T12:00:00Z".parse().unwrap(),
        actor: wrapt_core::Actor::User { user_id: user(9) },
        subject_ref: subject.parse().unwrap(),
        subject_id: thread_id(),
        subject_version: None,
        payload,
        facets: owner.map(|o| {
            json!({"owner_id": user(o), "status": "idle"})
                .as_object()
                .unwrap()
                .clone()
        }),
    }
}

fn view(kind: &str, payload: Value) -> EventView {
    view_of(kind, "TH-12", payload, Some(1))
}

fn describe(ev: &EventView) -> Vec<InboxDraft> {
    wrapt_threads::inbox_describers()
        .into_iter()
        .filter(|(kind, _)| *kind == ev.event_type)
        .flat_map(|(_, d)| d.describe(ev))
        .collect()
}

fn one(ev: &EventView) -> InboxDraft {
    let mut drafts = describe(ev);
    assert_eq!(drafts.len(), 1, "{}", ev.event_type);
    drafts.remove(0)
}

fn spec(id: &str) -> wrapt_shell_api::InboxTypeSpec {
    *wrapt_threads::inbox_types()
        .iter()
        .find(|s| s.id == id)
        .unwrap_or_else(|| panic!("{id} is not registered"))
}

const SECRET: &str = "Quarterly revenue by customer";

#[test]
fn the_vocabulary_is_the_eight_types_of_d18() {
    let mut ids: Vec<_> = wrapt_threads::inbox_types().iter().map(|s| s.id).collect();
    ids.sort_unstable();
    assert_eq!(
        ids,
        [
            "threads.approval_requested",
            "threads.bucket_unhealthy",
            "threads.containment",
            "threads.failed",
            "threads.handover_requested",
            "threads.release_unconfirmed",
            "threads.ttl_warning",
            "threads.waiting_for_reply",
        ]
    );
    for s in wrapt_threads::inbox_types() {
        assert!(s.rate_limit_per_hour >= 1);
    }
}

#[test]
fn every_resolve_on_and_describer_event_is_a_registered_threads_event() {
    let catalog = wrapt_events::Events::builder()
        .module(wrapt_threads::module_events())
        .build()
        .unwrap();
    let catalog = catalog.catalog();
    let known: Vec<_> = catalog.iter().map(|e| &*e.event_type).collect();
    for s in wrapt_threads::inbox_types() {
        for event in s.resolve_on {
            assert!(known.contains(event), "{} resolves on {event}", s.id);
        }
    }
    for (kind, _) in wrapt_threads::inbox_describers() {
        assert!(known.contains(&kind), "{kind}");
    }
}

#[test]
fn waiting_for_reply_goes_to_the_owner_and_ends_with_a_message_or_a_status_change() {
    let s = spec("threads.waiting_for_reply");
    assert_eq!(s.class, InboxClass::ActionItem);
    assert_eq!(s.lifecycle, Lifecycle::Condition);
    assert_eq!(
        s.resolve_on,
        ["threads.message.posted", "threads.thread.status_changed"]
    );
    let ev = view(
        "threads.thread.waiting_for_reply",
        json!({"owner_id": user(1), "title": "Fix flaky test", "waiting_minutes": 5}),
    );
    let d = one(&ev);
    assert_eq!(d.type_id, "threads.waiting_for_reply");
    assert_eq!(d.recipients, [user(1)]);
    assert_eq!(
        d.title,
        "TH-12 \"Fix flaky test\" is waiting for your reply"
    );
    assert_eq!(d.subject_ref.as_ref(), Some(&ev.subject_ref));
    assert_eq!(
        d.dedupe_key.as_deref(),
        Some(&*format!("waiting_for_reply:{}", thread_id()))
    );
    assert_eq!(d.primary_action, PrimaryAction::Reply);
    assert!(d.body_md.is_empty());
    assert!(!d.test);
}

#[test]
fn a_restricted_class_thread_gets_a_neutral_title_everywhere() {
    for (kind, payload) in [
        (
            "threads.thread.waiting_for_reply",
            json!({"owner_id": user(1), "title": null, "waiting_minutes": 5}),
        ),
        (
            "threads.thread.ttl_warning",
            json!({"owner_id": user(1), "title": null, "suspended_days": 12,
                   "finishes_at": "2026-11-08T12:00:00Z"}),
        ),
        (
            "threads.thread.failed",
            json!({"failure_class": "boot", "detail": SECRET, "title": null}),
        ),
        (
            "threads.approval.requested",
            json!({"approval_id": Uuid::from_u128(5), "kind": "tool", "tool": "bash", "seq": 4,
                   "generation": 1, "approvers": [user(1)], "title": null}),
        ),
        (
            "threads.thread.handover_requested",
            json!({"handover_id": Uuid::from_u128(6), "from_user": user(1), "to_user": user(2),
                   "title": null}),
        ),
    ] {
        let d = one(&view(kind, payload));
        for forbidden in ["TH-12", SECRET, "Fix flaky"] {
            assert!(!d.title.contains(forbidden), "{kind}: {}", d.title);
            assert!(!d.body_md.contains(forbidden), "{kind}: {}", d.body_md);
        }
        assert!(!d.title.is_empty());
    }
}

#[test]
fn approval_requested_goes_to_the_people_who_can_approve_and_ends_when_it_is_decided() {
    let s = spec("threads.approval_requested");
    assert_eq!(s.lifecycle, Lifecycle::Condition);
    assert_eq!(s.resolve_on, ["threads.approval.resolved"]);
    let approval = Uuid::from_u128(5);
    let ev = view(
        "threads.approval.requested",
        json!({"approval_id": approval, "kind": "tool", "tool": "bash", "seq": 4, "generation": 1,
               "approvers": [user(1), user(2)], "title": "Fix flaky test"}),
    );
    let d = one(&ev);
    assert_eq!(d.recipients, [user(1), user(2)]);
    assert_eq!(d.title, "TH-12 \"Fix flaky test\" needs your approval");
    assert_eq!(
        d.dedupe_key.as_deref(),
        Some(&*format!("approval_requested:{approval}"))
    );
    assert_eq!(d.primary_action, PrimaryAction::Review);
    assert!(!d.title.contains("bash") && !d.body_md.contains("bash"));
    // Without the list (an older event) the owner is told.
    let old = view(
        "threads.approval.requested",
        json!({"approval_id": approval, "kind": "tool", "seq": 4, "generation": 1}),
    );
    assert_eq!(one(&old).recipients, [user(1)]);
}

#[test]
fn failed_goes_to_the_owner_and_ends_on_resume_retry_or_finish() {
    let s = spec("threads.failed");
    assert_eq!((s.class, s.severity), (InboxClass::Alert, Severity::Bad));
    assert_eq!(s.lifecycle, Lifecycle::Condition);
    assert_eq!(
        s.resolve_on,
        [
            "threads.thread.resumed",
            "threads.thread.finished",
            "threads.thread.status_changed"
        ]
    );
    let ev = view(
        "threads.thread.failed",
        json!({"failure_class": "boot", "detail": SECRET, "title": "Fix flaky test"}),
    );
    let d = one(&ev);
    assert_eq!(d.recipients, [user(1)]);
    assert_eq!(d.title, "TH-12 \"Fix flaky test\" failed (boot)");
    assert!(
        !d.title.contains(SECRET) && !d.body_md.contains(SECRET),
        "no failure text"
    );
    assert_eq!(
        d.dedupe_key.as_deref(),
        Some(&*format!("failed:{}", thread_id()))
    );
    assert_eq!(d.primary_action, PrimaryAction::Open);
    // No owner in the event: nobody to tell.
    assert!(
        describe(&view_of(
            "threads.thread.failed",
            "TH-12",
            json!({"failure_class": "boot"}),
            None
        ))
        .is_empty()
    );
}

#[test]
fn handover_requested_goes_to_the_new_owner_and_ends_when_answered() {
    let s = spec("threads.handover_requested");
    assert_eq!(s.lifecycle, Lifecycle::Condition);
    assert_eq!(
        s.resolve_on,
        [
            "threads.thread.handed_over",
            "threads.thread.handover_declined"
        ]
    );
    let handover = Uuid::from_u128(6);
    let d = one(&view(
        "threads.thread.handover_requested",
        json!({"handover_id": handover, "from_user": user(1), "to_user": user(2),
               "title": "Fix flaky test"}),
    ));
    assert_eq!(d.recipients, [user(2)]);
    assert_eq!(
        d.title,
        "TH-12 \"Fix flaky test\": a handover is waiting for you"
    );
    assert_eq!(
        d.dedupe_key.as_deref(),
        Some(&*format!("handover_requested:{handover}"))
    );
    assert_eq!(d.primary_action, PrimaryAction::Review);
}

#[test]
fn ttl_warning_goes_to_the_owner_with_the_deadline_and_ends_on_resume_or_finish() {
    let s = spec("threads.ttl_warning");
    assert_eq!(s.lifecycle, Lifecycle::Condition);
    assert_eq!(
        s.resolve_on,
        [
            "threads.thread.resumed",
            "threads.thread.finished",
            "threads.thread.status_changed"
        ]
    );
    let d = one(&view(
        "threads.thread.ttl_warning",
        json!({"owner_id": user(1), "title": "Fix flaky test", "suspended_days": 12,
               "finishes_at": "2026-11-08T12:00:00Z"}),
    ));
    assert_eq!(d.recipients, [user(1)]);
    assert_eq!(
        d.title,
        "TH-12 \"Fix flaky test\" will be finished in 2 days"
    );
    assert_eq!(d.due_at, Some("2026-11-08T12:00:00Z".parse().unwrap()));
    assert_eq!(
        d.dedupe_key.as_deref(),
        Some(&*format!("ttl_warning:{}", thread_id()))
    );
    assert_eq!(d.primary_action, PrimaryAction::Open);
}

#[test]
fn bucket_unhealthy_goes_to_the_administrators_only_when_a_seat_becomes_unhealthy() {
    let s = spec("threads.bucket_unhealthy");
    assert_eq!((s.class, s.severity), (InboxClass::Alert, Severity::Bad));
    let bucket = Uuid::from_u128(77);
    let payload = |from: &str, to: &str| {
        json!({"bucket_id": bucket, "label": "claude-pool-01", "from": from, "to": to,
               "admins": [user(4), user(5)]})
    };
    let ev = view_of(
        "threads.bucket.status_changed",
        &format!("thread_bucket:{bucket}"),
        payload("ok", "unhealthy"),
        None,
    );
    let d = one(&ev);
    assert_eq!(d.recipients, [user(4), user(5)]);
    assert_eq!(d.title, "Seat claude-pool-01 is unhealthy");
    assert_eq!(
        d.dedupe_key.as_deref(),
        Some(&*format!("bucket_unhealthy:{bucket}"))
    );
    // Buckets are not graph entities: a subject would make the shell drop the recipients.
    assert_eq!(d.subject_ref, None);
    for (from, to) in [("unhealthy", "ok"), ("ok", "cooling"), ("ok", "disabled")] {
        let ev = view_of(
            "threads.bucket.status_changed",
            &format!("thread_bucket:{bucket}"),
            payload(from, to),
            None,
        );
        assert!(describe(&ev).is_empty(), "{from} -> {to}");
    }
}

#[test]
fn containment_alerts_the_administrators_without_naming_a_restricted_thread() {
    let s = spec("threads.containment");
    assert_eq!((s.class, s.severity), (InboxClass::Alert, Severity::Bad));
    let payload = |title: &str| {
        json!({"trigger": "token_replay", "detail": "The agent token was presented from another sandbox",
               "owner_id": user(1), "title": title, "admins": [user(4)]})
    };
    let d = one(&view("threads.thread.contained", payload("Fix flaky test")));
    assert_eq!(d.recipients, [user(4)]);
    assert_eq!(
        d.title,
        "TH-12 \"Fix flaky test\" was contained (token replay)"
    );
    assert_eq!(
        d.subject_ref, None,
        "an administrator without the class must still be told"
    );
    assert_eq!(
        d.dedupe_key.as_deref(),
        Some(&*format!("containment:{}:token_replay", thread_id()))
    );
    // A restricted thread (the emitter blanks the title) has a neutral line.
    let r = one(&view("threads.thread.contained", payload("")));
    assert_eq!(r.title, "A thread was contained (token replay)");
    assert!(!r.body_md.contains("TH-12") && !r.title.contains("TH-12"));
    // The write-rate trigger has its own name.
    let w = one(&view(
        "threads.thread.contained",
        json!({"trigger": "write_rate_limit", "detail": "x", "owner_id": user(1),
               "title": "Fix flaky test", "admins": [user(4)]}),
    ));
    assert!(w.title.ends_with("(write rate limit)"), "{}", w.title);
}

#[test]
fn an_unconfirmed_seat_release_alerts_the_administrators() {
    let s = spec("threads.release_unconfirmed");
    assert_eq!(s.class, InboxClass::Alert);
    let ev = view(
        "threads.thread.suspended",
        json!({"by": null, "reason": "release_unconfirmed", "admins": [user(4)],
               "title": "Fix flaky test"}),
    );
    let d = one(&ev);
    assert_eq!(d.recipients, [user(4)]);
    assert_eq!(
        d.title,
        "TH-12 \"Fix flaky test\": the seat release is unconfirmed"
    );
    assert_eq!(d.subject_ref, None);
    assert_eq!(
        d.dedupe_key.as_deref(),
        Some(&*format!("release_unconfirmed:{}", thread_id()))
    );
    // Every other suspension is not an alert.
    for reason in ["requested", "idle", "stopped", "contained"] {
        let ev = view(
            "threads.thread.suspended",
            json!({"by": null, "reason": reason, "admins": [user(4)]}),
        );
        assert!(describe(&ev).is_empty(), "{reason}");
    }
}

#[test]
fn describers_ignore_malformed_payloads_and_subjects_of_other_prefixes() {
    let events = [
        (
            "threads.thread.waiting_for_reply",
            json!({"owner_id": "nope"}),
        ),
        ("threads.thread.ttl_warning", json!({"title": 7})),
        ("threads.thread.failed", json!({"failure_class": 12})),
        ("threads.approval.requested", json!({"kind": []})),
        ("threads.thread.handover_requested", json!({})),
        ("threads.bucket.status_changed", json!({"to": "unhealthy"})),
        ("threads.thread.contained", json!({"trigger": "bogus"})),
        ("threads.thread.suspended", json!({"reason": 3})),
    ];
    for (kind, payload) in events {
        assert!(describe(&view(kind, payload)).is_empty(), "{kind}");
    }
    // A valid payload about a subject that is not a thread is not ours to describe.
    let ev = view_of(
        "threads.thread.waiting_for_reply",
        "T-12",
        json!({"owner_id": user(1), "title": "x", "waiting_minutes": 5}),
        Some(1),
    );
    assert!(describe(&ev).is_empty());
    assert_eq!(
        wrapt_threads::inbox_describers()
            .iter()
            .map(|(k, _)| *k)
            .collect::<Vec<_>>(),
        [
            "threads.thread.waiting_for_reply",
            "threads.approval.requested",
            "threads.thread.failed",
            "threads.thread.handover_requested",
            "threads.thread.ttl_warning",
            "threads.bucket.status_changed",
            "threads.thread.contained",
            "threads.thread.suspended",
        ]
    );
}

// ---- the emitters feed the describers ------------------------------------------------------

mod emitted {
    use super::*;
    use crate::stream::{batch, ev, live};
    use sqlx::Row;
    use wrapt_threads::seats::ProbeOutcome;
    use wrapt_threads_api::{BucketSharing, MemberRole, RequestHandover};

    async fn payloads(fx: &Fx, kind: &str) -> Vec<Value> {
        fx.events(kind)
            .await
            .iter()
            .map(|e| e.get("payload"))
            .collect()
    }

    #[tokio::test]
    async fn an_approval_request_names_the_people_who_can_decide_it() {
        let fx = Fx::new().await;
        let key = live(&fx).await;
        fx.service
            .add_member(
                &fx.cx(member(1)),
                &key,
                wrapt_threads_api::AddMember {
                    user_id: user(2),
                    role: MemberRole::Collaborator,
                },
            )
            .await
            .unwrap();
        fx.service
            .add_member(
                &fx.cx(member(1)),
                &key,
                wrapt_threads_api::AddMember {
                    user_id: user(5),
                    role: MemberRole::Viewer,
                },
            )
            .await
            .unwrap();
        wrapt_threads::sandbox::ingest(
            &fx.deps,
            "th-1",
            &batch(
                1,
                vec![
                    ev("turn.started", json!({})),
                    ev(
                        "approval.requested",
                        json!({"approval_id": Uuid::now_v7(), "call_id": "c_1", "kind": "tool",
                               "details": {"tool": "bash", "input": {"cmd": SECRET}}}),
                    ),
                ],
            ),
        )
        .await
        .unwrap();
        let p = &payloads(&fx, "threads.approval.requested").await[0];
        let approvers: Vec<String> = serde_json::from_value(p["approvers"].clone()).unwrap();
        assert_eq!(approvers, [user(1).to_string(), user(2).to_string()]);
        assert_eq!(p["title"], "a goal");
        assert!(!p.to_string().contains(SECRET));
    }

    #[tokio::test]
    async fn a_failure_and_a_handover_carry_the_thread_title() {
        let fx = Fx::new().await;
        let key = live(&fx).await;
        fx.service
            .request_handover(&fx.cx(member(1)), &key, RequestHandover { to: user(2) })
            .await
            .unwrap();
        let p = &payloads(&fx, "threads.thread.handover_requested").await[0];
        assert_eq!(p["title"], "a goal");

        let fx = Fx::new().await;
        fx.start("work").await;
        let mut failed = wrapt_threads_api::internal::StateReport {
            epoch: None,
            runner_user: None,
            generation: 1,
            transition: wrapt_threads_api::internal::Transition::Claim,
            attempt: 1,
            state: wrapt_threads_api::SandboxState::Failed,
            machine: None,
            workspace_ref: None,
            snapshot_ref: None,
            dirty: None,
            error: None,
            unsupported: None,
        };
        failed.error = Some(wrapt_threads_api::internal::ReportError {
            class: wrapt_threads_api::internal::ReportErrorClass::Boot,
            retryable: false,
            detail: "the machine did not boot".to_owned(),
        });
        wrapt_threads::sandbox::report_state(&fx.deps, "th-1", &failed)
            .await
            .unwrap();
        let p = &payloads(&fx, "threads.thread.failed").await[0];
        assert_eq!(p["failure_class"], "boot");
        assert_eq!(p["title"], "work");
    }

    #[tokio::test]
    async fn an_unhealthy_seat_names_the_administrators() {
        let fx = Fx::with_pool().await;
        fx.make_admin(4).await;
        fx.make_admin(5).await;
        fx.seat(
            "claude-pool-01",
            BucketSharing::Pooled,
            None,
            2,
            crate::support::pooling::TOKEN_A,
        )
        .await;
        fx.probe.answer(ProbeOutcome::Refused);
        wrapt_threads::pool::health::check_all(&fx.deps)
            .await
            .unwrap();
        let all = payloads(&fx, "threads.bucket.status_changed").await;
        let unhealthy = all.iter().find(|p| p["to"] == "unhealthy").unwrap();
        let mut admins: Vec<String> = serde_json::from_value(unhealthy["admins"].clone()).unwrap();
        admins.sort();
        assert_eq!(admins, [user(4).to_string(), user(5).to_string()]);
        // Other changes name nobody.
        assert!(
            all.iter()
                .filter(|p| p["to"] != "unhealthy")
                .all(|p| p.get("admins").is_none())
        );
    }
}

// ---- condition checks ----------------------------------------------------------------------

mod conditions {
    use super::*;
    use crate::stream::{batch, ev, live};
    use wrapt_shell_api::ConditionItem;
    use wrapt_threads::LateThreads;
    use wrapt_threads_api::RequestHandover;

    fn checks(
        fx: &Fx,
    ) -> Vec<(
        &'static str,
        std::sync::Arc<dyn wrapt_shell_api::ConditionCheck>,
    )> {
        let late = LateThreads::new();
        assert!(late.set(fx.deps.clone()));
        wrapt_threads::condition_checks(late)
    }

    async fn still(fx: &Fx, who: u128, kind: &str, key: &str, dedupe: &str) -> bool {
        let (_, check) = checks(fx)
            .into_iter()
            .find(|(k, _)| *k == kind)
            .unwrap_or_else(|| panic!("{kind} has no condition check"));
        check
            .still_true(
                &fx.cx(member(who)),
                &ConditionItem {
                    type_id: kind.to_owned(),
                    subject_ref: Some(key.parse().unwrap()),
                    source_ref: None,
                    dedupe_key: Some(dedupe.to_owned()),
                },
            )
            .await
    }

    async fn turn(fx: &Fx, kind: &str) {
        wrapt_threads::sandbox::ingest(&fx.deps, "th-1", &batch(1, vec![ev(kind, json!({}))]))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn every_condition_type_has_a_check() {
        let fx = Fx::new().await;
        let mut have: Vec<_> = checks(&fx).iter().map(|(k, _)| *k).collect();
        have.sort_unstable();
        let mut want: Vec<_> = wrapt_threads::inbox_types()
            .iter()
            .filter(|s| s.lifecycle == Lifecycle::Condition)
            .map(|s| s.id)
            .collect();
        want.sort_unstable();
        assert_eq!(have, want);
    }

    #[tokio::test]
    async fn waiting_holds_while_the_thread_awaits_a_reply() {
        let fx = Fx::new().await;
        let key = live(&fx).await;
        turn(&fx, "turn.started").await;
        turn(&fx, "turn.completed").await;
        let kind = "threads.waiting_for_reply";
        assert!(still(&fx, 1, kind, &key, "x").await);
        // Someone who cannot read the thread is not kept waiting for it.
        fx.exec(
            &format!(
                "UPDATE threads.thread SET private = true, visibility = 'restricted', acl_principals = ARRAY['{}']::uuid[] WHERE id = $1",
                user(1)
            ),
            &key,
        )
        .await;
        assert!(!still(&fx, 2, kind, &key, "x").await);
        assert!(still(&fx, 1, kind, &key, "x").await);
        turn(&fx, "turn.started").await;
        assert!(!still(&fx, 1, kind, &key, "x").await);
        assert!(!still(&fx, 1, kind, "TH-99", "x").await);
    }

    #[tokio::test]
    async fn approval_holds_while_that_approval_is_pending() {
        let fx = Fx::new().await;
        let key = live(&fx).await;
        let id = Uuid::now_v7();
        wrapt_threads::sandbox::ingest(
            &fx.deps,
            "th-1",
            &batch(
                1,
                vec![
                    ev("turn.started", json!({})),
                    ev(
                        "approval.requested",
                        json!({"approval_id": id, "call_id": "c_1", "kind": "tool",
                               "details": {"tool": "bash"}}),
                    ),
                ],
            ),
        )
        .await
        .unwrap();
        let kind = "threads.approval_requested";
        let dedupe = format!("approval_requested:{id}");
        assert!(still(&fx, 1, kind, &key, &dedupe).await);
        assert!(
            !still(
                &fx,
                1,
                kind,
                &key,
                &format!("approval_requested:{}", Uuid::now_v7())
            )
            .await
        );
        fx.exec(
            "UPDATE threads.approval SET status = 'resolved' WHERE thread_id = $1",
            &key,
        )
        .await;
        assert!(!still(&fx, 1, kind, &key, &dedupe).await);
    }

    #[tokio::test]
    async fn failed_handover_and_ttl_hold_until_their_condition_ends() {
        let fx = Fx::new().await;
        let key = live(&fx).await;
        // Handover.
        fx.service
            .request_handover(&fx.cx(member(1)), &key, RequestHandover { to: user(2) })
            .await
            .unwrap();
        let handover: Uuid = fx
            .scalar("SELECT id FROM threads.thread_handover WHERE thread_id = (SELECT id FROM threads.thread WHERE number = $1::bigint)", "1")
            .await;
        let kind = "threads.handover_requested";
        let dedupe = format!("handover_requested:{handover}");
        assert!(still(&fx, 2, kind, &key, &dedupe).await);
        fx.service
            .decline_handover(&fx.cx(member(2)), &key)
            .await
            .unwrap();
        assert!(!still(&fx, 2, kind, &key, &dedupe).await);

        // TTL warning: holds while suspended.
        fx.service
            .suspend(&fx.cx(member(1)), &key, None)
            .await
            .unwrap();
        assert!(still(&fx, 1, "threads.ttl_warning", &key, "x").await);
        assert!(!still(&fx, 1, "threads.failed", &key, "x").await);
        fx.service
            .resume(&fx.cx(member(1)), &key, None)
            .await
            .unwrap();
        assert!(!still(&fx, 1, "threads.ttl_warning", &key, "x").await);

        // Failed: holds while the thread is failed.
        fx.exec(
            "UPDATE threads.thread SET status = 'failed', failure_class = 'boot' WHERE id = $1",
            &key,
        )
        .await;
        assert!(still(&fx, 1, "threads.failed", &key, "x").await);
        fx.exec(
            "UPDATE threads.thread SET status = 'queued', failure_class = NULL WHERE id = $1",
            &key,
        )
        .await;
        assert!(!still(&fx, 1, "threads.failed", &key, "x").await);
    }
}

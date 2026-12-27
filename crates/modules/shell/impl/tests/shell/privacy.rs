//! The shell's C15 privacy handler (SV7 G5, plan D3, D5, D6, D11 "shell"): the subject's own
//! tables are deleted or kept by mode, shared text is redacted, held subjects are retained, the
//! shell's retention rules run through `expire`, and only the system may call it.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;

use serde_json::{Value, json};
use support::{Entity, Fx, SUGGESTED, raise_for, user};
use uuid::Uuid;
use wrapt_events::Visibility;
use wrapt_privacy_api::{
    Cutoffs, Enforcement, EraseAction, EraseMode, EraseReport, LegalHolds, PrivacyCtx,
    PrivacyError, PrivacyHandler, SubjectIdentifiers, SubjectKind,
};
use wrapt_shell::{ShellPrivacy, privacy_entry};
use wrapt_shell_api::NewComment;

const NAME: &str = "Rowan Vale";
const EMAIL: &str = "rowan.vale@wrapt.example";
const HANDLE: &str = "@rowan";

fn subject(n: u128) -> SubjectIdentifiers {
    let mut s = SubjectIdentifiers::new(SubjectKind::Staff);
    s.user_ids = vec![user(n).as_uuid()];
    s.emails = vec![EMAIL.to_owned()];
    s.names = vec![NAME.to_owned()];
    s.handles = vec![HANDLE.to_owned()];
    s.normalized()
}

fn handler(fx: &Fx) -> ShellPrivacy {
    ShellPrivacy::new(fx.deps.clone())
}

fn pcx(fx: &Fx, holds: LegalHolds) -> PrivacyCtx {
    PrivacyCtx::system("shell", fx.deps.clock.clone(), holds, None)
}

fn entry_of(report: &EraseReport, store: &str, action: &EraseAction) -> u64 {
    report
        .entries
        .iter()
        .find(|e| e.store == store && &e.action == action)
        .map_or(0, |e| e.count)
}

fn held(reason: &str) -> EraseAction {
    EraseAction::Retained {
        reason: reason.to_owned(),
    }
}

/// One row in every table the subject owns, for user `n`.
async fn own_rows(fx: &Fx, n: u128) {
    let admin = fx.test.admin();
    raise_for(fx, n, SUGGESTED, None, "An assignment").await;
    sqlx::query(
        "INSERT INTO shell.inbox_occurrence (event_id, recipient_id, type_id) VALUES ($1, $2, $3)",
    )
    .bind(Uuid::now_v7())
    .bind(user(n).as_uuid())
    .bind(SUGGESTED)
    .execute(admin)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO shell.saved_view (id, collection, owner_id, name, query) \
         VALUES ($1, 'tasks', $2, 'My open work', '{}')",
    )
    .bind(Uuid::now_v7())
    .bind(user(n).as_uuid())
    .execute(admin)
    .await
    .unwrap();
    sqlx::query("INSERT INTO shell.user_pref (user_id, theme) VALUES ($1, 'dark')")
        .bind(user(n).as_uuid())
        .execute(admin)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO shell.notification_pref (user_id, type_or_class, channel, enabled) \
         VALUES ($1, 'assignment', 'email_immediate', true)",
    )
    .bind(user(n).as_uuid())
    .execute(admin)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO shell.delivery (id, user_id, channel, key, status, created_at, updated_at) \
         VALUES ($1, $2, 'email_immediate', $3, 'pending', now(), now())",
    )
    .bind(Uuid::now_v7())
    .bind(user(n).as_uuid())
    .bind(format!("k:{n}"))
    .execute(admin)
    .await
    .unwrap();
    let key = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO shell.push_vapid_key (id, public_key, private_key, created_at) \
         VALUES ($1, $2, $3, now()) ON CONFLICT DO NOTHING",
    )
    .bind(key)
    .bind(vec![4_u8; 65])
    .bind(vec![9_u8; 32])
    .execute(admin)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO shell.push_subscription (id, user_id, endpoint, p256dh, auth, user_agent, \
         vapid_key_id, created_at) VALUES ($1, $2, $3, $4, $5, 'Firefox on Linux', \
         (SELECT id FROM shell.push_vapid_key ORDER BY created_at LIMIT 1), now())",
    )
    .bind(Uuid::now_v7())
    .bind(user(n).as_uuid())
    .bind(format!("https://push.example/{n}/secret-endpoint"))
    .bind(vec![4_u8; 65])
    .bind(vec![7_u8; 16])
    .execute(admin)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO shell.onboarding_tick (user_id, step_id, ticked_at) VALUES ($1, 'granola', now())",
    )
    .bind(user(n).as_uuid())
    .execute(admin)
    .await
    .unwrap();
    for key in [user(n).to_string(), format!("agent:fx:{}", user(n))] {
        sqlx::query(
            "INSERT INTO shell.tool_request (actor_key, idempotency_key, tool, request_hash, result) \
             VALUES ($1, 'k', 'comments.create', 'h', '{}')",
        )
        .bind(key)
        .execute(admin)
        .await
        .unwrap();
    }
}

const OWN: &[(&str, &str)] = &[
    (
        "shell.inbox_item",
        "SELECT count(*) FROM shell.inbox_item WHERE recipient_id = $1",
    ),
    (
        "shell.inbox_occurrence",
        "SELECT count(*) FROM shell.inbox_occurrence WHERE recipient_id = $1",
    ),
    (
        "shell.saved_view",
        "SELECT count(*) FROM shell.saved_view WHERE owner_id = $1",
    ),
    (
        "shell.user_pref",
        "SELECT count(*) FROM shell.user_pref WHERE user_id = $1",
    ),
    (
        "shell.notification_pref",
        "SELECT count(*) FROM shell.notification_pref WHERE user_id = $1",
    ),
    (
        "shell.delivery",
        "SELECT count(*) FROM shell.delivery WHERE user_id = $1",
    ),
    (
        "shell.tool_request",
        "SELECT count(*) FROM shell.tool_request WHERE right(actor_key, 36) = $1::uuid::text",
    ),
    (
        "shell.onboarding_tick",
        "SELECT count(*) FROM shell.onboarding_tick WHERE user_id = $1",
    ),
    (
        "shell.push_subscription",
        "SELECT count(*) FROM shell.push_subscription WHERE user_id = $1",
    ),
];

async fn own_counts(fx: &Fx, n: u128) -> Vec<i64> {
    let mut out = Vec::new();
    for (_, sql) in OWN {
        out.push(
            sqlx::query_scalar(*sql)
                .bind(user(n).as_uuid())
                .fetch_one(fx.test.admin())
                .await
                .unwrap(),
        );
    }
    out
}

#[tokio::test]
async fn delete_mode_deletes_each_own_table_of_the_subject_only() {
    let fx = Fx::new().await;
    own_rows(&fx, 2).await;
    own_rows(&fx, 3).await;
    let before = own_counts(&fx, 2).await;
    assert!(before.iter().all(|n| *n >= 1), "{before:?}");
    let other = own_counts(&fx, 3).await;

    let report = handler(&fx)
        .erase(
            &pcx(&fx, LegalHolds::empty()),
            &subject(2),
            EraseMode::Delete,
        )
        .await
        .unwrap();

    assert_eq!(own_counts(&fx, 2).await, vec![0; OWN.len()]);
    assert_eq!(own_counts(&fx, 3).await, other, "another user's rows stay");
    for ((store, _), n) in OWN.iter().zip(&before) {
        assert_eq!(
            entry_of(&report, store, &EraseAction::Deleted),
            u64::try_from(*n).unwrap(),
            "{store}"
        );
    }
    // A re-run finds nothing left to do.
    let again = handler(&fx)
        .erase(
            &pcx(&fx, LegalHolds::empty()),
            &subject(2),
            EraseMode::Delete,
        )
        .await
        .unwrap();
    assert_eq!(again.total_changed(), 0, "{again:?}");
}

#[tokio::test]
async fn pseudonymize_mode_keeps_the_own_tables() {
    let fx = Fx::new().await;
    own_rows(&fx, 2).await;
    let before = own_counts(&fx, 2).await;
    let report = handler(&fx)
        .erase(
            &pcx(&fx, LegalHolds::empty()),
            &subject(2),
            EraseMode::Pseudonymize,
        )
        .await
        .unwrap();
    // Push subscriptions are credentials of a device, not records about the person: they go in
    // both modes. Every other own table is kept.
    let push = OWN.len() - 1;
    let mut expected = before.clone();
    expected[push] = 0;
    assert_eq!(own_counts(&fx, 2).await, expected);
    for (store, _) in OWN {
        let want = u64::from(*store == "shell.push_subscription");
        assert_eq!(
            entry_of(&report, store, &EraseAction::Deleted),
            want,
            "{store}"
        );
    }
}

async fn comment(fx: &Fx, on: &Entity, author: u128, body: &str) -> Uuid {
    let made = fx
        .comments_svc()
        .create(
            &fx.ctx(author),
            NewComment {
                subject: on.reference.clone(),
                parent_id: None,
                body_md: body.to_owned(),
                anchor: None,
            },
        )
        .await
        .unwrap();
    made.id.as_uuid()
}

async fn body_of(fx: &Fx, id: Uuid) -> (String, i64, Uuid) {
    sqlx::query_as("SELECT body_md, version, author_user_id FROM shell.comment WHERE id = $1")
        .bind(id)
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn comment_text_is_redacted_and_the_author_is_kept() {
    let fx = Fx::comments().await;
    let on = fx
        .entity_in("C-1", "shell", Visibility::Org, &[], None)
        .await;
    let by_other = comment(
        &fx,
        &on,
        3,
        &format!("Ask {NAME} ({EMAIL}) or {HANDLE} about it"),
    )
    .await;
    let own = comment(&fx, &on, 2, "I wrote this myself").await;
    let clean = comment(&fx, &on, 3, "Nothing personal here").await;
    let (_, v_before, _) = body_of(&fx, by_other).await;
    let events_before = fx.event_types().await;

    let report = handler(&fx)
        .erase(
            &pcx(&fx, LegalHolds::empty()),
            &subject(2),
            EraseMode::Delete,
        )
        .await
        .unwrap();

    let (text, version, author) = body_of(&fx, by_other).await;
    assert_eq!(text, "Ask [erased] ([erased]) or [erased] about it");
    assert_eq!(version, v_before + 1);
    assert_eq!(author, user(3).as_uuid());
    // The subject's own comment keeps its author id (pseudonymous once the user is) and text.
    let (text, _, author) = body_of(&fx, own).await;
    assert_eq!(
        (text.as_str(), author),
        ("I wrote this myself", user(2).as_uuid())
    );
    let (text, v, _) = body_of(&fx, clean).await;
    assert_eq!((text.as_str(), v), ("Nothing personal here", 1));
    assert_eq!(
        entry_of(&report, "shell.comment", &EraseAction::Redacted),
        1
    );
    // Redaction emits no event: an event diff would carry the old text again.
    assert_eq!(fx.event_types().await, events_before);
}

#[tokio::test]
async fn inbox_titles_and_bodies_of_other_recipients_are_redacted() {
    let fx = Fx::new().await;
    let title = raise_for(
        &fx,
        3,
        SUGGESTED,
        None,
        &format!("{NAME} asked for a review"),
    )
    .await;
    sqlx::query("UPDATE shell.inbox_item SET body_md = $2 WHERE id = $1::uuid")
        .bind(&title)
        .bind(format!("Contact {EMAIL}"))
        .execute(fx.test.admin())
        .await
        .unwrap();
    let report = handler(&fx)
        .erase(
            &pcx(&fx, LegalHolds::empty()),
            &subject(2),
            EraseMode::Delete,
        )
        .await
        .unwrap();
    let (t, b): (String, String) =
        sqlx::query_as("SELECT title, body_md FROM shell.inbox_item WHERE id = $1::uuid")
            .bind(&title)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(t, "[erased] asked for a review");
    assert_eq!(b, "Contact [erased]");
    assert_eq!(
        entry_of(&report, "shell.inbox_item", &EraseAction::Redacted),
        1
    );
}

async fn proposal(fx: &Fx, id: Uuid, target: Uuid, number: i64) {
    sqlx::query(
        "INSERT INTO shell.proposal (id, number, kind, class, target_ref, target_id, \
         target_module, payload, rationale_md, source_ref, proposer, created_by, submitted, \
         idempotency_key, state, reviewers, expires_at, visibility, acl_principals) \
         VALUES ($1, $2, 'task.update', 'entity_patch', 'T-1', $3, 'tasks', $4, $5, 'agent:fx', \
         '{}', $6, '{}', $7, 'pending', '{}', now() + interval '1 day', 'org', '{}')",
    )
    .bind(id)
    .bind(number)
    .bind(target)
    .bind(json!({"title": format!("Call {NAME}"), "nested": {"emails": [EMAIL]}, "n": 3}))
    .bind(format!("Because {HANDLE} asked"))
    .bind(user(3).as_uuid())
    .bind(format!("key-{number}"))
    .execute(fx.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO shell.proposal_transition (proposal_id, seq, from_state, to_state, actor, at, note) \
         VALUES ($1, 1, 'pending', 'pending', '{}', now(), $2)",
    )
    .bind(id)
    .bind(format!("Reviewed with {NAME}"))
    .execute(fx.test.admin())
    .await
    .unwrap();
}

async fn proposal_text(fx: &Fx, id: Uuid) -> (Value, String, String, i64) {
    sqlx::query_as(
        "SELECT p.payload, p.rationale_md, t.note, p.version FROM shell.proposal p \
         JOIN shell.proposal_transition t ON t.proposal_id = p.id WHERE p.id = $1",
    )
    .bind(id)
    .fetch_one(fx.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn proposal_payload_rationale_and_transitions_are_redacted() {
    let fx = Fx::new().await;
    let id = Uuid::now_v7();
    proposal(&fx, id, Uuid::now_v7(), 1).await;
    let report = handler(&fx)
        .erase(
            &pcx(&fx, LegalHolds::empty()),
            &subject(2),
            EraseMode::Pseudonymize,
        )
        .await
        .unwrap();
    let (payload, rationale, note, version) = proposal_text(&fx, id).await;
    assert_eq!(
        payload,
        json!({"title": "Call [erased]", "nested": {"emails": ["[erased]"]}, "n": 3})
    );
    assert_eq!(rationale, "Because [erased] asked");
    assert_eq!(note, "Reviewed with [erased]");
    assert_eq!(version, 2);
    assert_eq!(
        entry_of(&report, "shell.proposal", &EraseAction::Redacted),
        1
    );
    assert_eq!(
        entry_of(&report, "shell.proposal_transition", &EraseAction::Redacted),
        1
    );
    let again = handler(&fx)
        .erase(
            &pcx(&fx, LegalHolds::empty()),
            &subject(2),
            EraseMode::Pseudonymize,
        )
        .await
        .unwrap();
    assert_eq!(again.total_changed(), 0, "{again:?}");
}

#[tokio::test]
async fn held_subjects_are_skipped_and_reported_retained() {
    let fx = Fx::comments().await;
    let on = fx
        .entity_in("H-1", "shell", Visibility::Org, &[], None)
        .await;
    let free = fx
        .entity_in("H-2", "shell", Visibility::Org, &[], None)
        .await;
    let held_comment = comment(&fx, &on, 3, &format!("{NAME} knows")).await;
    let free_comment = comment(&fx, &free, 3, &format!("{NAME} knows")).await;
    let held_proposal = Uuid::now_v7();
    let target_held = Uuid::now_v7();
    let free_proposal = Uuid::now_v7();
    proposal(&fx, held_proposal, Uuid::now_v7(), 1).await;
    proposal(&fx, target_held, on.id, 2).await;
    proposal(&fx, free_proposal, Uuid::now_v7(), 3).await;

    let holds = LegalHolds::new([on.id, held_proposal]);
    let report = handler(&fx)
        .erase(&pcx(&fx, holds), &subject(2), EraseMode::Delete)
        .await
        .unwrap();

    assert_eq!(body_of(&fx, held_comment).await.0, format!("{NAME} knows"));
    assert_eq!(body_of(&fx, free_comment).await.0, "[erased] knows");
    for kept in [held_proposal, target_held] {
        assert!(proposal_text(&fx, kept).await.1.contains(HANDLE));
    }
    assert!(!proposal_text(&fx, free_proposal).await.1.contains(HANDLE));
    let reason = held("legal hold");
    assert_eq!(entry_of(&report, "shell.comment", &reason), 1);
    assert_eq!(entry_of(&report, "shell.proposal", &reason), 2);
    assert_eq!(
        entry_of(&report, "shell.comment", &EraseAction::Redacted),
        1
    );
    assert_eq!(
        entry_of(&report, "shell.proposal", &EraseAction::Redacted),
        1
    );
}

#[tokio::test]
async fn find_and_export_return_the_subjects_rows() {
    let fx = Fx::comments().await;
    own_rows(&fx, 2).await;
    let on = fx
        .entity_in(
            "E-1",
            "shell",
            Visibility::Restricted,
            &[user(2), user(3)],
            None,
        )
        .await;
    comment(&fx, &on, 2, "My own words").await;
    comment(&fx, &on, 3, &format!("About {HANDLE}")).await;
    let h = handler(&fx);
    let cx = pcx(&fx, LegalHolds::empty());

    let found = h.find(&cx, &subject(2)).await.unwrap();
    let get = |store: &str, relation: &str| {
        found
            .iter()
            .find(|f| f.store == store && f.relation == relation)
            .map_or(0, |f| f.count)
    };
    assert_eq!(get("shell.inbox_item", "recipient"), 1);
    assert_eq!(get("shell.saved_view", "owner"), 1);
    assert_eq!(get("shell.user_pref", "owner"), 1);
    assert_eq!(get("shell.notification_pref", "owner"), 1);
    assert_eq!(get("shell.delivery", "recipient"), 1);
    assert_eq!(get("shell.onboarding_tick", "owner"), 1);
    assert_eq!(get("shell.push_subscription", "owner"), 1);
    assert_eq!(get("shell.tool_request", "actor"), 2);
    assert_eq!(get("shell.comment", "author"), 1);
    assert_eq!(get("shell.comment", "text"), 1);

    let bundle = h.export(&cx, &subject(2)).await.unwrap();
    assert_eq!(bundle.module, "shell");
    let rows = |store: &str| {
        bundle
            .sections
            .iter()
            .find(|s| s.store == store)
            .map(|s| s.rows.clone())
            .unwrap_or_default()
    };
    assert_eq!(rows("shell.saved_view").len(), 1);
    assert_eq!(rows("shell.user_pref").len(), 1);
    assert_eq!(rows("shell.notification_pref").len(), 1);
    assert_eq!(rows("shell.onboarding_tick").len(), 1);
    assert_eq!(rows("shell.onboarding_tick")[0].data["step_id"], "granola");
    assert_eq!(rows("shell.inbox_item").len(), 1);
    let comments = rows("shell.comment");
    assert_eq!(comments.len(), 1);
    assert_eq!(comments[0].data["body_md"], "My own words");
    // The comment carries its subject's ACL; a personal preference carries none.
    let acl = comments[0].acl.as_ref().unwrap();
    assert!(acl.principals.contains(&user(2).as_uuid()));
    assert_eq!(acl.visibility, wrapt_privacy_api::RowVisibility::Restricted);
    assert!(rows("shell.user_pref")[0].acl.is_none());
    // The subscription export lists the device label and times, never the endpoint or keys.
    let subs = rows("shell.push_subscription");
    assert_eq!(subs.len(), 1);
    assert_eq!(subs[0].data["user_agent"], "Firefox on Linux");
    assert!(subs[0].data.get("endpoint").is_none());
    assert!(subs[0].data.get("p256dh").is_none() && subs[0].data.get("auth").is_none());
    assert!(subs[0].acl.is_none());
    // Never a secret or another person's words.
    let text = serde_json::to_string(&bundle).unwrap();
    assert!(!text.contains("secret-endpoint"));
    assert!(!text.contains("About @rowan"));
}

#[tokio::test]
async fn a_non_system_caller_is_refused() {
    let fx = Fx::new().await;
    let h = handler(&fx);
    let cx = PrivacyCtx {
        ctx: fx.ctx(1),
        holds: LegalHolds::empty(),
        request: None,
    };
    let s = subject(2);
    assert_eq!(h.find(&cx, &s).await.unwrap_err(), PrivacyError::Forbidden);
    assert_eq!(
        h.export(&cx, &s).await.unwrap_err(),
        PrivacyError::Forbidden
    );
    assert_eq!(
        h.erase(&cx, &s, EraseMode::Delete).await.unwrap_err(),
        PrivacyError::Forbidden
    );
    let cutoffs = Cutoffs {
        now: fx.now(),
        before: Default::default(),
        holds: LegalHolds::empty(),
    };
    assert_eq!(
        h.expire(&cx, &cutoffs).await.unwrap_err(),
        PrivacyError::Forbidden
    );
}

#[tokio::test]
async fn the_entry_lists_every_table_and_the_shell_rules_as_sweeper_rules() {
    let fx = Fx::new().await;
    let entry = privacy_entry(Arc::new(handler(&fx)), 90);
    let stores: Vec<&str> = entry
        .categories
        .iter()
        .flat_map(|c| c.stores.iter().copied())
        .chain(entry.not_personal.iter().copied())
        .collect();
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT 'shell.' || tablename FROM pg_tables WHERE schemaname = 'shell' AND tablename NOT LIKE '\\_%' ORDER BY 1",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    for table in &tables {
        assert_eq!(
            stores.iter().filter(|s| **s == table).count(),
            1,
            "{table} is listed exactly once"
        );
    }
    assert!(tables.contains(&"shell.visit".to_owned()), "{tables:?}");
    assert_eq!(tables.len(), 21);
    let keys: Vec<&str> = entry.retention.iter().map(|r| r.key).collect();
    assert_eq!(
        keys,
        [
            "shell.inbox_done",
            "shell.inbox_occurrence",
            "shell.processed_event",
            "shell.delivery",
            "shell.delivery_stale",
            "shell.tool_request",
            "shell.push_subscription",
            "shell.ask",
            "shell.test_proposal",
            "shell.proposal",
            "shell.push_vapid_key",
        ]
    );
    // The retired push keys go by their own job (shell.retention_logs); the rest by the sweeper.
    assert!(
        entry
            .retention
            .iter()
            .filter(|r| r.key != "shell.push_vapid_key")
            .all(|r| matches!(r.enforcement, Enforcement::Sweeper))
    );
}

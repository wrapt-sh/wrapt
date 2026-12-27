//! The comment service (plan D10): reads and writes, replies, edits and deletes, permissions,
//! and the events it emits.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use support::{Entity, Fx, user};
use wrapt_core::Version;
use wrapt_events::Visibility;
use wrapt_shell_api::{CommentId, NewComment, ShellError};

fn new(subject: &Entity, body: &str) -> NewComment {
    NewComment {
        subject: subject.reference.clone(),
        parent_id: None,
        body_md: body.to_owned(),
        anchor: None,
    }
}

fn reply(subject: &Entity, parent: CommentId, body: &str) -> NewComment {
    NewComment {
        parent_id: Some(parent),
        ..new(subject, body)
    }
}

async fn bodies(fx: &Fx, n: u128, subject: &Entity) -> Vec<String> {
    fx.comments_svc()
        .list(&fx.ctx(n), &subject.reference, None, 200)
        .await
        .unwrap()
        .comments
        .into_iter()
        .map(|c| c.body_md)
        .collect()
}

#[tokio::test]
async fn comments_list_oldest_first_with_replies_inline() {
    let fx = Fx::comments().await;
    let t = fx.entity("T-1").await;
    let svc = fx.comments_svc();
    let a = svc.create(&fx.ctx(1), new(&t, "first")).await.unwrap();
    fx.clock.advance(jiff::SignedDuration::from_secs(5));
    let b = svc.create(&fx.ctx(2), new(&t, "second")).await.unwrap();
    fx.clock.advance(jiff::SignedDuration::from_secs(5));
    let r = svc
        .create(&fx.ctx(3), reply(&t, a.id, "a reply"))
        .await
        .unwrap();
    assert_eq!(a.version, Version::INITIAL);
    assert_eq!(a.subject_ref.to_string(), "tx:T-1");
    assert_eq!(a.subject_id, t.id);
    assert_eq!(a.author_user_id, user(1));
    assert!(a.author_via.is_none() && a.edited_at.is_none() && a.deleted_at.is_none());
    assert_eq!(r.parent_id, Some(a.id));
    let page = svc.list(&fx.ctx(4), &t.reference, None, 50).await.unwrap();
    let ids: Vec<_> = page.comments.iter().map(|c| c.id).collect();
    assert_eq!(ids, vec![a.id, b.id, r.id]);
    assert!(page.next.is_none());
}

#[tokio::test]
async fn a_thread_pages_with_a_keyset_cursor() {
    let fx = Fx::comments().await;
    let t = fx.entity("T-2").await;
    let svc = fx.comments_svc();
    let mut want = Vec::new();
    for i in 0..5 {
        fx.clock.advance(jiff::SignedDuration::from_secs(1));
        want.push(
            svc.create(&fx.ctx(1), new(&t, &format!("c{i}")))
                .await
                .unwrap()
                .id,
        );
    }
    // same timestamp, tie broken by id
    let tie = svc.create(&fx.ctx(1), new(&t, "tie1")).await.unwrap();
    let tie2 = svc.create(&fx.ctx(1), new(&t, "tie2")).await.unwrap();
    want.extend([tie.id, tie2.id]);
    let mut got = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..10 {
        let page = svc
            .list(&fx.ctx(2), &t.reference, cursor.as_deref(), 3)
            .await
            .unwrap();
        got.extend(page.comments.iter().map(|c| c.id));
        match page.next {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    assert_eq!(got, want);
    let bad = svc
        .list(&fx.ctx(2), &t.reference, Some("not-a-cursor"), 3)
        .await;
    assert!(matches!(bad, Err(ShellError::Invalid(_))), "{bad:?}");
}

#[tokio::test]
async fn a_reply_to_a_reply_attaches_to_the_root() {
    let fx = Fx::comments().await;
    let t = fx.entity("T-3").await;
    let svc = fx.comments_svc();
    let root = svc.create(&fx.ctx(1), new(&t, "root")).await.unwrap();
    let r1 = svc
        .create(&fx.ctx(2), reply(&t, root.id, "r1"))
        .await
        .unwrap();
    let r2 = svc
        .create(&fx.ctx(3), reply(&t, r1.id, "r2 to r1"))
        .await
        .unwrap();
    assert_eq!(r1.parent_id, Some(root.id));
    assert_eq!(r2.parent_id, Some(root.id));
}

#[tokio::test]
async fn a_parent_must_exist_and_belong_to_the_same_subject() {
    let fx = Fx::comments().await;
    let a = fx.entity("T-4").await;
    let b = fx.entity("T-5").await;
    let svc = fx.comments_svc();
    let on_a = svc.create(&fx.ctx(1), new(&a, "on a")).await.unwrap();
    let other = svc
        .create(&fx.ctx(1), reply(&b, on_a.id, "wrong subject"))
        .await;
    assert!(matches!(other, Err(ShellError::Invalid(_))), "{other:?}");
    let unknown = svc
        .create(
            &fx.ctx(1),
            reply(&b, CommentId::from_uuid(uuid::Uuid::now_v7()), "nobody"),
        )
        .await;
    assert!(
        matches!(unknown, Err(ShellError::Invalid(_))),
        "{unknown:?}"
    );
    assert_eq!(fx.comment_rows().await, 1);
}

#[tokio::test]
async fn the_body_is_checked() {
    let fx = Fx::comments().await;
    let t = fx.entity("T-6").await;
    let svc = fx.comments_svc();
    for body in ["", "   \n\t "] {
        let e = svc.create(&fx.ctx(1), new(&t, body)).await;
        assert!(matches!(e, Err(ShellError::Invalid(_))), "{e:?}");
    }
    let big = "x".repeat(65_537);
    let e = svc.create(&fx.ctx(1), new(&t, &big)).await;
    assert!(matches!(e, Err(ShellError::Invalid(_))), "{e:?}");
    let ok = "x".repeat(65_536);
    svc.create(&fx.ctx(1), new(&t, &ok)).await.unwrap();
    let c = svc.create(&fx.ctx(1), new(&t, "fine")).await.unwrap();
    let e = svc.edit(&fx.ctx(1), c.id, " ".to_owned(), None).await;
    assert!(matches!(e, Err(ShellError::Invalid(_))), "{e:?}");
}

#[tokio::test]
async fn an_unknown_or_unreadable_subject_is_not_found() {
    let fx = Fx::comments().await;
    let svc = fx.comments_svc();
    let restricted = fx.restricted_entity("T-7", &[user(1)]).await;
    let ghost: wrapt_core::refs::Ref = "tx:nothing".parse().unwrap();
    for n in [2, 9] {
        let l = svc.list(&fx.ctx(n), &restricted.reference, None, 10).await;
        assert!(matches!(l, Err(ShellError::NotFound)), "{n}: {l:?}");
        let c = svc.create(&fx.ctx(n), new(&restricted, "hi")).await;
        assert!(matches!(c, Err(ShellError::NotFound)), "{n}: {c:?}");
    }
    let l = svc.list(&fx.ctx(1), &ghost, None, 10).await;
    assert!(matches!(l, Err(ShellError::NotFound)), "{l:?}");
    let c = svc
        .create(
            &fx.ctx(1),
            NewComment {
                subject: ghost,
                parent_id: None,
                body_md: "x".into(),
                anchor: None,
            },
        )
        .await;
    assert!(matches!(c, Err(ShellError::NotFound)), "{c:?}");
    // the member in the ACL can; so can a guest in the ACL
    let guest = fx.restricted_entity("T-8", &[user(9)]).await;
    svc.create(&fx.ctx(9), new(&guest, "from the guest"))
        .await
        .unwrap();
    // an org entity is not visible to a guest outside its ACL
    let org = fx.entity("T-9").await;
    let e = svc.create(&fx.ctx(9), new(&org, "hi")).await;
    assert!(matches!(e, Err(ShellError::NotFound)), "{e:?}");
}

#[tokio::test]
async fn comments_vanish_with_the_subjects_readability() {
    let fx = Fx::comments().await;
    let t = fx.entity("T-10").await;
    let svc = fx.comments_svc();
    svc.create(&fx.ctx(1), new(&t, "while open")).await.unwrap();
    assert_eq!(bodies(&fx, 2, &t).await, ["while open"]);
    fx.restrict(&t, &[user(1)]).await;
    let e = svc.list(&fx.ctx(2), &t.reference, None, 10).await;
    assert!(matches!(e, Err(ShellError::NotFound)), "{e:?}");
    assert_eq!(bodies(&fx, 1, &t).await, ["while open"]);
}

#[tokio::test]
async fn data_class_gates_comments() {
    let fx = Fx::comments().await;
    let t = fx
        .entity_in(
            "T-11",
            "tasks",
            Visibility::Org,
            &[],
            Some(wrapt_core::principal::DataClass::Revenue),
        )
        .await;
    let svc = fx.comments_svc();
    let e = svc.create(&fx.ctx(2), new(&t, "no class")).await;
    assert!(matches!(e, Err(ShellError::NotFound)), "{e:?}");
    fx.grant(2, wrapt_core::principal::DataClass::Revenue).await;
    let with_class = support::with_classes(
        support::principal(2),
        &[wrapt_core::principal::DataClass::Revenue],
    );
    svc.create(
        &support::ctx_of(with_class, &fx.clock),
        new(&t, "with the class"),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn comment_events_on_a_two_class_entity_carry_both_classes() {
    #[allow(non_upper_case_globals)]
    const CrmPii: wrapt_core::principal::DataClass = wrapt_core::principal::DataClass::CrmPii;
    #[allow(non_upper_case_globals)]
    const Revenue: wrapt_core::principal::DataClass = wrapt_core::principal::DataClass::Revenue;
    let fx = Fx::comments().await;
    let t = fx.entity("T-11b").await;
    fx.set_classes(&t, &[Revenue, CrmPii]).await;
    for class in [Revenue, CrmPii] {
        fx.grant(2, class).await;
    }
    let both = support::with_classes(support::principal(2), &[Revenue, CrmPii]);
    let svc = fx.comments_svc();
    let c = svc
        .create(
            &support::ctx_of(both.clone(), &fx.clock),
            new(&t, "numbers"),
        )
        .await
        .unwrap();
    svc.edit(
        &support::ctx_of(both, &fx.clock),
        c.id,
        "more numbers".into(),
        None,
    )
    .await
    .unwrap();
    let rows: Vec<serde_json::Value> =
        sqlx::query_scalar("SELECT acl FROM events.outbox WHERE type LIKE 'comments.%'")
            .fetch_all(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(rows.len(), 2);
    for acl in rows {
        assert_eq!(acl["data_class"], "revenue", "{acl}");
        assert_eq!(
            acl["data_classes"],
            serde_json::json!(["revenue", "crm.pii"]),
            "{acl}"
        );
    }
}

#[tokio::test]
async fn token_scopes_decide_who_may_comment() {
    let fx = Fx::comments().await;
    let t = fx.entity("T-12").await;
    let svc = fx.comments_svc();
    // comments:write + read of the subject's module: allowed
    let c = svc
        .create(
            &fx.token_ctx(1, &["comments:write", "tasks:read"]),
            new(&t, "ok"),
        )
        .await
        .unwrap();
    // read-only on comments: reads, cannot write
    let ro = fx.token_ctx(1, &["comments:read", "tasks:read"]);
    assert_eq!(
        svc.list(&ro, &t.reference, None, 10)
            .await
            .unwrap()
            .comments
            .len(),
        1
    );
    let e = svc.create(&ro, new(&t, "no")).await;
    assert!(matches!(e, Err(ShellError::Forbidden)), "{e:?}");
    let e = svc.edit(&ro, c.id, "no".into(), None).await;
    assert!(matches!(e, Err(ShellError::Forbidden)), "{e:?}");
    let e = svc.delete(&ro, c.id).await;
    assert!(matches!(e, Err(ShellError::Forbidden)), "{e:?}");
    // without tasks:read the subject does not exist for the token
    let blind = fx.token_ctx(1, &["comments:write"]);
    let e = svc.create(&blind, new(&t, "no")).await;
    assert!(matches!(e, Err(ShellError::NotFound)), "{e:?}");
    // a token without comments:read sees no comments at all
    let no_comments = fx.token_ctx(1, &["tasks:read"]);
    let e = svc.list(&no_comments, &t.reference, None, 10).await;
    assert!(matches!(e, Err(ShellError::NotFound)), "{e:?}");
}

#[tokio::test]
async fn an_agent_comment_carries_the_agent_actor() {
    let fx = Fx::comments().await;
    let t = fx.entity("T-13").await;
    let svc = fx.comments_svc();
    let agent = fx.agent_ctx(1, "TH-1", &["comments:write", "tasks:read"]);
    let c = svc
        .create(&agent, new(&t, "from the thread"))
        .await
        .unwrap();
    assert_eq!(c.author_user_id, user(1));
    let via = c.author_via.unwrap();
    assert_eq!(via["type"], "agent");
    assert_eq!(via["agent"]["ref"], "TH-1");
    // a user's own comment has no `author_via`
    let own = svc.create(&fx.ctx(1), new(&t, "mine")).await.unwrap();
    assert!(own.author_via.is_none());
}

#[tokio::test]
async fn only_the_author_edits_and_the_version_moves() {
    let fx = Fx::comments().await;
    let t = fx.entity("T-14").await;
    let svc = fx.comments_svc();
    let c = svc.create(&fx.ctx(1), new(&t, "draft")).await.unwrap();
    let e = svc.edit(&fx.ctx(2), c.id, "hijack".into(), None).await;
    assert!(matches!(e, Err(ShellError::Forbidden)), "{e:?}");
    let e = svc
        .edit(&fx.admin_ctx(), c.id, "admin edit".into(), None)
        .await;
    assert!(matches!(e, Err(ShellError::Forbidden)), "{e:?}");
    fx.clock.advance(jiff::SignedDuration::from_secs(60));
    let edited = svc
        .edit(&fx.ctx(1), c.id, "final".into(), Some(Version::INITIAL))
        .await
        .unwrap();
    assert_eq!(edited.body_md, "final");
    assert_eq!(edited.version.get(), 2);
    assert_eq!(edited.edited_at, Some(fx.now()));
    assert!(edited.created_at < fx.now());
    let stale = svc
        .edit(&fx.ctx(1), c.id, "again".into(), Some(Version::INITIAL))
        .await;
    assert!(
        matches!(stale, Err(ShellError::VersionConflict)),
        "{stale:?}"
    );
    assert_eq!(bodies(&fx, 1, &t).await, ["final"]);
}

#[tokio::test]
async fn an_unreadable_comment_cannot_be_edited_or_deleted() {
    let fx = Fx::comments().await;
    let t = fx.entity("T-15").await;
    let svc = fx.comments_svc();
    let c = svc.create(&fx.ctx(1), new(&t, "mine")).await.unwrap();
    fx.restrict(&t, &[user(3)]).await;
    // even the author, who can no longer read the subject, gets 404
    let e = svc.edit(&fx.ctx(1), c.id, "x".into(), None).await;
    assert!(matches!(e, Err(ShellError::NotFound)), "{e:?}");
    let e = svc.delete(&fx.ctx(1), c.id).await;
    assert!(matches!(e, Err(ShellError::NotFound)), "{e:?}");
    let e = svc
        .edit(
            &fx.ctx(1),
            CommentId::from_uuid(uuid::Uuid::now_v7()),
            "x".into(),
            None,
        )
        .await;
    assert!(matches!(e, Err(ShellError::NotFound)), "{e:?}");
}

#[tokio::test]
async fn an_agent_edits_only_what_its_own_run_wrote() {
    let fx = Fx::comments().await;
    let t = fx.entity("T-16").await;
    let svc = fx.comments_svc();
    let scopes = ["comments:write", "tasks:read"];
    let human = svc.create(&fx.ctx(1), new(&t, "human")).await.unwrap();
    let by_th1 = svc
        .create(&fx.agent_ctx(1, "TH-1", &scopes), new(&t, "from th-1"))
        .await
        .unwrap();
    // the agent of the same user cannot touch the human's comment, nor another run's
    let e = svc
        .edit(
            &fx.agent_ctx(1, "TH-1", &scopes),
            human.id,
            "x".into(),
            None,
        )
        .await;
    assert!(matches!(e, Err(ShellError::Forbidden)), "{e:?}");
    let e = svc
        .edit(
            &fx.agent_ctx(1, "TH-2", &scopes),
            by_th1.id,
            "x".into(),
            None,
        )
        .await;
    assert!(matches!(e, Err(ShellError::Forbidden)), "{e:?}");
    let ok = svc
        .edit(
            &fx.agent_ctx(1, "TH-1", &scopes),
            by_th1.id,
            "revised".into(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(ok.body_md, "revised");
    assert_eq!(ok.author_via.unwrap()["agent"]["ref"], "TH-1");
    // the user may edit what her agent wrote for her
    svc.edit(&fx.ctx(1), by_th1.id, "by the user".into(), None)
        .await
        .unwrap();
}

#[tokio::test]
async fn delete_is_by_the_author_or_an_admin_never_an_agent() {
    let fx = Fx::comments().await;
    let t = fx.entity("T-17").await;
    let svc = fx.comments_svc();
    let scopes = ["comments:write", "tasks:read"];
    let c = svc.create(&fx.ctx(1), new(&t, "to delete")).await.unwrap();
    let e = svc.delete(&fx.ctx(2), c.id).await;
    assert!(matches!(e, Err(ShellError::Forbidden)), "{e:?}");
    // an agent of the author is refused: delete is above its ceiling
    let e = svc.delete(&fx.agent_ctx(1, "TH-1", &scopes), c.id).await;
    assert!(matches!(e, Err(ShellError::Forbidden)), "{e:?}");
    let agent_c = svc
        .create(&fx.agent_ctx(1, "TH-1", &scopes), new(&t, "agent's own"))
        .await
        .unwrap();
    let e = svc
        .delete(&fx.agent_ctx(1, "TH-1", &scopes), agent_c.id)
        .await;
    assert!(matches!(e, Err(ShellError::Forbidden)), "{e:?}");
    // an admin deletes anyone's
    svc.delete(&fx.admin_ctx(), c.id).await.unwrap();
    // the author deletes her own
    svc.delete(&fx.ctx(1), agent_c.id).await.unwrap();
    assert_eq!(bodies(&fx, 2, &t).await, ["", ""]);
}

#[tokio::test]
async fn a_deleted_comment_is_a_tombstone_that_keeps_its_replies() {
    let fx = Fx::comments().await;
    let t = fx.entity("T-18").await;
    let svc = fx.comments_svc();
    let root = svc.create(&fx.ctx(1), new(&t, "root")).await.unwrap();
    let r = svc
        .create(&fx.ctx(2), reply(&t, root.id, "a reply"))
        .await
        .unwrap();
    fx.clock.advance(jiff::SignedDuration::from_secs(30));
    svc.delete(&fx.ctx(1), root.id).await.unwrap();
    let page = svc.list(&fx.ctx(3), &t.reference, None, 10).await.unwrap();
    assert_eq!(page.comments.len(), 2);
    let tomb = &page.comments[0];
    assert_eq!(tomb.id, root.id);
    assert_eq!(tomb.body_md, "");
    assert_eq!(tomb.deleted_at, Some(fx.now()));
    assert_eq!(tomb.version.get(), 2);
    assert_eq!(page.comments[1].id, r.id);
    assert_eq!(page.comments[1].body_md, "a reply");
    // a second delete changes nothing; an edit of the tombstone is a conflict
    svc.delete(&fx.ctx(1), root.id).await.unwrap();
    let again = svc.list(&fx.ctx(3), &t.reference, None, 10).await.unwrap();
    assert_eq!(again.comments[0].version.get(), 2);
    let e = svc.edit(&fx.ctx(1), root.id, "undo".into(), None).await;
    assert!(matches!(e, Err(ShellError::Conflict(_))), "{e:?}");
    // the thread can still be answered
    svc.create(&fx.ctx(3), reply(&t, root.id, "late reply"))
        .await
        .unwrap();
}

#[tokio::test]
async fn comment_events_carry_the_subject_its_acl_and_no_body() {
    let fx = Fx::comments().await;
    let t = fx.restricted_entity("T-19", &[user(1), user(2)]).await;
    let svc = fx.comments_svc();
    let c = svc
        .create(&fx.ctx(1), new(&t, "a secret sentence"))
        .await
        .unwrap();
    svc.edit(&fx.ctx(1), c.id, "another secret sentence".into(), None)
        .await
        .unwrap();
    svc.delete(&fx.ctx(1), c.id).await.unwrap();
    let rows: Vec<(String, String, serde_json::Value, serde_json::Value)> = sqlx::query_as(
        "SELECT type, subject_ref, payload, acl FROM events.outbox \
         WHERE type LIKE 'comments.%' ORDER BY id",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    let types: Vec<&str> = rows.iter().map(|r| r.0.as_str()).collect();
    assert_eq!(
        types,
        [
            "comments.comment.created",
            "comments.comment.edited",
            "comments.comment.deleted"
        ]
    );
    for (_, subject, payload, acl) in &rows {
        assert_eq!(subject, "tx:T-19");
        assert_eq!(payload["id"], c.id.to_string());
        assert_eq!(payload["author_user_id"], user(1).to_string());
        assert!(!payload.to_string().contains("secret"), "{payload}");
        assert_eq!(acl["visibility"], "restricted");
        let mut principals: Vec<String> = acl["principals"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p.as_str().unwrap().to_owned())
            .collect();
        principals.sort();
        let mut want = vec![user(1).to_string(), user(2).to_string()];
        want.sort();
        assert_eq!(principals, want);
    }
}

#[tokio::test]
async fn a_created_comment_writes_one_activity_entry_without_the_body() {
    let fx = Fx::comments().await;
    let t = fx.entity("T-20").await;
    let svc = fx.comments_svc();
    let root = svc
        .create(&fx.ctx(1), new(&t, "sensitive words"))
        .await
        .unwrap();
    svc.create(&fx.ctx(2), reply(&t, root.id, "more sensitive words"))
        .await
        .unwrap();
    svc.edit(&fx.ctx(1), root.id, "edited words".into(), None)
        .await
        .unwrap();
    fx.drain().await;
    let entries = fx.activity_summaries().await;
    let mine: Vec<_> = entries
        .iter()
        .filter(|(k, _, _)| k == "commented")
        .collect();
    assert_eq!(mine.len(), 2, "{entries:?}");
    assert_eq!(mine[0].1, "tx:T-20");
    assert_eq!(mine[0].2, "Commented on [[tx:T-20]]");
    assert_eq!(mine[1].2, "Replied on [[tx:T-20]]");
    assert!(entries.iter().all(|e| !e.2.contains("words")));
}

// ------------------------------------------------------------------ agent write policies (B1)

async fn comment_events(fx: &Fx) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM events.outbox WHERE type LIKE 'comments.%'")
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

/// An agent whose policy is `mode` can neither create nor edit: both are `403` naming the
/// policy, and nothing is written and no event emitted.
async fn agent_writes_are_refused_under(
    mode: Option<wrapt_core::principal::PolicyMode>,
    name: &str,
) {
    let fx = Fx::comments().await;
    let t = fx.entity("T-40").await;
    let svc = fx.comments_svc();
    let scopes = ["comments:write", "tasks:read"];
    let own = svc
        .create(
            &fx.agent_ctx(1, "TH-1", &scopes),
            new(&t, "written while direct"),
        )
        .await
        .unwrap();
    let events = comment_events(&fx).await;
    let gated = fx.agent_ctx_with(1, "TH-1", &scopes, mode);
    let e = svc.create(&gated, new(&t, "must not land")).await;
    let Err(ShellError::PolicyRefused(detail)) = &e else {
        panic!("create under {name}: {e:?}");
    };
    assert!(
        detail.contains("comments:write") && detail.contains(name),
        "{detail}"
    );
    let e = svc.edit(&gated, own.id, "must not land".into(), None).await;
    assert!(
        matches!(&e, Err(ShellError::PolicyRefused(d)) if d.contains(name)),
        "edit under {name}: {e:?}"
    );
    assert_eq!(
        bodies(&fx, 1, &t).await,
        vec!["written while direct".to_owned()]
    );
    assert_eq!(comment_events(&fx).await, events);
}

#[tokio::test]
async fn an_agent_with_a_direct_policy_may_create_and_edit() {
    let fx = Fx::comments().await;
    let t = fx.entity("T-41").await;
    let svc = fx.comments_svc();
    let scopes = ["comments:write", "tasks:read"];
    let direct = fx.agent_ctx_with(
        1,
        "TH-1",
        &scopes,
        Some(wrapt_core::principal::PolicyMode::Direct),
    );
    let c = svc.create(&direct, new(&t, "one")).await.unwrap();
    svc.edit(&direct, c.id, "two".into(), None).await.unwrap();
}

#[tokio::test]
async fn an_agent_without_policies_defaults_to_review_and_is_refused() {
    agent_writes_are_refused_under(None, "review").await;
}

#[tokio::test]
async fn an_agent_with_a_deny_policy_is_refused() {
    agent_writes_are_refused_under(Some(wrapt_core::principal::PolicyMode::Deny), "deny").await;
}

#[tokio::test]
async fn an_agent_with_a_review_policy_is_refused_until_the_gate_exists() {
    agent_writes_are_refused_under(Some(wrapt_core::principal::PolicyMode::Review), "review").await;
}

#[tokio::test]
async fn an_agent_with_a_direct_above_policy_is_refused() {
    use wrapt_core::principal::{Confidence, PolicyMode};
    let mode = PolicyMode::DirectAbove {
        min_confidence: Confidence::from_thousandths(800).unwrap(),
    };
    agent_writes_are_refused_under(Some(mode), "direct_above").await;
}

#[tokio::test]
async fn an_agent_with_a_record_only_policy_is_refused() {
    agent_writes_are_refused_under(
        Some(wrapt_core::principal::PolicyMode::RecordOnly),
        "record_only",
    )
    .await;
}

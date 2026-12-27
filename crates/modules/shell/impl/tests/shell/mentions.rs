//! Mentions in comments (plan D10): `[[REF]]` links with source `mention:comment:<id>`,
//! `@handle` mentions through `graph.user.mentioned` to `comments.mention` items, and replies to
//! `comments.reply` items. Users are `@user1`..`@user10`; `@user2` plays Maya.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;

use uuid::Uuid;

use support::{Entity, Fx, user};
use wrapt_shell_api::{CommentId, NewComment};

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

fn of_type<'a>(items: &'a [support::ItemRecord], type_id: &str) -> Vec<&'a support::ItemRecord> {
    items.iter().filter(|i| i.type_id == type_id).collect()
}

#[tokio::test]
async fn a_handle_makes_one_mention_item_for_the_mentioned_user() {
    let fx = Fx::comments().await;
    let t = fx.entity("T-205").await;
    let svc = fx.comments_svc();
    let c = svc
        .create(&fx.ctx(1), new(&t, "Can you look at this, @user2?"))
        .await
        .unwrap();
    assert_eq!(
        fx.user_mentions(c.id.as_uuid()).await,
        vec![user(2).as_uuid()]
    );
    let report = fx.drain().await;
    assert_eq!(report.parked["inbox.items"], 0);
    let items = fx.items_of(2).await;
    let mentions = of_type(&items, "comments.mention");
    assert_eq!(mentions.len(), 1, "{items:?}");
    let m = mentions[0];
    assert_eq!(m.subject_ref.as_deref(), Some("tx:T-205"));
    assert_eq!(
        m.dedupe_key.as_deref(),
        Some(format!("comment:{}", c.id).as_str())
    );
    assert_eq!(m.state, "open");
    assert!(!m.title.contains("Can you"), "titles never quote the body");
    // nobody else got an item; replaying the consumer creates nothing new
    assert_eq!(fx.item_count().await, 1);
    fx.replay("inbox.items").await;
    assert_eq!(fx.item_count().await, 1);
}

#[tokio::test]
async fn unknown_handles_code_and_self_mentions_make_nothing() {
    let fx = Fx::comments().await;
    let t = fx.entity("T-1").await;
    let svc = fx.comments_svc();
    let body = "@nobody-here, `@user2`, https://example.com/@user3, me@user4.example, @user1 myself\n\
                ```\n@user5\n```";
    let c = svc.create(&fx.ctx(1), new(&t, body)).await.unwrap();
    // the author's own handle is stored as a mention but notifies nobody
    assert_eq!(
        fx.user_mentions(c.id.as_uuid()).await,
        vec![user(1).as_uuid()]
    );
    fx.drain().await;
    assert_eq!(fx.item_count().await, 0);
}

#[tokio::test]
async fn editing_adds_and_removes_user_mentions_and_notifies_only_the_new_ones() {
    let fx = Fx::comments().await;
    let t = fx.entity("T-2").await;
    let svc = fx.comments_svc();
    let c = svc
        .create(&fx.ctx(1), new(&t, "@user2 and @user3"))
        .await
        .unwrap();
    fx.drain().await;
    assert_eq!(fx.item_count().await, 2);
    svc.edit(&fx.ctx(1), c.id, "@user3 and @user4".into(), None)
        .await
        .unwrap();
    assert_eq!(
        fx.user_mentions(c.id.as_uuid()).await,
        vec![user(3).as_uuid(), user(4).as_uuid()]
    );
    fx.drain().await;
    // user 3 is not told again; user 4 is new; user 2's item stays (it was a notice)
    assert_eq!(fx.items_of(3).await.len(), 1);
    assert_eq!(fx.items_of(4).await.len(), 1);
    assert_eq!(fx.items_of(2).await.len(), 1);
    svc.delete(&fx.ctx(1), c.id).await.unwrap();
    assert!(fx.user_mentions(c.id.as_uuid()).await.is_empty());
}

#[tokio::test]
async fn a_mention_of_someone_who_cannot_read_the_subject_makes_no_item() {
    let fx = Fx::comments().await;
    let t = fx.restricted_entity("T-3", &[user(1), user(2)]).await;
    let svc = fx.comments_svc();
    svc.create(&fx.ctx(1), new(&t, "@user2 yes, @user3 no"))
        .await
        .unwrap();
    fx.drain().await;
    assert_eq!(fx.items_of(2).await.len(), 1);
    assert!(fx.items_of(3).await.is_empty());
}

#[tokio::test]
async fn bracket_references_become_links_that_follow_edits_and_deletes() {
    let fx = Fx::comments().await;
    let t = fx.entity("T-4").await;
    let a = fx.entity("A-1").await;
    let b = fx.entity("B-1").await;
    let svc = fx.comments_svc();
    let c = svc
        .create(
            &fx.ctx(1),
            new(&t, "blocked by [[tx:A-1]], see `[[tx:B-1]]`"),
        )
        .await
        .unwrap();
    let id = c.id.as_uuid();
    assert_eq!(fx.mention_links(id).await, vec![(t.id, a.id)]);
    svc.edit(&fx.ctx(1), c.id, "now [[tx:B-1]] instead".into(), None)
        .await
        .unwrap();
    assert_eq!(fx.mention_links(id).await, vec![(t.id, b.id)]);
    svc.edit(&fx.ctx(1), c.id, "[[tx:A-1]] and [[tx:B-1]]".into(), None)
        .await
        .unwrap();
    let mut both = fx.mention_links(id).await;
    both.sort();
    let mut want = vec![(t.id, a.id), (t.id, b.id)];
    want.sort();
    assert_eq!(both, want);
    svc.delete(&fx.ctx(1), c.id).await.unwrap();
    assert!(fx.mention_links(id).await.is_empty());
}

#[tokio::test]
async fn a_link_to_an_unreadable_entity_is_not_created() {
    let fx = Fx::comments().await;
    let t = fx.entity("T-5").await;
    let secret = fx.restricted_entity("S-1", &[user(3)]).await;
    let svc = fx.comments_svc();
    let c = svc
        .create(&fx.ctx(1), new(&t, "see [[tx:S-1]]"))
        .await
        .unwrap();
    assert!(fx.mention_links(c.id.as_uuid()).await.is_empty());
    let _ = secret;
}

#[tokio::test]
async fn a_reply_tells_the_parent_author_and_participants_but_not_the_author_or_the_mentioned() {
    let fx = Fx::comments().await;
    let t = fx.entity("T-6").await;
    let svc = fx.comments_svc();
    let root = svc
        .create(&fx.ctx(2), new(&t, "root by user2"))
        .await
        .unwrap();
    svc.create(&fx.ctx(3), reply(&t, root.id, "user3 joins"))
        .await
        .unwrap();
    svc.create(&fx.ctx(5), reply(&t, root.id, "user5 joins"))
        .await
        .unwrap();
    fx.drain().await;
    let before = fx.item_count().await;
    // user4 replies mentioning user5
    let r = svc
        .create(
            &fx.ctx(4),
            reply(&t, root.id, "thanks all, @user5 please check"),
        )
        .await
        .unwrap();
    fx.drain().await;
    let replies_for = |n: u128| {
        let fx = &fx;
        async move {
            let items = fx.items_of(n).await;
            of_type(&items, "comments.reply").len()
        }
    };
    // the parent author (2) and participant (3) get a reply item; the author (4) does not;
    // the mentioned (5) gets a mention item instead of a reply item
    // three replies were written; user 2 wrote none of them, user 3 wrote one
    assert_eq!(replies_for(2).await, 3);
    assert_eq!(replies_for(3).await, 2);
    assert_eq!(replies_for(4).await, 0);
    assert_eq!(
        fx.items_of(5)
            .await
            .iter()
            .filter(|i| i.type_id == "comments.mention")
            .count(),
        1
    );
    let last_for_5: Vec<_> = fx
        .items_of(5)
        .await
        .into_iter()
        .filter(|i| i.dedupe_key.as_deref() == Some(format!("comment:{}", r.id).as_str()))
        .collect();
    assert_eq!(last_for_5.len(), 1);
    assert_eq!(last_for_5[0].type_id, "comments.mention");
    assert!(fx.item_count().await > before);
    // replies in one thread are one group
    let items = fx.items_of(2).await;
    let groups: Vec<_> = of_type(&items, "comments.reply")
        .iter()
        .map(|i| i.group_key.clone().unwrap())
        .collect();
    assert!(groups.iter().all(|g| g == &groups[0]));
    assert_eq!(groups[0], format!("comments.reply:{}", root.id));
}

#[tokio::test]
async fn a_root_comment_makes_no_reply_item() {
    let fx = Fx::comments().await;
    let t = fx.entity("T-7").await;
    let svc = fx.comments_svc();
    svc.create(&fx.ctx(1), new(&t, "alone")).await.unwrap();
    svc.create(&fx.ctx(2), new(&t, "also alone")).await.unwrap();
    fx.drain().await;
    assert_eq!(fx.item_count().await, 0);
}

#[tokio::test]
async fn deleted_authors_comments_do_not_notify_and_edits_and_deletes_send_no_reply_items() {
    let fx = Fx::comments().await;
    let t = fx.entity("T-8").await;
    let svc = fx.comments_svc();
    let root = svc.create(&fx.ctx(2), new(&t, "root")).await.unwrap();
    let r = svc
        .create(&fx.ctx(3), reply(&t, root.id, "reply"))
        .await
        .unwrap();
    fx.drain().await;
    let base = fx.item_count().await;
    svc.edit(&fx.ctx(3), r.id, "reply, edited".into(), None)
        .await
        .unwrap();
    svc.delete(&fx.ctx(3), r.id).await.unwrap();
    fx.drain().await;
    assert_eq!(fx.item_count().await, base);
    // user 3 deleted their reply: a new reply no longer tells them
    svc.create(&fx.ctx(4), reply(&t, root.id, "next"))
        .await
        .unwrap();
    fx.drain().await;
    let for3 = fx.items_of(3).await;
    assert_eq!(of_type(&for3, "comments.reply").len(), 0);
}

/// A comment that mentions someone must not ask for a second connection while its own
/// transaction holds one: on a busy pool (the realtime hang, 2026-11-16) every connection could
/// be held by such a request waiting for another, until the checkout timed out.
#[tokio::test]
async fn a_comment_with_a_mention_needs_only_one_connection_at_a_time() {
    let fx = Fx::comments_on_pool(1).await;
    let t = fx.entity("T-9").await;
    let svc = fx.comments_svc();
    let c = svc
        .create(&fx.ctx(1), new(&t, "Can you look at this, @user2?"))
        .await
        .expect("created on a pool of one connection");
    assert_eq!(c.body_md, "Can you look at this, @user2?");
}

/// A module's comment policy reads through the pool, as the Notes and Boards policies do. It
/// must not run while the comment's own transaction holds a connection: on a pool of one
/// connection the read would wait for it until the checkout timed out.
struct PoolReadingPolicy {
    db: wrapt_db::Db,
}

impl PoolReadingPolicy {
    async fn read(&self) -> Result<(), wrapt_shell_api::ShellError> {
        let mut conn = self
            .db
            .pool()
            .acquire()
            .await
            .map_err(|_| wrapt_shell_api::ShellError::Unavailable("policy".to_owned()))?;
        sqlx::query("SELECT 1")
            .execute(&mut *conn)
            .await
            .map_err(|_| wrapt_shell_api::ShellError::Unavailable("policy".to_owned()))?;
        Ok(())
    }
}

#[async_trait::async_trait]
impl wrapt_shell_api::CommentPolicy for PoolReadingPolicy {
    async fn may_comment(
        &self,
        _: &wrapt_core::Ctx,
        _: &wrapt_shell_api::Target,
    ) -> Result<bool, wrapt_shell_api::ShellError> {
        self.read().await?;
        Ok(true)
    }

    async fn recipients_of_new_comment(
        &self,
        _: &wrapt_core::Ctx,
        _: &wrapt_shell_api::Target,
    ) -> Result<Vec<wrapt_core::id::UserId>, wrapt_shell_api::ShellError> {
        self.read().await?;
        Ok(vec![user(3)])
    }
}

async fn policy_fx() -> Fx {
    Fx::comments_on_pool_with_policy(
        1,
        "PQ",
        Box::new(|db| Arc::new(PoolReadingPolicy { db: db.clone() })),
    )
    .await
}

#[tokio::test]
async fn a_comment_policy_that_reads_the_pool_needs_only_one_connection_at_a_time() {
    let fx = policy_fx().await;
    let t = fx.keyed_entity(9).await;
    let svc = fx.comments_svc();
    let root = svc
        .create(&fx.ctx(1), new(&t, "A first comment"))
        .await
        .expect("created on a pool of one connection");
    svc.create(&fx.ctx(1), reply(&t, root.id, "A reply"))
        .await
        .expect("a reply too");
}

#[tokio::test]
async fn editing_and_closing_with_a_pool_reading_policy_needs_only_one_connection_at_a_time() {
    let fx = policy_fx().await;
    let t = fx.keyed_entity(9).await;
    let svc = fx.comments_svc();
    let root = svc
        .create(&fx.ctx(1), new(&t, "A first comment"))
        .await
        .unwrap();
    svc.edit(&fx.ctx(1), root.id, "Edited".to_owned(), None)
        .await
        .expect("edited on a pool of one connection");
    svc.resolve(&fx.ctx(1), root.id, true)
        .await
        .expect("closed on a pool of one connection");
    svc.resolve(&fx.ctx(1), root.id, false)
        .await
        .expect("reopened on a pool of one connection");
}

#[tokio::test]
async fn a_merged_subject_reaches_the_policy_of_its_survivor_without_a_second_connection() {
    let fx = policy_fx().await;
    let survivor = fx.keyed_entity(9).await;
    let old = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO graph.entity (id, external_key, module, entity_type, title, visibility, state, merged_into) \
         VALUES ($1, 'tx:old-name', 'tasks', 'thing', 'Old', 'org', 'merged', $2)",
    )
    .bind(old)
    .bind(survivor.id)
    .execute(fx.test.admin())
    .await
    .unwrap();
    let alias = Entity {
        id: old,
        reference: "tx:old-name".parse().unwrap(),
    };
    fx.comments_svc()
        .create(&fx.ctx(1), new(&alias, "Through the old name"))
        .await
        .expect("created on a pool of one connection");
}

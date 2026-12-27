//! The subject's lifecycle (plan D10): soft delete and restore keep comments, purge plus the
//! retention helper removes them, a merge moves comments, their links and Inbox items.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use support::{Entity, Fx, user};
use wrapt_db::Tx;
use wrapt_events::Visibility;
use wrapt_shell::delete_comments_of_gone_subjects;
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

/// An org entity owned by the shell, so a shell transaction may merge or purge it.
async fn owned(fx: &Fx, name: &str) -> Entity {
    fx.entity_in(name, "shell", Visibility::Org, &[], None)
        .await
}

#[tokio::test]
async fn delete_and_restore_of_the_subject_keep_its_comments() {
    let fx = Fx::comments().await;
    let t = owned(&fx, "T-1").await;
    let svc = fx.comments_svc();
    let root = svc.create(&fx.ctx(1), new(&t, "root")).await.unwrap();
    svc.create(&fx.ctx(2), reply(&t, root.id, "reply"))
        .await
        .unwrap();
    let mut tx = Tx::begin(&fx.deps.db, wrapt_shell::SCHEMA, &fx.ctx(1))
        .await
        .unwrap();
    fx.deps.graph.delete(&mut tx, t.id).await.unwrap();
    tx.commit().await.unwrap();
    // hidden while the subject is in the trash
    let e = svc.list(&fx.ctx(1), &t.reference, None, 10).await;
    assert!(matches!(e, Err(ShellError::NotFound)), "{e:?}");
    assert_eq!(fx.comment_rows().await, 2);
    let e = svc.create(&fx.ctx(1), new(&t, "into the trash")).await;
    assert!(matches!(e, Err(ShellError::NotFound)), "{e:?}");
    // the retention helper leaves a deleted (restorable) subject alone
    let n = delete_comments_of_gone_subjects(&fx.deps, &fx.system_ctx())
        .await
        .unwrap();
    assert_eq!(n, 0);
    let mut tx = Tx::begin(&fx.deps.db, wrapt_shell::SCHEMA, &fx.ctx(1))
        .await
        .unwrap();
    fx.deps.graph.restore(&mut tx, t.id).await.unwrap();
    tx.commit().await.unwrap();
    let page = svc.list(&fx.ctx(1), &t.reference, None, 10).await.unwrap();
    assert_eq!(page.comments.len(), 2);
}

#[tokio::test]
async fn a_purged_subject_loses_root_and_replies_to_retention() {
    let fx = Fx::comments().await;
    let gone = owned(&fx, "G-1").await;
    let kept = owned(&fx, "K-1").await;
    let svc = fx.comments_svc();
    let root = svc.create(&fx.ctx(1), new(&gone, "root")).await.unwrap();
    svc.create(&fx.ctx(2), reply(&gone, root.id, "reply"))
        .await
        .unwrap();
    svc.create(&fx.ctx(2), new(&gone, "another root"))
        .await
        .unwrap();
    svc.create(&fx.ctx(2), new(&kept, "stays")).await.unwrap();
    // nothing to do while the subject lives
    let n = delete_comments_of_gone_subjects(&fx.deps, &fx.system_ctx())
        .await
        .unwrap();
    assert_eq!(n, 0);
    assert_eq!(fx.comment_rows().await, 4);
    let mut tx = Tx::begin(&fx.deps.db, wrapt_shell::SCHEMA, &fx.ctx(1))
        .await
        .unwrap();
    fx.deps.graph.delete(&mut tx, gone.id).await.unwrap();
    fx.deps.graph.purge(&mut tx, gone.id).await.unwrap();
    tx.commit().await.unwrap();
    let n = delete_comments_of_gone_subjects(&fx.deps, &fx.system_ctx())
        .await
        .unwrap();
    assert_eq!(n, 3);
    assert_eq!(fx.comment_rows().await, 1);
    let page = svc
        .list(&fx.ctx(1), &kept.reference, None, 10)
        .await
        .unwrap();
    assert_eq!(page.comments.len(), 1);
    // idempotent
    let n = delete_comments_of_gone_subjects(&fx.deps, &fx.system_ctx())
        .await
        .unwrap();
    assert_eq!(n, 0);
}

#[tokio::test]
async fn an_erased_subject_loses_its_comments_too() {
    let fx = Fx::comments().await;
    let gone = owned(&fx, "E-1").await;
    let svc = fx.comments_svc();
    svc.create(&fx.ctx(1), new(&gone, "personal data"))
        .await
        .unwrap();
    let mut tx = Tx::begin(&fx.deps.db, wrapt_shell::SCHEMA, &fx.ctx(1))
        .await
        .unwrap();
    fx.deps.graph.erase(&mut tx, gone.id).await.unwrap();
    tx.commit().await.unwrap();
    let n = delete_comments_of_gone_subjects(&fx.deps, &fx.system_ctx())
        .await
        .unwrap();
    assert_eq!(n, 1);
    assert_eq!(fx.comment_rows().await, 0);
}

#[tokio::test]
async fn retention_walks_more_subjects_than_one_batch() {
    let fx = Fx::comments().await;
    let svc = fx.comments_svc();
    let mut subjects = Vec::new();
    for i in 0..3 {
        let e = owned(&fx, &format!("B-{i}")).await;
        svc.create(&fx.ctx(1), new(&e, "c")).await.unwrap();
        subjects.push(e);
    }
    for e in &subjects {
        sqlx::query("UPDATE graph.entity SET state = 'purged' WHERE id = $1")
            .bind(e.id)
            .execute(fx.test.admin())
            .await
            .unwrap();
    }
    let n = delete_comments_of_gone_subjects(&fx.deps, &fx.system_ctx())
        .await
        .unwrap();
    assert_eq!(n, 3);
}

#[tokio::test]
async fn a_merge_moves_comments_links_and_inbox_items_to_the_winner() {
    let fx = Fx::comments().await;
    let loser = owned(&fx, "L-1").await;
    let winner = owned(&fx, "W-1").await;
    let target = fx.entity("X-1").await;
    let svc = fx.comments_svc();
    let c = svc
        .create(&fx.ctx(1), new(&loser, "cc @user2, see [[tx:X-1]]"))
        .await
        .unwrap();
    svc.create(&fx.ctx(3), reply(&loser, c.id, "a reply"))
        .await
        .unwrap();
    let on_winner = svc
        .create(&fx.ctx(3), new(&winner, "already here"))
        .await
        .unwrap();
    fx.drain().await;
    let before = fx.items_of(2).await;
    assert_eq!(before.len(), 1);
    assert_eq!(before[0].subject_ref.as_deref(), Some("tx:L-1"));
    let item_id = before[0].id;
    assert_eq!(
        fx.mention_links(c.id.as_uuid()).await,
        vec![(loser.id, target.id)]
    );

    let mut tx = Tx::begin(&fx.deps.db, wrapt_shell::SCHEMA, &fx.ctx(1))
        .await
        .unwrap();
    fx.deps
        .graph
        .merge(&mut tx, loser.id, winner.id)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    // before the consumer runs, the loser's links are gone (ADR-0008)
    assert!(fx.mention_links(c.id.as_uuid()).await.is_empty());
    let report = fx.drain().await;
    assert_eq!(report.parked["comments.merged"], 0);
    assert_eq!(report.handled["comments.merged"], 1);

    // comments moved: the loser's reference now leads to the survivor
    let page = svc
        .list(&fx.ctx(1), &loser.reference, None, 10)
        .await
        .unwrap();
    assert_eq!(page.comments.len(), 3);
    assert!(page.comments.iter().all(|c| c.subject_id == winner.id));
    assert!(
        page.comments
            .iter()
            .all(|c| c.subject_ref.to_string() == "tx:W-1")
    );
    let via_winner = svc
        .list(&fx.ctx(1), &winner.reference, None, 10)
        .await
        .unwrap();
    assert_eq!(via_winner.comments.len(), 3);
    assert!(via_winner.comments.iter().any(|c| c.id == on_winner.id));
    // the comment's [[REF]] links are written again from the winner
    assert_eq!(
        fx.mention_links(c.id.as_uuid()).await,
        vec![(winner.id, target.id)]
    );
    // the Inbox item now points at the winner
    let after = fx.items_of(2).await;
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].id, item_id);
    assert_eq!(after[0].subject_ref.as_deref(), Some("tx:W-1"));
    let subject_id: uuid::Uuid =
        sqlx::query_scalar("SELECT subject_id FROM shell.inbox_item WHERE id = $1")
            .bind(item_id)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(subject_id, winner.id);
    // the user mention moved with the graph's merge
    assert_eq!(
        fx.user_mentions(c.id.as_uuid()).await,
        vec![user(2).as_uuid()]
    );

    // replaying changes nothing
    fx.replay("comments.merged").await;
    assert_eq!(
        fx.mention_links(c.id.as_uuid()).await,
        vec![(winner.id, target.id)]
    );
    assert_eq!(fx.comment_rows().await, 3);
    // new comments through the old reference land on the survivor
    let late = svc
        .create(&fx.ctx(1), new(&loser, "via the old key"))
        .await
        .unwrap();
    assert_eq!(late.subject_id, winner.id);
}

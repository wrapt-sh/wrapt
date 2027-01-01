//! Boards collaboration as part of a removable plugin (PL7): the authority answers hidden for
//! every document while the plugin is not enabled, and the flush and the leader's requests honour
//! the purge fence (a privacy request is exempt). Fictional data only.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use wrapt_boards::collab::{BoardsAuthority, DocOps, YrsDocs};
use wrapt_boards::{BoardDocs, DocsError, ItemOp};
use wrapt_collab::contract::Wrapt;
use wrapt_collab::contract::support::Client;
use wrapt_collab::{ClosedReason, CollabAuthority, Verdict};
use wrapt_core::actor::Actor;
use wrapt_core::time::SystemClock;

use crate::collab::runtime::{Recorder, Running, eventually, max_seq};
use crate::collab::support::{Fixture, OWNER, READER, STRANGER, WRITER, principal, user};

fn gated(f: &Fixture, up: &Arc<AtomicBool>) -> BoardsAuthority {
    let up = up.clone();
    BoardsAuthority::new(
        f.test.db().clone(),
        Arc::new(SystemClock),
        f.settings.clone(),
    )
    .with_availability(Arc::new(move || up.load(Ordering::SeqCst)))
}

#[tokio::test]
async fn with_the_probe_off_every_document_is_hidden_and_the_authority_is_disabled() {
    let f = Fixture::new().await;
    let restricted = f.restricted_board().await;
    let org = f.org_board("editor").await;
    let up = Arc::new(AtomicBool::new(true));
    let authority = gated(&f, &up);
    let who = principal(WRITER);

    let open = authority.verdicts(&who, &[restricted, org]).await.unwrap();
    assert!(matches!(open[&restricted], Verdict::Open(_)));
    assert!(matches!(open[&org], Verdict::Open(_)));
    assert!(authority.enabled(&who));

    up.store(false, Ordering::SeqCst);
    assert!(!authority.enabled(&who));
    let closed = authority.verdicts(&who, &[restricted, org]).await.unwrap();
    for board in [restricted, org] {
        assert_eq!(closed[&board], Verdict::Closed(ClosedReason::Removed));
    }
    // Everyone, the owner and an organisation admin included.
    for n in [OWNER, READER, STRANGER] {
        let verdicts = authority
            .verdicts(&principal(n), &[restricted, org])
            .await
            .unwrap();
        assert!(
            verdicts
                .values()
                .all(|v| *v == Verdict::Closed(ClosedReason::Removed)),
            "{n}"
        );
    }

    up.store(true, Ordering::SeqCst);
    assert!(authority.enabled(&who));
    assert!(matches!(
        authority.verdicts(&who, &[restricted]).await.unwrap()[&restricted],
        Verdict::Open(_)
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_flush_is_refused_under_the_fence_and_a_privacy_request_is_exempt() {
    let f = Fixture::new().await;
    let board = f.create_doc().await;
    let running = Running::start(&f, Arc::new(Recorder::default())).await;
    let mut editor = Client::new(board, user(WRITER));
    editor.join(running.rt.registry(), true, true).await;
    editor.insert(0, "Fictional").await;
    editor.await_persisted(1, Duration::from_secs(5)).await;
    let docs = YrsDocs::new(DocOps::with_runtime(running.rt.clone()));
    let system = Actor::System {
        user_id: wrapt_core::principal::SYSTEM_USER_ID,
        component: "boards.tests".to_owned(),
    };
    let item: wrapt_boards_api::BoardItem = serde_json::from_value(serde_json::json!({
        "id": "aaaaaaaaaaaa", "t": "sticky", "x": 1.0, "y": 1.0, "w": 100.0, "h": 100.0,
        "z": "a0", "s": {"c": "yellow"}, "text": "Ask Rowan Vale",
    }))
    .unwrap();
    docs.apply_ops(board, vec![ItemOp::Add(Box::new(item))], &system)
        .await
        .unwrap();
    let before = max_seq(&f, board).await;

    sqlx::query("UPDATE boards.purge_fence SET purging_since = clock_timestamp()")
        .execute(f.test.admin())
        .await
        .unwrap();
    editor.insert(0, "More ").await;
    editor.pump_for(Duration::from_millis(600)).await;
    assert_eq!(max_seq(&f, board).await, before, "the flush wrote nothing");

    // A server operation of the platform is refused too, a privacy redaction is not: it settles
    // the dirty document under the exemption and applies.
    let refused = docs
        .apply_ops(
            board,
            vec![ItemOp::Remove("aaaaaaaaaaaa".to_owned())],
            &system,
        )
        .await;
    assert!(
        matches!(refused, Err(DocsError::Unavailable)),
        "{refused:?}"
    );
    let mut subject =
        wrapt_privacy_api::SubjectIdentifiers::new(wrapt_privacy_api::SubjectKind::Staff);
    subject.names = vec!["Rowan Vale".to_owned()];
    docs.redact(board, &subject, &system)
        .await
        .expect("a redaction runs under the fence");
    assert!(max_seq(&f, board).await > before);
    let items = docs.load_items(board).await.unwrap();
    assert_eq!(items[0].text.as_deref(), Some(r"Ask \[erased\]"));

    sqlx::query("UPDATE boards.purge_fence SET purging_since = NULL")
        .execute(f.test.admin())
        .await
        .unwrap();
    let after = max_seq(&f, board).await;
    editor.insert(0, "Again ").await;
    eventually(|| async { max_seq(&f, board).await > after }).await;
    running.stop().await;
}

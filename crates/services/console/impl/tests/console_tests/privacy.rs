//! The console service on the C15 trait (ADR-0019, SV7 G3).
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use support::*;
use uuid::Uuid;
use wrapt_console::{ConsolePrivacy, privacy_entry};
use wrapt_core::time::{Clock, Timestamp};
use wrapt_privacy_api::{
    Cutoffs, EraseAction, EraseMode, LegalHolds, PrivacyCtx, PrivacyError, PrivacyHandler,
    Retention, SubjectIdentifiers, SubjectKind,
};

fn pcx(w: &World) -> PrivacyCtx {
    PrivacyCtx::system("console", w.clock.clone(), LegalHolds::empty(), None)
}

fn subject() -> SubjectIdentifiers {
    let mut s = SubjectIdentifiers::new(SubjectKind::Staff);
    s.user_ids = vec![USER.as_uuid()];
    s
}

fn cutoffs(w: &World, days: Option<i64>, holds: LegalHolds) -> Cutoffs {
    Cutoffs {
        now: w.clock.now(),
        before: days
            .into_iter()
            .map(|d| {
                (
                    "console.recordings".to_owned(),
                    Timestamp::from_jiff(
                        w.clock
                            .now()
                            .as_jiff()
                            .checked_sub(jiff::SignedDuration::from_secs(d * 86400))
                            .unwrap(),
                    ),
                )
            })
            .collect::<BTreeMap<_, _>>(),
        holds,
    }
}

async fn completed(w: &World) -> wrapt_console_api::dto::RecordingRegister {
    let req = w.registration();
    let staging = w
        .svc
        .register_chunk(&w.gateway(), req.clone())
        .await
        .unwrap()
        .staging_key
        .unwrap();
    w.store.put(&staging, b"hello".to_vec());
    w.svc
        .complete_chunk(&w.gateway(), req.recording_id, 0, &staging)
        .await
        .unwrap();
    req
}

#[tokio::test]
async fn find_and_export_are_empty_and_erase_says_threads_erases_per_thread() {
    let w = World::new().await;
    let h = ConsolePrivacy::new(w.svc.clone());
    assert!(h.find(&pcx(&w), &subject()).await.unwrap().is_empty());
    let bundle = h.export(&pcx(&w), &subject()).await.unwrap();
    assert_eq!((bundle.module.as_str(), bundle.row_count()), ("console", 0));
    for mode in [EraseMode::Delete, EraseMode::Pseudonymize] {
        let report = h.erase(&pcx(&w), &subject(), mode).await.unwrap();
        assert_eq!(report.total_changed(), 0);
        assert!(matches!(
            &report.entries[0].action,
            EraseAction::Retained { reason } if reason == "erased per thread by the Threads handler"
        ));
    }
}

#[tokio::test]
async fn expire_deletes_old_recordings_with_the_sweeper_cutoff_and_skips_held_threads() {
    let w = World::new().await;
    w.tunnel().await;
    let h = ConsolePrivacy::new(w.svc.clone());
    let free = completed(&w).await;
    let frozen = completed(&w).await;
    let frozen_thread = Uuid::from_u128(202);
    sqlx::query("UPDATE console.recording SET thread_id = $1 WHERE recording_id = $2")
        .bind(frozen_thread)
        .bind(frozen.recording_id)
        .execute(w.test.admin())
        .await
        .unwrap();
    w.advance(366 * 86400);
    // no cutoff: nothing
    let none = h
        .expire(&pcx(&w), &cutoffs(&w, None, LegalHolds::empty()))
        .await
        .unwrap();
    assert_eq!(none.total_deleted(), 0);
    let held = LegalHolds::new([frozen_thread]);
    let report = h
        .expire(&pcx(&w), &cutoffs(&w, Some(365), held.clone()))
        .await
        .unwrap();
    assert_eq!(report.total_deleted(), 1);
    assert_eq!(report.entries[0].rule, "console.recordings");
    assert!(w.store.get(&final_key(&free)).is_none());
    assert!(w.store.get(&final_key(&frozen)).is_some());
    let again = h
        .expire(&pcx(&w), &cutoffs(&w, Some(365), held))
        .await
        .unwrap();
    assert_eq!(again.total_deleted(), 0);
}

#[tokio::test]
async fn only_the_system_may_call_the_handler() {
    let w = World::new().await;
    let h = ConsolePrivacy::new(w.svc.clone());
    let member = PrivacyCtx {
        ctx: wrapt_testkit::user_ctx(w.clock.clone()),
        holds: LegalHolds::empty(),
        request: None,
    };
    assert_eq!(
        h.find(&member, &subject()).await,
        Err(PrivacyError::Forbidden)
    );
    assert_eq!(
        h.export(&member, &subject()).await.err(),
        Some(PrivacyError::Forbidden)
    );
    assert_eq!(
        h.erase(&member, &subject(), EraseMode::Delete).await.err(),
        Some(PrivacyError::Forbidden)
    );
    assert_eq!(
        h.expire(&member, &cutoffs(&w, Some(365), LegalHolds::empty()))
            .await
            .err(),
        Some(PrivacyError::Forbidden)
    );
}

#[tokio::test]
async fn the_entry_lists_all_five_tables_and_defaults_to_the_configured_retention() {
    let w = World::new().await;
    let entry = privacy_entry(Arc::new(ConsolePrivacy::new(w.svc.clone())), 200);
    assert_eq!(entry.module, "console");
    let listed: BTreeSet<String> = entry
        .categories
        .iter()
        .flat_map(|c| c.stores.iter())
        .chain(entry.not_personal.iter())
        .map(|s| (*s).to_owned())
        .collect();
    let tables: BTreeSet<String> = sqlx::query_scalar(
        "SELECT 'console.' || table_name FROM information_schema.tables \
         WHERE table_schema = 'console' AND table_type = 'BASE TABLE' AND table_name <> '_sqlx_migrations'",
    )
    .fetch_all(w.test.admin())
    .await
    .unwrap()
    .into_iter()
    .collect();
    assert_eq!(tables.len(), 5);
    assert_eq!(listed, tables);
    let rule = entry
        .retention
        .iter()
        .find(|r| r.key == "console.recordings")
        .unwrap();
    assert!(rule.enforcement.overridable());
    assert_eq!(rule.default, Retention::Days(200));
    assert_eq!(
        entry.categories[0].category,
        wrapt_privacy_api::Category::AgentTranscripts
    );
}

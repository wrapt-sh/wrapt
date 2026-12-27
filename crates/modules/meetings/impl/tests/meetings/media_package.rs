//! The packaging job, its ledger, raw cleanup, holds and grant revocation (CC3 plan D2, D4, G2;
//! plan-review fixes M1, M2 and M7).

use uuid::Uuid;
use wrapt_core::principal::{DataClass, Role};
use wrapt_files_api::FilesError;
use wrapt_meetings::PACKAGE_RECORDING_KIND;
use wrapt_meetings_api::dto::{PatchMeeting, SkipRequest};
use wrapt_meetings_api::events::{CAPTURE_FAILED, MEETING_UPDATED};
use wrapt_meetings_api::{MeetingVisibility, SkipReason};

use super::support::Fx;
use super::support::media::{REC, REC2};

const DAY: i64 = 24;

fn days(n: i64) -> jiff::SignedDuration {
    jiff::SignedDuration::from_hours(DAY * n)
}

fn skip(reason: SkipReason) -> SkipRequest {
    SkipRequest {
        reason,
        objector_participant_id: None,
    }
}

fn plus(t: wrapt_core::Timestamp, d: jiff::SignedDuration) -> wrapt_core::Timestamp {
    wrapt_core::Timestamp::from_jiff(t.as_jiff() + d)
}

#[tokio::test]
async fn stored_recording_enqueues_package_in_same_tx() {
    let f = Fx::new().await;
    f.room().await;
    f.put_meet(1, "2026-10-20T10:02:00Z", "2026-10-20T10:12:00Z")
        .await;
    f.pump().await;
    let rec = f.pkg(REC).await;
    let jobs = f.jobs_of(PACKAGE_RECORDING_KIND).await;
    assert_eq!(jobs.len(), 1, "one packaging job for the stored recording");
    assert_eq!(jobs[0].args["recording_id"], rec.id.to_string());
    assert_eq!(jobs[0].args["generation"], 1);
    assert_eq!(jobs[0].queue, "media");
    // The recording was already `pending` when the job existed: nothing was stored without it.
    assert_eq!(rec.status, "stored");
    assert_ne!(rec.package_state, "none");
}

#[tokio::test]
async fn package_success_sets_ready_probe_duration_and_raw_due_in_7_days() {
    let f = Fx::new().await;
    f.room().await;
    *f.files.probe_ms.lock().unwrap() = Some(590_000);
    f.put_meet(1, "2026-10-20T10:02:00Z", "2026-10-20T10:12:00Z")
        .await;
    f.pump().await;
    let rec = f.pkg(REC).await;
    assert_eq!(rec.package_state, "ready");
    assert_eq!(rec.package_version, Some(1));
    assert_eq!(rec.duration_ms, Some(590_000), "the probe wins over Drive");
    assert_eq!(rec.probe.as_ref().unwrap()["duration_ms"], 590_000);
    assert_eq!(rec.probe.as_ref().unwrap()["has_video"], true);
    assert_eq!(rec.packaged_at, Some(f.now()));
    assert_eq!(rec.raw_purge_due_at, Some(plus(f.now(), days(7))));
    let bundle = f.files.bundles.lock().unwrap().values().next().cloned();
    let bundle = bundle.expect("one bundle");
    assert_eq!(rec.package_file_id, Some(bundle.file_id));
    assert_eq!(rec.package_prefix.as_deref(), Some(bundle.prefix.as_str()));

    let drafts = f.files.packages.lock().unwrap().clone();
    assert_eq!(drafts.len(), 1);
    assert_eq!(drafts[0].owner.to_string(), "M-1");
    assert_eq!(drafts[0].package_ref, format!("media/v1/{}-g1", rec.id));
    assert_eq!(drafts[0].source_file_id, rec.file_id.unwrap());
    assert_eq!(drafts[0].profile_version, 1);

    let updates = f.outbox(MEETING_UPDATED).await;
    assert!(
        updates.iter().any(|e| e["fields"]
            .as_array()
            .is_some_and(|a| a.iter().any(|v| v == "media"))),
        "meetings.meeting.updated names the change `media`: {updates:?}"
    );
    // The ledger holds the package entry, linked.
    let (kind, state): (String, String) =
        sqlx::query_as("SELECT kind, state FROM meetings.recording_ingest WHERE kind = 'package'")
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!((kind.as_str(), state.as_str()), ("package", "linked"));
    let raw: i64 = f
        .count_where("recording_ingest", "kind = 'raw' AND state = 'linked'")
        .await;
    assert_eq!(raw, 1, "the raw entry is untouched");
}

#[tokio::test]
async fn stale_generation_package_is_noop_and_purges_new_bundle() {
    let f = Fx::new().await;
    f.room().await;
    let admin = f.test.admin().clone();
    *f.files.package_during.lock().unwrap() = Some(Box::new(move || {
        Box::pin(async move {
            sqlx::query("UPDATE meetings.recording SET generation = generation + 1")
                .execute(&admin)
                .await
                .unwrap();
        })
    }));
    f.put_meet(1, "2026-10-20T10:02:00Z", "2026-10-20T10:12:00Z")
        .await;
    f.pump().await;
    let rec = f.pkg(REC).await;
    assert_eq!(rec.generation, 2);
    assert_ne!(
        rec.package_state, "ready",
        "the old generation attached nothing"
    );
    assert_eq!(rec.package_file_id, None);
    assert_eq!(f.files.package_count(), 1);
    let bundle_gone = f.files.bundle_count() == 0;
    assert!(bundle_gone, "the new bundle was purged at once");
    assert_eq!(
        f.count_where("recording_ingest", "kind = 'package' AND state = 'cleaned'")
            .await,
        1
    );
}

#[tokio::test]
async fn meeting_skipped_during_package_purges_bundle() {
    let f = Fx::new().await;
    f.room().await;
    let svc = f.svc.clone();
    let cx = f.session(1, Role::Member);
    *f.files.package_during.lock().unwrap() = Some(Box::new(move || {
        Box::pin(async move {
            svc.skip(&cx, "M-1", skip(SkipReason::ManualSkip), None)
                .await
                .unwrap();
        })
    }));
    f.put_meet(1, "2026-10-20T10:02:00Z", "2026-10-20T10:12:00Z")
        .await;
    f.pump().await;
    let rec = f.pkg(REC).await;
    assert_eq!(rec.status, "purged");
    assert_eq!(rec.package_file_id, None, "nothing was attached");
    assert_eq!(f.files.bundle_count(), 0, "the bundle was purged");
    assert!(f.files.purged_ids().len() >= 2, "raw and bundle");
}

#[tokio::test]
async fn toolchain_unavailable_sets_waiting_and_sweep_retries() {
    let f = Fx::new().await;
    f.room().await;
    f.files
        .package_fail
        .lock()
        .unwrap()
        .push(FilesError::toolchain_unavailable());
    f.put_meet(1, "2026-10-20T10:02:00Z", "2026-10-20T10:12:00Z")
        .await;
    f.pump().await;
    let rec = f.pkg(REC).await;
    assert_eq!(rec.package_state, "waiting_toolchain");
    assert!(
        f.outbox(CAPTURE_FAILED).await.is_empty(),
        "no failure Inbox item"
    );
    assert_eq!(f.files.package_count(), 1);
    // Inside the hour the sweep leaves it.
    f.clock.advance(jiff::SignedDuration::from_mins(31));
    f.run_sweep().await;
    assert_eq!(f.files.package_count(), 1);
    assert_eq!(f.pkg(REC).await.package_state, "waiting_toolchain");
    // After the hour it tries again, and now the toolchain is there.
    f.clock.advance(jiff::SignedDuration::from_mins(31));
    f.run_sweep().await;
    assert_eq!(f.files.package_count(), 2);
    assert_eq!(f.pkg(REC).await.package_state, "ready");
}

#[tokio::test]
async fn sweep_purges_raw_after_due_and_retries_held() {
    let f = Fx::new().await;
    f.packaged_room().await;
    let raw = f.pkg(REC).await.file_id.unwrap();
    f.clock.advance(days(6));
    f.run_sweep().await;
    assert!(
        !f.files.purged_ids().contains(&raw),
        "not due before 7 days"
    );
    assert_eq!(f.pkg(REC).await.raw_purged_at, None);

    f.files.held.lock().unwrap().push(raw);
    f.clock
        .advance(days(1) + jiff::SignedDuration::from_mins(5));
    f.run_sweep().await;
    let rec = f.pkg(REC).await;
    assert_eq!(rec.raw_purged_at, None, "a Files hold keeps the raw file");
    assert!(rec.raw_purge_due_at.is_some(), "the obligation stays");
    assert_eq!(rec.raw_purge_next_at, Some(plus(f.now(), days(1))));

    f.files.held.lock().unwrap().clear();
    f.run_sweep().await;
    assert_eq!(
        f.pkg(REC).await.raw_purged_at,
        None,
        "tried again only tomorrow"
    );
    f.clock.advance(days(1));
    f.run_sweep().await;
    assert_eq!(f.pkg(REC).await.raw_purged_at, Some(f.now()));
    assert!(f.files.purged_ids().contains(&raw));
    assert_eq!(f.pkg(REC).await.package_state, "ready", "the bundle stays");
}

async fn ready() -> (Fx, Uuid, Uuid, Uuid) {
    let f = Fx::new().await;
    let (meeting, _) = f.packaged_room().await;
    let rec = f.pkg(REC).await;
    (
        f,
        meeting,
        rec.file_id.unwrap(),
        rec.package_file_id.unwrap(),
    )
}

#[tokio::test]
async fn skip_objection_retention_purge_bundle_and_raw() {
    // A skip.
    let (f, _, raw, bundle) = ready().await;
    f.svc
        .skip(
            &f.session(1, Role::Member),
            "M-1",
            skip(SkipReason::ManualSkip),
            None,
        )
        .await
        .unwrap();
    let purged = f.files.purged_ids();
    assert!(
        purged.contains(&raw) && purged.contains(&bundle),
        "{purged:?}"
    );
    assert_eq!(f.files.bundle_count(), 0);

    // An objection.
    let (f, _, raw, bundle) = ready().await;
    f.svc
        .skip(
            &f.session(1, Role::Member),
            "M-1",
            skip(SkipReason::Objection),
            None,
        )
        .await
        .unwrap();
    let purged = f.files.purged_ids();
    assert!(
        purged.contains(&raw) && purged.contains(&bundle),
        "{purged:?}"
    );

    // Retention.
    let (f, _, raw, bundle) = ready().await;
    f.clock.advance(days(400));
    f.expire_batch(10).await;
    let rec = f.pkg(REC).await;
    assert_eq!(rec.status, "purged");
    let purged = f.files.purged_ids();
    assert!(
        purged.contains(&raw) && purged.contains(&bundle),
        "{purged:?}"
    );
    assert_eq!(
        rec.package_purge_due_at, None,
        "the bundle obligation was paid"
    );
}

#[tokio::test]
async fn crash_after_files_publish_before_attach_then_retry_attaches_same_bundle() {
    let f = Fx::new().await;
    f.room().await;
    f.files
        .package_fail_after_publish
        .lock()
        .unwrap()
        .push(FilesError::Unavailable);
    f.put_meet(1, "2026-10-20T10:02:00Z", "2026-10-20T10:12:00Z")
        .await;
    f.pump().await;
    assert_eq!(
        f.pkg(REC).await.package_state,
        "processing",
        "published, not attached"
    );
    assert_eq!(f.files.bundle_count(), 1);
    // The job retries and finds the bundle Files already made.
    f.drain_jobs().await;
    let rec = f.pkg(REC).await;
    assert_eq!(rec.package_state, "ready");
    assert_eq!(f.files.bundle_count(), 1, "no second bundle");
    let bundle = f
        .files
        .bundles
        .lock()
        .unwrap()
        .values()
        .next()
        .cloned()
        .unwrap();
    assert_eq!(rec.package_file_id, Some(bundle.file_id));
}

#[tokio::test]
async fn unlinked_package_ledger_entry_purged_by_sweep_with_original_owner_after_merge() {
    let f = Fx::new().await;
    let (_, rec_id) = f.packaged_room().await;
    // The recording moves to another meeting (a merge); M-1 stays the owner in the ledger.
    let other = f
        .calendar_meeting("Fictional other room", "2026-10-20T12:00:00Z")
        .await;
    sqlx::query("UPDATE meetings.recording SET meeting_id = $2 WHERE id = $1")
        .bind(rec_id)
        .bind(other)
        .execute(f.test.admin())
        .await
        .unwrap();
    // A package of a generation no row holds: published in Files, never attached.
    let stale_ref = format!("media/v1/{rec_id}-g2");
    let bundle = f.files.preload_bundle("M-1", &stale_ref);
    sqlx::query(
        "INSERT INTO meetings.recording_ingest (recording_id, generation, kind, owner_meeting_id, \
           owner_ref, ingest_ref, package_ref, state, next_check_at, created_at, updated_at) \
         SELECT $1, 2, 'package', owner_meeting_id, 'M-1', $2, $2, 'open', $3, $3, $3 \
         FROM meetings.recording_ingest WHERE recording_id = $1 AND kind = 'raw'",
    )
    .bind(rec_id)
    .bind(&stale_ref)
    .bind(f.now())
    .execute(f.test.admin())
    .await
    .unwrap();
    f.run_sweep().await;
    assert!(
        f.files.purged_ids().contains(&bundle.file_id),
        "found under M-1 and purged"
    );
    assert_eq!(
        f.count_where(
            "recording_ingest",
            "kind = 'package' AND generation = 2 AND state = 'cleaned'"
        )
        .await,
        1
    );
    // The attached bundle of generation 1 is untouched.
    assert_eq!(f.pkg(REC).await.package_state, "ready");
}

#[tokio::test]
async fn raw_cleanup_and_owed_purges_wait_for_meeting_or_company_hold() {
    let (f, meeting, raw, bundle) = ready().await;
    f.privacy.held_ids.lock().unwrap().push(meeting);
    // Raw cleanup.
    f.clock.advance(days(8));
    f.run_sweep().await;
    let rec = f.pkg(REC).await;
    assert_eq!(rec.raw_purged_at, None);
    assert!(rec.raw_purge_due_at.is_some(), "the due time is kept");
    assert_eq!(
        rec.raw_purge_next_at,
        Some(plus(f.now(), days(1))),
        "re-checked daily"
    );
    assert!(!f.files.purged_ids().contains(&raw));
    assert!(
        f.privacy
            .asked
            .lock()
            .unwrap()
            .iter()
            .any(|a| a.contains(&meeting)),
        "the meeting id is asked about"
    );
    // A skip under a hold is refused (CC3 G4). The hold is lifted for the skip, with
    // Files down so the purges it owes stay owed (the raw file and the bundle), and placed
    // again: the sweep finds the hold and the purges wait.
    let holds = f.privacy.held_ids.lock().unwrap().clone();
    assert_eq!(
        f.svc
            .skip(
                &f.session(1, Role::Member),
                "M-1",
                skip(SkipReason::ManualSkip),
                None,
            )
            .await,
        Err(wrapt_meetings_api::MeetingsError::LegalHold)
    );
    f.privacy.held_ids.lock().unwrap().clear();
    *f.files.purge_failures.lock().unwrap() = 2;
    f.svc
        .skip(
            &f.session(1, Role::Member),
            "M-1",
            skip(SkipReason::ManualSkip),
            None,
        )
        .await
        .unwrap();
    *f.privacy.held_ids.lock().unwrap() = holds;
    let rec = f.pkg(REC).await;
    assert!(rec.purge_due_at.is_some() || rec.raw_purge_due_at.is_some());
    assert!(rec.package_purge_due_at.is_some());
    assert!(
        !f.files.purged_ids().contains(&bundle),
        "held: the bundle stays"
    );
    // Retention waits as well.
    f.clock.advance(days(400));
    f.run_sweep().await;
    assert!(!f.files.purged_ids().contains(&bundle));
    // The hold is released: a day later everything is paid.
    f.privacy.held_ids.lock().unwrap().clear();
    f.clock.advance(days(1));
    f.run_sweep().await;
    let purged = f.files.purged_ids();
    assert!(purged.contains(&bundle), "{purged:?}");
    assert_eq!(f.pkg(REC).await.package_purge_due_at, None);
}

#[tokio::test]
async fn acl_change_purge_delete_and_erasure_revoke_issued_grants() {
    // Delete and erasure arrive with G4 and reuse `recordings::revoke_media`.
    let (f, _, _, _) = ready().await;
    let prefix = f.pkg(REC).await.package_prefix.unwrap();
    let ada = f.session_with(1, Role::Member, &[DataClass::RecordingsPrivate]);
    // The owner makes the meeting private: every part prefix is revoked.
    let version = f.svc.get(&ada, "M-1").await.unwrap().row.version;
    f.svc
        .update_meeting(
            &ada,
            "M-1",
            PatchMeeting {
                visibility: Some(MeetingVisibility::Private),
                ..PatchMeeting::default()
            },
            Some(version),
        )
        .await
        .unwrap();
    assert_eq!(f.files.revoked_prefixes(), vec![prefix.clone()]);
    assert_eq!(
        f.count_where("meeting", "media_revoke_due_at IS NOT NULL")
            .await,
        0
    );

    // A failed call stays owed and the sweep retries it.
    *f.files.revoke_failures.lock().unwrap() = 1;
    let version = f.svc.get(&ada, "M-1").await.unwrap().row.version;
    f.svc
        .update_meeting(
            &ada,
            "M-1",
            PatchMeeting {
                visibility: Some(MeetingVisibility::Standard),
                ..PatchMeeting::default()
            },
            Some(version),
        )
        .await
        .unwrap();
    assert_eq!(
        f.files.revoked_prefixes().len(),
        1,
        "the second call failed"
    );
    assert_eq!(
        f.count_where("meeting", "media_revoke_due_at IS NOT NULL")
            .await,
        1
    );
    f.run_sweep().await;
    // The revocation job and the sweep both pay what is owed (a call may be made twice; Files
    // ends a grant once): nothing stays owed.
    let paid = f.files.revoked_prefixes().len();
    assert!(paid >= 2, "the job or the sweep paid it: {paid}");
    assert_eq!(
        f.count_where("meeting", "media_revoke_due_at IS NOT NULL")
            .await,
        0
    );

    // A skip revokes before the bytes go.
    f.svc
        .skip(&ada, "M-1", skip(SkipReason::ManualSkip), None)
        .await
        .unwrap();
    assert_eq!(f.files.revoked_prefixes().len(), paid + 1);

    // A retention purge revokes too.
    let (f, _, _, _) = ready().await;
    f.clock.advance(days(400));
    f.expire_batch(10).await;
    assert_eq!(f.files.revoked_prefixes().len(), 1);
}

#[tokio::test]
async fn second_recording_part_gets_its_own_package() {
    let f = Fx::new().await;
    f.room().await;
    f.put_meet(1, "2026-10-20T10:02:00Z", "2026-10-20T10:12:00Z")
        .await;
    f.put_meet(2, "2026-10-20T10:15:00Z", "2026-10-20T10:28:00Z")
        .await;
    f.pump().await;
    let (a, b) = (f.pkg(REC).await, f.pkg(REC2).await);
    assert_eq!(
        (a.package_state.as_str(), b.package_state.as_str()),
        ("ready", "ready")
    );
    assert_ne!(a.package_prefix, b.package_prefix);
    assert_eq!(f.files.bundle_count(), 2);
}

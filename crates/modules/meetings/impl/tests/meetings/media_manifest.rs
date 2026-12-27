//! The playback manifest and the clocks (CC3 plan D5, G2; plan-review fix M8).

use std::sync::{Arc, Mutex};

use uuid::Uuid;
use wrapt_core::principal::{DataClass, Role};
use wrapt_meetings::media::clock::{self, Playback};
use wrapt_meetings_api::MeetingVisibility;
use wrapt_meetings_api::MeetingsError;
use wrapt_meetings_api::dto::{MediaManifest, PatchMeeting};

use super::support::Fx;
use super::support::media::{REC, REC2};
use super::support::recordings::ts;

const HOUR: std::time::Duration = std::time::Duration::from_secs(4 * 60 * 60);

/// A room meeting with two packaged parts (10:02 to 10:12 and 10:15 to 10:28).
async fn two_parts() -> Fx {
    let f = Fx::new().await;
    f.room().await;
    f.put_meet(1, "2026-10-20T10:02:00Z", "2026-10-20T10:12:00Z")
        .await;
    f.put_meet(2, "2026-10-20T10:15:00Z", "2026-10-20T10:28:00Z")
        .await;
    f.pump().await;
    sqlx::query("UPDATE meetings.recording SET duration_ms = 600000 WHERE provider_ref = $1")
        .bind(REC)
        .execute(f.test.admin())
        .await
        .unwrap();
    sqlx::query("UPDATE meetings.recording SET duration_ms = 780000 WHERE provider_ref = $1")
        .bind(REC2)
        .execute(f.test.admin())
        .await
        .unwrap();
    f
}

async fn manifest(f: &Fx) -> MediaManifest {
    f.svc
        .media(&f.session(1, Role::Member), "M-1")
        .await
        .unwrap()
}

#[tokio::test]
async fn manifest_lists_parts_offsets_and_gaps() {
    let f = two_parts().await;
    let m = manifest(&f).await;
    let (a, b) = (f.pkg(REC).await, f.pkg(REC2).await);
    assert_eq!(m.meeting, "M-1");
    assert_eq!(m.parts.len(), 2);
    assert_eq!(
        (m.parts[0].recording_id, m.parts[1].recording_id),
        (a.id, b.id)
    );
    assert_eq!((m.parts[0].offset_ms, m.parts[0].duration_ms), (0, 600_000));
    assert_eq!(
        (m.parts[1].offset_ms, m.parts[1].duration_ms),
        (600_000, 780_000),
        "parts are back to back"
    );
    assert_eq!(m.duration_ms, 1_380_000);
    assert_eq!(m.gaps.len(), 1);
    assert_eq!(m.gaps[0].after_part, a.id);
    assert_eq!(m.gaps[0].from, ts("2026-10-20T10:12:00Z"));
    assert_eq!(m.gaps[0].to, ts("2026-10-20T10:15:00Z"));
    assert!(
        m.parts[0].hls.ends_with("/master.m3u8"),
        "{}",
        m.parts[0].hls
    );
    assert!(m.parts[0].hls.starts_with("/api/v1/media/g/"));
    assert!(
        m.parts[0]
            .thumbnails
            .as_deref()
            .unwrap()
            .ends_with("/thumbs.vtt")
    );
    assert!(
        m.parts[0]
            .waveform
            .as_deref()
            .unwrap()
            .ends_with("/peaks.json")
    );
    assert_ne!(m.parts[0].hls, m.parts[1].hls, "one grant per part");
    assert_eq!(m.sources[0].role, "primary");
    assert_eq!(m.sources[0].recording_id, a.id);
    assert_eq!(m.status.video, "ready");
    assert_eq!(m.status.audio, "ready");
    assert_eq!(
        m.timeline.as_deref(),
        Some("/api/v1/meetings/M-1/media/timeline.json")
    );
    assert_eq!(
        m.parts[1].captions[0].url,
        format!("/api/v1/meetings/M-1/media/captions.vtt?part={}", b.id)
    );
    assert!(m.expires_at.is_some());
    // The clocks carry the same parts.
    assert_eq!(m.clock.parts.len(), 2);
    assert_eq!(m.clock.parts[1].offset_ms, 600_000);
}

#[tokio::test]
async fn manifest_grant_per_part_prefix_with_4h_ttl() {
    let f = two_parts().await;
    manifest(&f).await;
    let grants = f.files.grants.lock().unwrap().clone();
    assert_eq!(grants.len(), 2);
    let (a, b) = (f.pkg(REC).await, f.pkg(REC2).await);
    let prefixes: Vec<&str> = grants.iter().map(|g| g.1.as_str()).collect();
    assert!(prefixes.contains(&a.package_prefix.as_deref().unwrap()));
    assert!(prefixes.contains(&b.package_prefix.as_deref().unwrap()));
    assert!(
        grants.iter().all(|g| g.0 == "M-1" && g.2 == HOUR),
        "{grants:?}"
    );
}

#[tokio::test]
async fn manifest_404_without_access_or_stored_recording() {
    let f = Fx::new().await;
    f.room().await;
    // No recording at all.
    assert_eq!(
        f.svc
            .media(&f.session(1, Role::Member), "M-1")
            .await
            .unwrap_err(),
        MeetingsError::NotFound
    );
    // A recording that is only discovered (not stored): classification waits.
    f.put_meet(1, "2026-10-20T10:02:00Z", "2026-10-20T10:12:00Z")
        .await;
    f.ingest_only().await;
    assert_eq!(f.pkg(REC).await.status, "discovered");
    assert_eq!(
        f.svc
            .media(&f.session(1, Role::Member), "M-1")
            .await
            .unwrap_err(),
        MeetingsError::NotFound
    );
    f.pump().await;
    // Someone who cannot see the meeting.
    assert_eq!(
        f.svc
            .media(&f.session(2, Role::Member), "M-1")
            .await
            .unwrap_err(),
        MeetingsError::NotFound
    );
    assert!(
        f.svc
            .media(&f.session(1, Role::Member), "M-1")
            .await
            .is_ok()
    );
    assert_eq!(
        f.svc
            .media(&f.session(1, Role::Member), "M-99")
            .await
            .unwrap_err(),
        MeetingsError::NotFound
    );
}

#[tokio::test]
async fn manifest_403_for_agent_principal() {
    let f = Fx::new().await;
    f.packaged_room().await;
    let agent = f.agent(1, &["meetings:read"], &[DataClass::RecordingsPrivate]);
    assert_eq!(
        f.svc.media(&agent, "M-1").await.unwrap_err(),
        MeetingsError::Forbidden
    );
    assert_eq!(
        f.svc.captions(&agent, "M-1", None).await.unwrap_err(),
        MeetingsError::Forbidden
    );
    assert_eq!(
        f.svc.media_timeline(&agent, "M-1").await.unwrap_err(),
        MeetingsError::Forbidden
    );
    assert!(
        f.files.grants.lock().unwrap().is_empty(),
        "no grant for an agent"
    );
}

#[tokio::test]
async fn manifest_audits_every_grant() {
    let f = two_parts().await;
    assert_eq!(f.audited("meetings.media_accessed", "M-1").await, 0);
    manifest(&f).await;
    assert_eq!(
        f.audited("meetings.media_accessed", "M-1").await,
        2,
        "one per part grant"
    );
    manifest(&f).await;
    assert_eq!(f.audited("meetings.media_accessed", "M-1").await, 4);
    let details: serde_json::Value = sqlx::query_scalar(
        "SELECT details FROM audit.entry WHERE action = 'meetings.media_accessed' LIMIT 1",
    )
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert!(details["recording_id"].is_string(), "{details}");
    assert!(
        !details.to_string().contains("/api/v1/media"),
        "the token is never audited"
    );
}

#[tokio::test]
async fn manifest_status_processing_before_ready() {
    let f = Fx::new().await;
    f.room().await;
    type Seen = Arc<Mutex<Option<(MediaManifest, Option<String>)>>>;
    let seen: Seen = Arc::default();
    let (svc, cx, out) = (f.svc.clone(), f.session(1, Role::Member), seen.clone());
    *f.files.package_during.lock().unwrap() = Some(Box::new(move || {
        Box::pin(async move {
            let m = svc.media(&cx, "M-1").await.unwrap();
            let detail = svc.get(&cx, "M-1").await.unwrap();
            *out.lock().unwrap() = Some((m, detail.media.map(|m| m.state)));
        })
    }));
    f.put_meet(1, "2026-10-20T10:02:00Z", "2026-10-20T10:12:00Z")
        .await;
    f.pump().await;
    let (m, state) = seen.lock().unwrap().take().expect("the hook ran");
    assert_eq!(m.status.video, "processing");
    assert!(m.parts.is_empty() && m.expires_at.is_none());
    assert_eq!(state.as_deref(), Some("processing"));
    assert!(f.files.grants.lock().unwrap().is_empty());
    let detail = f.svc.get(&f.session(1, Role::Member), "M-1").await.unwrap();
    assert_eq!(detail.media.unwrap().state, "ready");
}

#[tokio::test]
async fn detail_recording_view_has_package_state() {
    let f = Fx::new().await;
    f.packaged_room().await;
    let detail = f.svc.get(&f.session(1, Role::Member), "M-1").await.unwrap();
    assert_eq!(detail.recordings.len(), 1);
    assert_eq!(detail.recordings[0].package_state.as_deref(), Some("ready"));
    assert_eq!(detail.media.unwrap().state, "ready");
    // A skipped recording has no package state, and the meeting has no media.
    f.svc
        .skip(
            &f.session(1, Role::Member),
            "M-1",
            wrapt_meetings_api::dto::SkipRequest {
                reason: wrapt_meetings_api::SkipReason::ManualSkip,
                objector_participant_id: None,
            },
            None,
        )
        .await
        .unwrap();
    let detail = f.svc.get(&f.session(1, Role::Member), "M-1").await.unwrap();
    assert_eq!(detail.recordings[0].package_state, None);
    assert!(detail.media.is_none());
}

#[tokio::test]
async fn clock_maps_delayed_start_paused_parts_and_after_end() {
    // The transcript starts at 10:00:05; the first part starts at 10:00:30 (25 s later), the
    // second at 10:15:00 after a pause, and both run 10 minutes.
    let f = Fx::new().await;
    f.transcript_room().await;
    f.put_meet(2, "2026-10-20T10:15:00Z", "2026-10-20T10:25:00Z")
        .await;
    f.pump().await;
    sqlx::query("UPDATE meetings.recording SET duration_ms = 600000")
        .execute(f.test.admin())
        .await
        .unwrap();
    let m = manifest(&f).await;
    let anchor = ts("2026-10-20T10:00:05Z");
    assert_eq!(m.clock.transcript_started_at, Some(anchor));
    assert_eq!(m.clock.parts.len(), 2);
    assert_eq!(m.clock.parts[1].offset_ms, 600_000);

    let ms = |t: wrapt_core::Timestamp| i64::try_from(t.as_nanosecond() / 1_000_000).unwrap();
    let parts = clock::layout(
        &m.clock
            .parts
            .iter()
            .map(|p| (p.recording_id, ms(p.started_at), p.duration_ms))
            .collect::<Vec<_>>(),
    );
    let at = ms(anchor);
    // Before the first part: snaps to its start.
    assert_eq!(
        clock::transcript_to_playback(&parts, at, 0),
        Playback::Next(0)
    );
    // 25 s after the transcript start the recording begins.
    assert_eq!(
        clock::transcript_to_playback(&parts, at, 25_000),
        Playback::At(0)
    );
    assert_eq!(
        clock::transcript_to_playback(&parts, at, 85_000),
        Playback::At(60_000)
    );
    // In the pause (10:12:00 is 715 s after the anchor).
    assert_eq!(
        clock::transcript_to_playback(&parts, at, 715_000),
        Playback::Next(600_000)
    );
    // After the last part ended (10:25:00 is 1495 s after the anchor).
    assert_eq!(
        clock::transcript_to_playback(&parts, at, 1_600_000),
        Playback::NotInRecording
    );
}

#[tokio::test]
async fn manifest_chapters_in_both_clocks_and_captions_part_local() {
    let f = Fx::new().await;
    let id = f.transcript_room().await;
    // Transcript clock: 0 is 10:00:05, so the part (10:00:30) starts at 25 s.
    f.set_chapters(
        id,
        &[
            ("Intro", 0),
            ("Pricing", 35_000),
            ("After the end", 700_000),
        ],
    )
    .await;
    let m = manifest(&f).await;
    let by = |t: &str| m.chapters.iter().find(|c| c.title == t).unwrap().clone();
    assert_eq!(
        (by("Intro").start_ms, by("Intro").playback_ms),
        (0, Some(0)),
        "snaps to the part"
    );
    assert_eq!(
        (by("Pricing").start_ms, by("Pricing").playback_ms),
        (35_000, Some(10_000)),
        "transcript 35 s is 10:00:40, 10 s into the part"
    );
    assert_eq!(
        by("After the end").playback_ms,
        None,
        "after the recording: no play control"
    );
    assert_eq!(m.status.captions, "ready");

    // The captions of the part use part-local times: Cleo speaks at 10:00:40, 10 s in.
    let vtt = f
        .svc
        .captions(
            &f.session(1, Role::Member),
            "M-1",
            Some(m.parts[0].recording_id),
        )
        .await
        .unwrap();
    assert!(vtt.starts_with("WEBVTT"), "{vtt}");
    assert!(vtt.contains("00:00:10.000 --> 00:00:15.000"), "{vtt}");
    assert!(
        vtt.contains("<v Cleo Example>Then I will update the launch checklist.</v>"),
        "{vtt}"
    );
}

#[tokio::test]
async fn private_owner_still_reads_manifest_after_making_private() {
    let f = Fx::new().await;
    f.packaged_room().await;
    let ada = f.session_with(1, Role::Member, &[DataClass::RecordingsPrivate]);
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
    assert!(f.svc.media(&ada, "M-1").await.is_ok());
    // Without the class the private meeting's media is not found.
    assert_eq!(
        f.svc
            .media(&f.session(1, Role::Member), "M-1")
            .await
            .unwrap_err(),
        MeetingsError::NotFound
    );
    let _: Uuid = Uuid::nil();
}

/// MTG-FR-89: the transcript anchor and chapters of a note removed from Granola with its
/// content kept stay in the manifest.
#[tokio::test]
async fn manifest_keeps_chapters_of_a_note_removed_from_granola_with_content_kept() {
    let f = Fx::new().await;
    let id = f.transcript_room().await;
    f.set_chapters(id, &[("Pricing", 35_000)]).await;
    let before = manifest(&f).await;
    assert_eq!(before.chapters.len(), 1);
    sqlx::query("UPDATE meetings.capture SET status = 'removed', content_kept = true")
        .execute(f.test.admin())
        .await
        .unwrap();
    let after = manifest(&f).await;
    assert_eq!(after.chapters.len(), 1, "{:?}", after.chapters);
    assert_eq!(
        after.chapters[0].playback_ms,
        before.chapters[0].playback_ms
    );
}

#[tokio::test]
async fn manifest_grant_issued_after_an_acl_change_does_not_survive_revocation() {
    let f = two_parts().await;
    let ada = f.session_with(1, Role::Member, &[DataClass::RecordingsPrivate]);
    let version = f.svc.get(&ada, "M-1").await.unwrap().row.version;
    let meeting = f.svc.get(&ada, "M-1").await.unwrap().row.id;
    // Between the manifest's authorization and its grant calls, the owner makes the meeting
    // private, which revokes the grants.
    let (svc, cx, clock) = (f.svc.clone(), ada.clone(), f.clock.clone());
    wrapt_meetings::media::hooks::after_authorization(meeting, move || {
        Box::pin(async move {
            clock.advance(jiff::SignedDuration::from_secs(60));
            svc.update_meeting(
                &cx,
                "M-1",
                PatchMeeting {
                    visibility: Some(MeetingVisibility::Private),
                    ..PatchMeeting::default()
                },
                Some(version),
            )
            .await
            .unwrap();
        })
    });
    f.clock.advance(jiff::SignedDuration::from_secs(60));
    let _ = f.svc.media(&ada, "M-1").await;
    let issued = f.files.grant_issued.lock().unwrap().clone();
    let revoked = f.files.revoked_at.lock().unwrap().clone();
    assert!(!revoked.is_empty(), "the ACL change revoked the grants");
    for (prefix, as_of) in &issued {
        let at = revoked[prefix];
        assert!(
            *as_of < at,
            "a token issued as of {as_of} survives the revocation at {at}"
        );
    }
    assert!(
        !issued.is_empty(),
        "grants were requested with the authorization time"
    );
}

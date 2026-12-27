//! Captions and the speaker timeline, generated from the current transcript (CC3 plan D5, G2).

use wrapt_core::principal::{DataClass, Role};
use wrapt_meetings_api::MeetingVisibility;
use wrapt_meetings_api::dto::{PatchMeeting, PatchSpeaker, TranscriptQuery};

use super::support::Fx;

fn cues(vtt: &str) -> Vec<(String, Vec<String>)> {
    vtt.split("\n\n")
        .skip(1)
        .filter(|b| b.contains("-->"))
        .map(|b| {
            let mut lines = b.trim().lines();
            let timing = lines.next().unwrap().to_owned();
            let text: Vec<String> = lines.map(str::to_owned).collect();
            (timing, text)
        })
        .collect()
}

fn clock_ms(t: &str) -> i64 {
    let (hms, ms) = t.split_once('.').unwrap();
    let p: Vec<i64> = hms.split(':').map(|x| x.parse().unwrap()).collect();
    ((p[0] * 60 + p[1]) * 60 + p[2]) * 1000 + ms.parse::<i64>().unwrap()
}

#[tokio::test]
async fn captions_vtt_aligned_to_parts_with_voice_spans_and_cue_limits() {
    let f = Fx::new().await;
    f.transcript_room().await;
    let ada = f.session(1, Role::Member);
    let part = f.svc.media(&ada, "M-1").await.unwrap().parts[0].recording_id;
    // A long line: 120 words spread over 30 s, so it needs several cues.
    let long = (0..120)
        .map(|i| format!("word{i}"))
        .collect::<Vec<_>>()
        .join(" ");
    sqlx::query(
        "UPDATE meetings.transcript_segment SET text = $1, end_ms = start_ms + 30000 \
         WHERE text LIKE 'Then I will%'",
    )
    .bind(&long)
    .execute(f.test.admin())
    .await
    .unwrap();
    let vtt = f.svc.captions(&ada, "M-1", Some(part)).await.unwrap();
    assert!(vtt.starts_with("WEBVTT\n\n"), "{vtt}");
    let all = cues(&vtt);
    assert!(all.len() >= 4, "the long line is split: {vtt}");
    let mut last_start = -1;
    for (timing, text) in &all {
        let (a, b) = timing.split_once(" --> ").unwrap();
        let (start, end) = (clock_ms(a), clock_ms(b));
        assert!(
            end > start && end - start <= 7_000,
            "cue longer than 7 s: {timing}"
        );
        assert!(start >= last_start, "cues are in order");
        last_start = start;
        assert!(text.len() <= 2, "two lines at most: {text:?}");
        assert!(text[0].starts_with("<v ") && text.last().unwrap().ends_with("</v>"));
        for (i, line) in text.iter().enumerate() {
            let mut plain = line.as_str();
            if i == 0 {
                plain = plain.split_once('>').unwrap().1;
            }
            let plain = plain.trim_end_matches("</v>");
            assert!(
                plain.chars().count() <= 42,
                "{plain:?} is longer than 42 characters"
            );
        }
    }
    // Cue times are part-local: the first cue is at 10 s (10:00:40 against a part at 10:00:30).
    assert!(all[0].0.starts_with("00:00:10.000"), "{}", all[0].0);
    // Lines before the part started are not in its captions.
    assert!(!vtt.contains("pricing page by Friday"), "{vtt}");
    // The second line of the meeting, "Sounds good to me.", comes at 10:01:10, 40 s in.
    assert!(vtt.contains("Sounds good to me."));
}

#[tokio::test]
async fn captions_follow_speaker_rename() {
    let f = Fx::new().await;
    f.transcript_room().await;
    let ada = f.session(1, Role::Member);
    let transcript = f
        .svc
        .transcript(&ada, "M-1", TranscriptQuery::default())
        .await
        .unwrap();
    let anon = transcript
        .segments
        .iter()
        .find(|s| s.text == "Sounds good to me.")
        .unwrap()
        .speaker_id
        .unwrap();
    // Only an anonymous diarization label can be renamed.
    sqlx::query("UPDATE meetings.transcript_speaker SET rule = 'label', participant_id = NULL WHERE id = $1")
        .bind(anon)
        .execute(f.test.admin())
        .await
        .unwrap();
    let before = f.svc.captions(&ada, "M-1", None).await.unwrap();
    assert!(
        before.contains("<v Other participant>Sounds good to me.</v>"),
        "{before}"
    );
    f.svc
        .rename_speaker(
            &ada,
            "M-1",
            anon,
            PatchSpeaker {
                display_name: Some(Some("Pat Example".to_owned())),
            },
            None,
        )
        .await
        .unwrap();
    let after = f.svc.captions(&ada, "M-1", None).await.unwrap();
    assert!(
        after.contains("<v Pat Example>Sounds good to me.</v>"),
        "{after}"
    );
    let timeline = f.svc.media_timeline(&ada, "M-1").await.unwrap();
    assert!(timeline.speaking.iter().any(|s| s.speaker == "Pat Example"));
}

#[tokio::test]
async fn captions_and_timeline_empty_after_purge() {
    let f = Fx::new().await;
    f.transcript_room().await;
    let ada = f.session(1, Role::Member);
    sqlx::query("DELETE FROM meetings.transcript_segment")
        .execute(f.test.admin())
        .await
        .unwrap();
    let vtt = f.svc.captions(&ada, "M-1", None).await.unwrap();
    assert!(vtt.starts_with("WEBVTT") && !vtt.contains("-->"), "{vtt}");
    let timeline = f.svc.media_timeline(&ada, "M-1").await.unwrap();
    assert!(
        timeline.speaking.is_empty() && timeline.screen.is_empty() && timeline.presence.is_empty()
    );
    // A part that is not the meeting's is not found.
    let err = f
        .svc
        .captions(&ada, "M-1", Some(uuid::Uuid::now_v7()))
        .await
        .unwrap_err();
    assert_eq!(err, wrapt_meetings_api::MeetingsError::NotFound);
}

#[tokio::test]
async fn timeline_speaking_from_segments_and_empty_screen() {
    let f = Fx::new().await;
    f.transcript_room().await;
    let ada = f.session(1, Role::Member);
    let t = f.svc.media_timeline(&ada, "M-1").await.unwrap();
    // The part starts at 10:00:30: Cleo (10:00:40 to :45) is at 10 s, the unnamed speaker
    // (10:01:10 to :12) at 40 s. Lines that ended before the part are not on the timeline.
    let got: Vec<(i64, i64, &str)> = t
        .speaking
        .iter()
        .map(|s| (s.start_ms, s.end_ms, s.speaker.as_str()))
        .collect();
    assert_eq!(
        got,
        vec![
            (10_000, 15_000, "Cleo Example"),
            (40_000, 42_000, "Other participant"),
        ]
    );
    assert!(t.screen.is_empty() && t.presence.is_empty());
}

#[tokio::test]
async fn private_meeting_captions_access_audited() {
    let f = Fx::new().await;
    f.transcript_room().await;
    let ada = f.session_with(1, Role::Member, &[DataClass::RecordingsPrivate]);
    // An ordinary meeting is not audited for captions and the timeline.
    f.svc.captions(&ada, "M-1", None).await.unwrap();
    f.svc.media_timeline(&ada, "M-1").await.unwrap();
    assert_eq!(f.audited("meetings.media_accessed", "M-1").await, 0);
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
    f.svc.captions(&ada, "M-1", None).await.unwrap();
    f.svc.media_timeline(&ada, "M-1").await.unwrap();
    assert_eq!(f.audited("meetings.media_accessed", "M-1").await, 2);
    let kinds: Vec<serde_json::Value> = sqlx::query_scalar(
        "SELECT details->'kind' FROM audit.entry WHERE action = 'meetings.media_accessed' ORDER BY id",
    )
    .fetch_all(f.test.admin())
    .await
    .unwrap();
    assert_eq!(
        kinds,
        vec![serde_json::json!("captions"), serde_json::json!("timeline")]
    );
}

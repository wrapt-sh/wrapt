//! Transcript download as TXT, Markdown or WebVTT (CC3 plan D14, MTG-FR-28, MTG-FR-77).

use wrapt_core::principal::{DataClass, Role};
use wrapt_meetings_api::dto::{PatchMeeting, TranscriptQuery};
use wrapt_meetings_api::{MeetingVisibility, MeetingsError, TranscriptFormat};

use super::support::Fx;
use super::support::ai::growth_insights;
use super::support::notes::NoteSpec;

const ADA: u128 = 1;
const BEN: u128 = 2;
const DEV: u128 = 4;
const CLASS: &[DataClass] = &[DataClass::RecordingsPrivate];

fn hms(ms: i64) -> String {
    let s = ms / 1000;
    format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

fn vtt_stamp(ms: i64) -> String {
    format!("{}.{:03}", hms(ms), ms % 1000)
}

async fn growth() -> Fx {
    let f = Fx::new().await;
    f.process(&NoteSpec::growth("not_aaa", "evt-1"), growth_insights())
        .await;
    f
}

#[tokio::test]
async fn transcript_download_txt_md_vtt_with_names_and_times() {
    let f = growth().await;
    let ada = f.session(ADA, Role::Member);
    // The oracle: the transcript the reader sees.
    let window = f
        .svc
        .transcript(&ada, "M-1", TranscriptQuery::default())
        .await
        .unwrap();
    assert_eq!(window.segments.len(), 4);
    assert!(window.segments.iter().any(|s| s.speaker == "Ben Example"));
    assert!(
        window
            .segments
            .iter()
            .any(|s| s.speaker == "Other participant")
    );

    let txt = f
        .svc
        .transcript_download(&ada, "M-1", TranscriptFormat::Txt)
        .await
        .unwrap();
    assert_eq!(txt.filename, "M-1-transcript.txt");
    assert_eq!(txt.content_type, "text/plain; charset=utf-8");
    let want: String = window
        .segments
        .iter()
        .map(|s| format!("[{}] {}: {}\n", hms(s.start_ms), s.speaker, s.text))
        .collect();
    assert_eq!(txt.body, want);

    let md = f
        .svc
        .transcript_download(&ada, "M-1", TranscriptFormat::Md)
        .await
        .unwrap();
    assert_eq!(md.filename, "M-1-transcript.md");
    assert_eq!(md.content_type, "text/markdown; charset=utf-8");
    assert!(
        md.body.starts_with("# Fictional growth sync\n\n"),
        "{}",
        md.body
    );
    for s in &window.segments {
        let line = format!("**[{}] {}:** {}", hms(s.start_ms), s.speaker, s.text);
        assert!(md.body.contains(&line), "{line}\n{}", md.body);
    }

    let vtt = f
        .svc
        .transcript_download(&ada, "M-1", TranscriptFormat::Vtt)
        .await
        .unwrap();
    assert_eq!(vtt.filename, "M-1-transcript.vtt");
    assert_eq!(vtt.content_type, "text/vtt; charset=utf-8");
    assert!(vtt.body.starts_with("WEBVTT\n\n"));
    // Cue times are the transcript clock (not a recording part's), with voice spans by name.
    let first = &window.segments[0];
    assert!(
        vtt.body.contains(&format!(
            "{} --> {}\n<v Ada Example>Welcome everyone, let us start with the\npricing page.</v>",
            vtt_stamp(first.start_ms),
            vtt_stamp(first.end_ms)
        )),
        "{}",
        vtt.body
    );
    assert!(
        vtt.body
            .contains("<v Ben Example>I can ship the pricing page by Friday.</v>")
    );
    assert!(
        vtt.body
            .contains("<v Other participant>Sounds good to me.</v>")
    );

    // A speaker rename shows at once.
    let renamable = window.speakers.iter().find(|s| s.renamable).map(|s| s.id);
    if let Some(speaker) = renamable {
        f.svc
            .rename_speaker(
                &ada,
                "M-1",
                speaker,
                wrapt_meetings_api::dto::PatchSpeaker {
                    display_name: Some(Some("Casey Example".into())),
                },
                None,
            )
            .await
            .unwrap();
        let again = f
            .svc
            .transcript_download(&ada, "M-1", TranscriptFormat::Txt)
            .await
            .unwrap();
        assert!(again.body.contains("Casey Example"), "{}", again.body);
    }
}

#[tokio::test]
async fn download_audited_and_acl_checked() {
    let f = growth().await;
    let ada = f.session(ADA, Role::Member);
    // Every download is audited, standard meetings included; the entry names the format, never
    // the words.
    assert_eq!(f.audited("meetings.transcript.downloaded", "M-1").await, 0);
    f.svc
        .transcript_download(&ada, "M-1", TranscriptFormat::Txt)
        .await
        .unwrap();
    f.svc
        .transcript_download(&ada, "M-1", TranscriptFormat::Vtt)
        .await
        .unwrap();
    assert_eq!(f.audited("meetings.transcript.downloaded", "M-1").await, 2);
    let details: Vec<serde_json::Value> = sqlx::query_scalar(
        "SELECT details FROM audit.entry WHERE action = 'meetings.transcript.downloaded' ORDER BY id",
    )
    .fetch_all(f.test.admin())
    .await
    .unwrap();
    assert_eq!(details[0]["format"], "txt");
    assert_eq!(details[1]["format"], "vtt");
    assert!(!details[0].to_string().contains("pricing page"));

    // Agents are refused, as for the captions; nothing is audited for a refusal.
    let agent = f.agent(ADA, &["meetings:read"], &[]);
    assert_eq!(
        f.svc
            .transcript_download(&agent, "M-1", TranscriptFormat::Txt)
            .await
            .unwrap_err(),
        MeetingsError::Forbidden
    );
    // A key nobody can see, or none.
    assert_eq!(
        f.svc
            .transcript_download(&ada, "M-99", TranscriptFormat::Txt)
            .await
            .unwrap_err(),
        MeetingsError::NotFound
    );

    // A private meeting: a member who is not on it cannot tell it exists; the owner with the
    // class downloads it.
    f.svc
        .update_meeting(
            &f.session_with(ADA, Role::Member, CLASS),
            "M-1",
            PatchMeeting {
                visibility: Some(MeetingVisibility::Private),
                ..PatchMeeting::default()
            },
            None,
        )
        .await
        .unwrap();
    let before = f.audited("meetings.transcript.downloaded", "M-1").await;
    for who in [
        f.session(DEV, Role::Member),
        f.session_with(DEV, Role::Member, CLASS),
    ] {
        assert_eq!(
            f.svc
                .transcript_download(&who, "M-1", TranscriptFormat::Md)
                .await
                .unwrap_err(),
            MeetingsError::NotFound
        );
    }
    assert_eq!(
        f.svc
            .transcript_download(&f.session(BEN, Role::Member), "M-1", TranscriptFormat::Md)
            .await
            .unwrap_err(),
        MeetingsError::NotFound,
        "a participant without the class cannot read a private meeting"
    );
    assert_eq!(
        f.audited("meetings.transcript.downloaded", "M-1").await,
        before
    );
    f.svc
        .transcript_download(
            &f.session_with(ADA, Role::Member, CLASS),
            "M-1",
            TranscriptFormat::Md,
        )
        .await
        .unwrap();
    assert_eq!(
        f.audited("meetings.transcript.downloaded", "M-1").await,
        before + 1
    );

    // A meeting without a current transcript has nothing to download.
    let empty = f
        .calendar_meeting("Fictional planning", "2026-10-21T10:00:00Z")
        .await;
    let _ = empty;
    assert_eq!(
        f.svc
            .transcript_download(&ada, "M-2", TranscriptFormat::Txt)
            .await
            .unwrap_err(),
        MeetingsError::NotFound
    );
}

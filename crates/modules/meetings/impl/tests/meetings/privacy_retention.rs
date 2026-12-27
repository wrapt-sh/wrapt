//! Retention through the privacy sweeper (CC3 G4, plan D9): the six rules are `Sweeper` rules with
//! the handler; `expire` applies each rule's cutoff to each meeting's own window, skips meetings
//! held by their own id or by a company, and purges videos by their own windows.

use uuid::Uuid;
use wrapt_core::Timestamp;
use wrapt_privacy_api::{Enforcement, PrivacyHandler};

use super::support::Fx;
use super::support::ai::{growth_insights, quiet_insights};
use super::support::notes::NoteSpec;

fn months_before(f: &Fx, months: i32) -> Timestamp {
    Timestamp::from_jiff(
        f.now()
            .as_jiff()
            .to_zoned(jiff::tz::TimeZone::UTC)
            .checked_sub(jiff::Span::new().months(months))
            .unwrap()
            .timestamp(),
    )
}

/// Moves the meeting's end `months` into the past.
async fn age(f: &Fx, id: Uuid, months: i32) {
    sqlx::query(
        "UPDATE meetings.meeting SET actual_start = $2 - interval '30 minutes', actual_end = $2, \
           scheduled_start = $2 - interval '30 minutes', scheduled_end = $2 WHERE id = $1",
    )
    .bind(id)
    .bind(months_before(f, months))
    .execute(f.test.admin())
    .await
    .unwrap();
}

async fn purged(f: &Fx, id: Uuid) -> bool {
    sqlx::query_scalar("SELECT purged_at IS NOT NULL FROM meetings.meeting WHERE id = $1")
        .bind(id)
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

fn cutoffs(f: &Fx, windows: &[(&str, i32)]) -> wrapt_privacy_api::Cutoffs {
    let mut c = f.cutoffs();
    for (rule, months) in windows {
        c.before
            .insert((*rule).to_owned(), months_before(f, *months));
    }
    c
}

#[tokio::test]
async fn registry_rules_are_sweeper_with_handler() {
    let f = Fx::new().await;
    let entry = wrapt_meetings::privacy_entry(f.handler(), 180);
    assert!(entry.handler.is_some(), "the entry has a handler");
    assert!(entry.no_handler_reason.is_none());
    for (key, enforcement) in [
        ("meetings.transcripts", Enforcement::Sweeper),
        ("meetings.private_transcripts", Enforcement::Sweeper),
        ("meetings.candidate_transcripts", Enforcement::Sweeper),
        ("meetings.recordings", Enforcement::Sweeper),
        ("meetings.private_recordings", Enforcement::Sweeper),
        ("meetings.candidate_recordings", Enforcement::Sweeper),
        ("meetings.participant_after_purge", Enforcement::Sweeper),
        ("meetings.calendar_event", Enforcement::Sweeper),
        (
            "meetings.unmatched_recordings",
            Enforcement::ModuleJob(wrapt_meetings::RECORDINGS_SWEEP_KIND),
        ),
    ] {
        let rule = entry.retention.iter().find(|r| r.key == key).expect(key);
        assert_eq!(rule.enforcement, enforcement, "{key}");
    }
    assert_eq!(entry.retention.len(), 10);
    let default = |key: &str| {
        entry
            .retention
            .iter()
            .find(|r| r.key == key)
            .unwrap()
            .default
            .to_string()
    };
    assert_eq!(default("meetings.transcripts"), "36 months");
    assert_eq!(default("meetings.private_transcripts"), "36 months");
    assert_eq!(default("meetings.candidate_transcripts"), "6 months");
    assert_eq!(default("meetings.recordings"), "12 months");
    assert_eq!(default("meetings.private_recordings"), "90 days");
    assert_eq!(default("meetings.candidate_recordings"), "6 months");
    assert_eq!(default("meetings.calendar_event"), "180 days");
    assert_eq!(
        default("meetings.participant_after_purge"),
        "when the meeting content is purged"
    );
    // 0 days keeps the events: the rule has no window at all.
    let kept = wrapt_meetings::privacy_entry(f.handler(), 0);
    let rule = kept
        .retention
        .iter()
        .find(|r| r.key == "meetings.calendar_event")
        .unwrap();
    assert_eq!(rule.default, wrapt_privacy_api::Retention::Indefinite);
}

#[tokio::test]
async fn expire_applies_each_rule_cutoff_before_batch_limit() {
    let f = Fx::new().await;
    let standard = f
        .process(&NoteSpec::growth("not_std", "evt-1"), growth_insights())
        .await;
    let private = f
        .process(&NoteSpec::earlier("not_priv", "evt-2"), quiet_insights())
        .await;
    sqlx::query(
        "UPDATE meetings.meeting SET privacy = 'private', privacy_manual = true WHERE id = $1",
    )
    .bind(private)
    .execute(f.test.admin())
    .await
    .unwrap();
    age(&f, standard, 20).await;
    age(&f, private, 8).await;
    // The sweeper hands over a window per rule: private content is kept 6 months, standard 36.
    let cx = f.pcx(&[]);
    let c = cutoffs(
        &f,
        &[
            ("meetings.transcripts", 36),
            ("meetings.private_transcripts", 6),
        ],
    );
    let report = f.handler().expire(&cx, &c).await.unwrap();
    assert!(purged(&f, private).await, "private: 8 months old, window 6");
    assert!(
        !purged(&f, standard).await,
        "standard: 20 months old, window 36"
    );
    let deleted = |rule: &str| {
        report
            .entries
            .iter()
            .find(|e| e.rule == rule)
            .map(|e| e.deleted)
    };
    assert_eq!(deleted("meetings.private_transcripts"), Some(1));
    assert_eq!(deleted("meetings.transcripts"), Some(0), "the rule ran");
    assert_eq!(deleted("meetings.candidate_transcripts"), Some(0));

    // A candidate interview takes the shorter of its class window and the candidate window.
    sqlx::query("UPDATE meetings.meeting SET category = 'candidate' WHERE id = $1")
        .bind(standard)
        .execute(f.test.admin())
        .await
        .unwrap();
    let c = cutoffs(
        &f,
        &[
            ("meetings.transcripts", 36),
            ("meetings.candidate_transcripts", 18),
        ],
    );
    let report = f.handler().expire(&cx, &c).await.unwrap();
    assert!(purged(&f, standard).await);
    assert_eq!(
        report
            .entries
            .iter()
            .find(|e| e.rule == "meetings.candidate_transcripts")
            .map(|e| e.deleted),
        Some(1)
    );
}

#[tokio::test]
async fn expire_skips_meetings_held_by_id_or_company() {
    let f = Fx::new().await;
    let by_id = f
        .process(&NoteSpec::growth("not_a", "evt-1"), growth_insights())
        .await;
    let by_company = f
        .process(&NoteSpec::earlier("not_b", "evt-2"), quiet_insights())
        .await;
    let free = f.process(&NoteSpec::adhoc("not_c"), quiet_insights()).await;
    for id in [by_id, by_company, free] {
        age(&f, id, 40).await;
    }
    let company = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO meetings.meeting_company (meeting_id, company_ref, company_id, company_name) \
         VALUES ($1, 'C-9', $2, 'Northwind Example')",
    )
    .bind(by_company)
    .bind(company)
    .execute(f.test.admin())
    .await
    .unwrap();
    // A snapshot of the holds, as the sweeper takes it; the limit does not let held rows crowd
    // out the others.
    let mut c = f.cutoffs();
    c.holds = wrapt_privacy_api::LegalHolds::new([by_id, company]);
    let done = wrapt_meetings::expire_with(&f.deps, &f.cx(), &c, 1)
        .await
        .unwrap();
    assert_eq!(done.meetings_total(), 1);
    assert!(purged(&f, free).await);
    assert!(!purged(&f, by_id).await, "held by its own id");
    assert!(!purged(&f, by_company).await, "held through its company");
    // The hold is released: the next run takes them.
    c.holds = wrapt_privacy_api::LegalHolds::empty();
    wrapt_meetings::expire_with(&f.deps, &f.cx(), &c, 10)
        .await
        .unwrap();
    assert!(purged(&f, by_id).await && purged(&f, by_company).await);
}

#[tokio::test]
async fn expire_recordings_by_their_own_windows() {
    let f = Fx::new().await;
    // Four meetings with one stored video each; the content stays out of it (no note).
    let mut ids = Vec::new();
    for (n, title) in ["standard", "private", "candidate", "young"]
        .into_iter()
        .enumerate()
    {
        let id = f.calendar_meeting(title, "2026-10-20T10:00:00Z").await;
        ids.push(id);
        let _ = n;
    }
    sqlx::query(
        "UPDATE meetings.meeting SET privacy = 'private', privacy_manual = true WHERE id = $1",
    )
    .bind(ids[1])
    .execute(f.test.admin())
    .await
    .unwrap();
    sqlx::query("UPDATE meetings.meeting SET category = 'candidate' WHERE id = $1")
        .bind(ids[2])
        .execute(f.test.admin())
        .await
        .unwrap();
    // 13 months (past 12), 4 months (past 90 days), 7 months (past the candidate 6), 2 months.
    let ended = [
        months_before(&f, 13),
        months_before(&f, 4),
        months_before(&f, 7),
        months_before(&f, 2),
    ];
    let mut recs = Vec::new();
    for (i, id) in ids.iter().enumerate() {
        let n = u32::try_from(i + 1).unwrap();
        recs.push(
            f.insert_recording(
                *id,
                n,
                "stored",
                Some(Uuid::now_v7()),
                &ended[i].to_string(),
            )
            .await,
        );
    }
    let c = f.cutoffs();
    // Private recordings: 90 days; the 2-month-old standard one is inside every window.
    let report = f.handler().expire(&f.pcx(&[]), &c).await.unwrap();
    let status = |id: Uuid| {
        let f = &f;
        async move {
            sqlx::query_scalar::<_, String>("SELECT status FROM meetings.recording WHERE id = $1")
                .bind(id)
                .fetch_one(f.test.admin())
                .await
                .unwrap()
        }
    };
    assert_eq!(status(recs[0]).await, "purged", "standard: 13 months > 12");
    assert_eq!(
        status(recs[1]).await,
        "purged",
        "private: 4 months > 90 days"
    );
    assert_eq!(status(recs[2]).await, "purged", "candidate: 7 months > 6");
    assert_eq!(
        status(recs[3]).await,
        "stored",
        "2 months is inside every window"
    );
    for rule in [
        "meetings.recordings",
        "meetings.private_recordings",
        "meetings.candidate_recordings",
    ] {
        assert_eq!(
            report
                .entries
                .iter()
                .find(|e| e.rule == rule)
                .map(|e| e.deleted),
            Some(1),
            "{rule}: {report:?}"
        );
    }
    let reason: Option<String> =
        sqlx::query_scalar("SELECT purge_reason FROM meetings.recording WHERE id = $1")
            .bind(recs[0])
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(
        reason.as_deref(),
        Some("retention"),
        "such a video never comes back"
    );
}

//! Meetings' side of undoing a merge (ADR-0126 section 8, OD4 a, plan DR5c part 2): when a
//! Directory merge is undone, Meetings puts back the participants and company links its own
//! re-point moved, only the ones still as the merge left them; a row edited, moved or deleted after
//! the merge stays and is recorded as kept in `meetings.merge_move.undo_outcome`. The consumer
//! `meetings.directory_unmerged` and the reconciler `meetings.directory_unmerged_reconcile` do it,
//! idempotently by the log row. Needs `WRAPT_TEST_DATABASE_URL`.

use uuid::Uuid;
use wrapt_plugins_api::PluginState;
use wrapt_projects_api::DEFAULT_PROJECT_ID;

use crate::merge::{W, force_state, world};
use crate::merge_plugins::{redeliver, run_jobs, trim_events_past};
use crate::support::MAYA;

const VIA: &str = r#"{"kind":"test"}"#;

/// A private meeting (the match job keeps the links of a private meeting, so the rows under test
/// are the ones the merge and its undo wrote).
pub(crate) async fn meeting(w: &W, number: i64) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO meetings.meeting (id, number, created_by, updated_by, created_via, \
           updated_via, title, created_from, project_id, privacy, privacy_manual) \
         VALUES ($1, $2, $3, $3, $4::jsonb, $4::jsonb, 'Kestrel sync', 'calendar', $5, \
           'private', true)",
    )
    .bind(id)
    .bind(number)
    .bind(MAYA.as_uuid())
    .bind(VIA)
    .bind(DEFAULT_PROJECT_ID)
    .execute(w.t.test.admin())
    .await
    .unwrap();
    id
}

/// A company link of `meeting`.
async fn link(
    w: &W,
    meeting: Uuid,
    company: (&str, Uuid, &str),
    relationship: Option<&str>,
    primary: bool,
    participants: i32,
) {
    sqlx::query(
        "INSERT INTO meetings.meeting_company \
           (meeting_id, company_ref, company_id, company_name, relationship, is_primary, \
            participants) VALUES ($1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(meeting)
    .bind(company.0)
    .bind(company.1)
    .bind(company.2)
    .bind(relationship)
    .bind(primary)
    .bind(participants)
    .execute(w.t.test.admin())
    .await
    .unwrap();
}

pub(crate) async fn participant(w: &W, meeting: Uuid, person_ref: &str) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO meetings.participant (id, meeting_id, display_name, internal, person_ref) \
         VALUES ($1, $2, 'Wes Webonly', false, $3)",
    )
    .bind(id)
    .bind(meeting)
    .bind(person_ref)
    .execute(w.t.test.admin())
    .await
    .unwrap();
    id
}

pub(crate) async fn key_of(w: &W, id: Uuid) -> String {
    sqlx::query_scalar("SELECT prefix || '-' || number FROM graph.entity WHERE id = $1")
        .bind(id)
        .fetch_one(w.t.test.admin())
        .await
        .unwrap()
}

/// Every company link and participant of `meetings`, as sorted text (the log, the versions and the
/// feed's counters are left out: an undo bumps them).
async fn state(w: &W, meetings: &[Uuid]) -> Vec<String> {
    let mut rows: Vec<String> = sqlx::query_scalar(
        "SELECT 'link ' || to_jsonb(c)::text FROM meetings.meeting_company c \
           WHERE meeting_id = ANY($1) \
         UNION ALL \
         SELECT 'participant ' || (to_jsonb(p) - 'person_name')::text \
           FROM meetings.participant p WHERE meeting_id = ANY($1)",
    )
    .bind(meetings)
    .fetch_all(w.t.test.admin())
    .await
    .unwrap();
    rows.sort();
    rows
}

/// The log of a merge: `(table, row id, action, outcome)`, sorted.
async fn outcomes(w: &W, record: Uuid) -> Vec<(String, String, String, Option<String>)> {
    sqlx::query_as(
        "SELECT table_name, row_id, action, undo_outcome FROM meetings.merge_move \
         WHERE merge_record_id = $1 ORDER BY table_name, row_id, action",
    )
    .bind(record)
    .fetch_all(w.t.test.admin())
    .await
    .unwrap()
}

fn outcome(
    list: &[(String, String, String, Option<String>)],
    table: &str,
    row: &str,
    action: &str,
) -> Option<String> {
    list.iter()
        .find(|(t, r, a, _)| t == table && r == row && a == action)
        .and_then(|(_, _, _, o)| o.clone())
}

async fn undone_rows(w: &W, record: Uuid) -> i64 {
    w.count(&format!(
        "SELECT count(*) FROM meetings.merge_move \
         WHERE merge_record_id = '{record}' AND undone_at IS NOT NULL"
    ))
    .await
}

/// Two companies and the meetings they are linked in: one where only the loser is linked
/// (re-pointed), one where both are (folded, the participants summed), one where only the survivor
/// is (the merge never visits it).
struct Setup {
    loser: (String, Uuid),
    survivor: (String, Uuid),
    meetings: Vec<Uuid>,
    only_loser: Uuid,
    both: Uuid,
    only_survivor: Uuid,
}

async fn setup(w: &W, tag: &str, base: i64) -> Setup {
    let (lk, l) = w
        .company(&format!("Alpha {tag}"), &format!("alpha-{tag}.example"))
        .await;
    let (sk, s) = w
        .company(&format!("Beta {tag}"), &format!("beta-{tag}.example"))
        .await;
    let (a, b, c) = (
        meeting(w, base).await,
        meeting(w, base + 1).await,
        meeting(w, base + 2).await,
    );
    let (ln, sn) = (format!("Alpha {tag}"), format!("Beta {tag}"));
    link(w, a, (&lk, l, &ln), Some("customer"), true, 2).await;
    link(w, b, (&lk, l, &ln), None, false, 2).await;
    link(w, b, (&sk, s, &sn), Some("prospect"), true, 3).await;
    sqlx::query(
        "INSERT INTO meetings.meeting_company (meeting_id, company_ref, company_id, \
           company_name, relationship, is_primary, participants) \
         VALUES ($1, $2, NULL, $3, NULL, false, 1)",
    )
    .bind(c)
    .bind(&sk)
    .bind(&sn)
    .execute(w.t.test.admin())
    .await
    .unwrap();
    Setup {
        loser: (lk, l),
        survivor: (sk, s),
        meetings: vec![a, b, c],
        only_loser: a,
        both: b,
        only_survivor: c,
    }
}

impl Setup {
    /// Merges the loser into the survivor and lets Meetings apply it.
    async fn merge(&self, w: &W) -> Uuid {
        let done = w
            .merges()
            .merge_organization(&w.admin, self.loser.1, self.survivor.1)
            .await
            .unwrap();
        w.drain().await;
        run_jobs(w).await;
        done.merge_record
    }
}

/// Undoes the merge and lets Meetings restore.
async fn unmerge(w: &W, record: Uuid) {
    w.merges().unmerge(&w.admin, record).await.unwrap();
    w.drain().await;
    run_jobs(w).await;
}

/// A company and a person merge, undone: every row of Meetings for both records is as it was before
/// the merge, the summed participants of a fold split back exactly, and every log row is marked.
#[tokio::test]
async fn unmerge_round_trip_meetings() {
    let w = world().await;
    let s = setup(&w, "rt", 9201).await;
    // A person merge: a participant keyed by the loser's person key.
    let (_, person_survivor) = w.person("Sam Survivor", "sam@rt-mtg.example").await;
    let person_loser = w.web_person("web-analytics", "wes@rt-mtg.example").await;
    let (loser_key, survivor_key) = (
        key_of(&w, person_loser).await,
        key_of(&w, person_survivor).await,
    );
    let pm = meeting(&w, 9210).await;
    let participant = participant(&w, pm, &loser_key).await;
    let mut all = s.meetings.clone();
    all.push(pm);
    let before = state(&w, &all).await;

    let company_record = s.merge(&w).await;
    let done = w
        .merges()
        .merge_person(&w.admin, person_loser, person_survivor)
        .await
        .unwrap();
    w.drain().await;
    run_jobs(&w).await;
    let merged = state(&w, &all).await;
    assert_ne!(merged, before);
    // The fold summed the participants of the two links (2 + 3).
    let sum: i32 = sqlx::query_scalar(
        "SELECT participants FROM meetings.meeting_company WHERE meeting_id = $1 AND company_ref = $2",
    )
    .bind(s.both)
    .bind(&s.survivor.0)
    .fetch_one(w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(sum, 5);
    let person_ref: String =
        sqlx::query_scalar("SELECT person_ref FROM meetings.participant WHERE id = $1")
            .bind(participant)
            .fetch_one(w.t.test.admin())
            .await
            .unwrap();
    assert_eq!(person_ref, survivor_key);

    unmerge(&w, company_record).await;
    unmerge(&w, done.merge_record).await;
    assert_eq!(state(&w, &all).await, before);
    for record in [company_record, done.merge_record] {
        let log = outcomes(&w, record).await;
        assert!(!log.is_empty());
        assert!(
            log.iter().all(|(.., o)| o.as_deref() == Some("restored")),
            "{log:?}"
        );
        assert_eq!(
            undone_rows(&w, record).await,
            i64::try_from(log.len()).unwrap()
        );
    }
}

/// A link or participant edited after the merge keeps the later state and is recorded as kept
/// (`kept_changed`). A folded link whose survivor row was
/// edited stays folded: the loser's row does not come back beside the edited sum.
#[tokio::test]
async fn meetings_undo_keeps_edit_made_after_merge() {
    let w = world().await;
    let s = setup(&w, "ed", 9220).await;
    let (_, person_survivor) = w.person("Sam Survivor", "sam@ed-mtg.example").await;
    let person_loser = w.web_person("web-analytics", "wes@ed-mtg.example").await;
    let loser_key = key_of(&w, person_loser).await;
    let pm = meeting(&w, 9230).await;
    let moved_participant = participant(&w, pm, &loser_key).await;
    let before_fold = state(&w, &[s.both]).await;

    let record = s.merge(&w).await;
    let done = w
        .merges()
        .merge_person(&w.admin, person_loser, person_survivor)
        .await
        .unwrap();
    w.drain().await;
    run_jobs(&w).await;

    // After the merge: the re-pointed link gets another company id, the folded sum is edited, the
    // participant is moved to another person.
    let other = Uuid::now_v7();
    sqlx::query("UPDATE meetings.meeting_company SET company_id = $2 WHERE meeting_id = $1")
        .bind(s.only_loser)
        .bind(other)
        .execute(w.t.test.admin())
        .await
        .unwrap();
    sqlx::query(
        "UPDATE meetings.meeting_company SET participants = 9 \
         WHERE meeting_id = $1 AND company_ref = $2",
    )
    .bind(s.both)
    .bind(&s.survivor.0)
    .execute(w.t.test.admin())
    .await
    .unwrap();
    sqlx::query("UPDATE meetings.participant SET person_ref = 'P-999' WHERE id = $1")
        .bind(moved_participant)
        .execute(w.t.test.admin())
        .await
        .unwrap();
    let edited = state(&w, &[s.only_loser, s.both, pm]).await;

    unmerge(&w, record).await;
    unmerge(&w, done.merge_record).await;

    // Nothing the edits touched came back; the untouched `completed` link was restored.
    assert_eq!(state(&w, &[s.only_loser, s.both, pm]).await, edited);
    let log = outcomes(&w, record).await;
    assert_eq!(
        outcome(&log, "meeting_company", &s.loser.0, "repointed").as_deref(),
        Some("kept_changed"),
        "{log:?}"
    );
    assert_eq!(
        outcome(
            &log,
            "meeting_company",
            &format!("{}+{}", s.survivor.0, s.loser.0),
            "coalesced"
        )
        .as_deref(),
        Some("kept_changed"),
        "{log:?}"
    );
    let plog = outcomes(&w, done.merge_record).await;
    assert_eq!(
        outcome(
            &plog,
            "participant",
            &moved_participant.to_string(),
            "repointed"
        )
        .as_deref(),
        Some("kept_changed"),
        "{plog:?}"
    );
    // A meeting the merge never touched is left alone.
    let only_survivor: Option<Uuid> =
        sqlx::query_scalar("SELECT company_id FROM meetings.meeting_company WHERE meeting_id = $1")
            .bind(s.only_survivor)
            .fetch_one(w.t.test.admin())
            .await
            .unwrap();
    assert_eq!(only_survivor, None);
    assert_ne!(edited, before_fold);
}

/// A link deleted after the merge is not brought back: it is recorded as kept (`kept_deleted`).
#[tokio::test]
async fn meetings_undo_keeps_row_deleted_after_merge() {
    let w = world().await;
    let s = setup(&w, "de", 9240).await;
    let (_, person_survivor) = w.person("Sam Survivor", "sam@de-mtg.example").await;
    let person_loser = w.web_person("web-analytics", "wes@de-mtg.example").await;
    let loser_key = key_of(&w, person_loser).await;
    let pm = meeting(&w, 9250).await;
    let gone_participant = participant(&w, pm, &loser_key).await;
    let record = s.merge(&w).await;
    let done = w
        .merges()
        .merge_person(&w.admin, person_loser, person_survivor)
        .await
        .unwrap();
    w.drain().await;
    run_jobs(&w).await;

    sqlx::query("DELETE FROM meetings.meeting_company WHERE meeting_id = ANY($1)")
        .bind([s.only_loser, s.both])
        .execute(w.t.test.admin())
        .await
        .unwrap();
    sqlx::query("DELETE FROM meetings.participant WHERE id = $1")
        .bind(gone_participant)
        .execute(w.t.test.admin())
        .await
        .unwrap();

    unmerge(&w, record).await;
    unmerge(&w, done.merge_record).await;

    assert_eq!(
        w.count(&format!(
            "SELECT count(*) FROM meetings.meeting_company \
             WHERE meeting_id = ANY('{{{},{}}}'::uuid[])",
            s.only_loser, s.both
        ))
        .await,
        0,
        "nothing was brought back"
    );
    assert_eq!(
        w.count(&format!(
            "SELECT count(*) FROM meetings.participant WHERE id = '{gone_participant}'"
        ))
        .await,
        0
    );
    let log = outcomes(&w, record).await;
    for (row, action) in [
        (s.loser.0.clone(), "repointed"),
        (format!("{}+{}", s.survivor.0, s.loser.0), "coalesced"),
        (s.loser.0.clone(), "deleted"),
    ] {
        assert_eq!(
            outcome(&log, "meeting_company", &row, action).as_deref(),
            Some("kept_deleted"),
            "{row} {action}: {log:?}"
        );
    }
    let plog = outcomes(&w, done.merge_record).await;
    assert_eq!(
        outcome(
            &plog,
            "participant",
            &gone_participant.to_string(),
            "repointed"
        )
        .as_deref(),
        Some("kept_deleted"),
        "{plog:?}"
    );
}

/// Meetings is off through the undo and the events are trimmed past its cursor: when it is enabled
/// again the reconciler restores.
#[tokio::test]
async fn meetings_unmerge_after_events_expired() {
    let w = world().await;
    let s = setup(&w, "ex", 9260).await;
    let before = state(&w, &s.meetings).await;
    let record = s.merge(&w).await;
    force_state(&w.t, "meetings", PluginState::Disabled).await;
    w.merges().unmerge(&w.admin, record).await.unwrap();
    let report = w.drain().await;
    assert_eq!(
        report
            .handled
            .get("meetings.directory_unmerged")
            .copied()
            .unwrap_or(0),
        0,
        "{report:?}"
    );
    trim_events_past(&w, "meetings.directory_unmerged").await;
    assert_eq!(
        w.events("directory.organization.unmerged").await,
        0,
        "trimmed"
    );

    force_state(&w.t, "meetings", PluginState::Enabled).await;
    let p = &w.t.app.platform;
    wrapt_app::modules::meetings::request_directory_unmerged(p, p.clock.now())
        .await
        .unwrap();
    assert_eq!(
        w.count(
            "SELECT count(*) FROM jobs.job WHERE kind = 'meetings.directory_unmerged_reconcile'"
        )
        .await,
        1,
        "the enable step queues a reconciliation"
    );
    assert_eq!(undone_rows(&w, record).await, 0);
    let progress = wrapt_app::modules::meetings::directory_unmerged(p)
        .run(&w.cx, 0)
        .await
        .unwrap();
    assert_eq!(progress.applied, 1, "{progress:?}");
    run_jobs(&w).await;
    assert_eq!(state(&w, &s.meetings).await, before);
    let again = wrapt_app::modules::meetings::directory_unmerged(p)
        .run(&w.cx, 0)
        .await
        .unwrap();
    assert_eq!(again.applied, 0, "{again:?}");
}

/// The event delivered again and the reconciler after it restore once: the same rows, the same
/// versions, no second `meetings.meeting.updated`.
#[tokio::test]
async fn meetings_unmerge_is_idempotent() {
    let w = world().await;
    let s = setup(&w, "id", 9270).await;
    let before = state(&w, &s.meetings).await;
    let record = s.merge(&w).await;
    unmerge(&w, record).await;
    assert_eq!(state(&w, &s.meetings).await, before);
    let versions = |w: &W| {
        let pool = w.t.test.admin().clone();
        let meetings = s.meetings.clone();
        async move {
            sqlx::query_scalar::<_, i64>(
                "SELECT sum(version)::bigint FROM meetings.meeting WHERE id = ANY($1)",
            )
            .bind(&meetings)
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    let version = versions(&w).await;
    let updated = w.events("meetings.meeting.updated").await;
    let log = outcomes(&w, record).await;

    redeliver(&w, "meetings.directory_unmerged", "meetings").await;
    let report = w.drain().await;
    assert_eq!(
        report.handled["meetings.directory_unmerged"], 1,
        "{report:?}"
    );
    run_jobs(&w).await;
    let p = &w.t.app.platform;
    let progress = wrapt_app::modules::meetings::directory_unmerged(p)
        .run(&w.cx, 0)
        .await
        .unwrap();
    assert_eq!(progress.applied, 0, "{progress:?}");
    run_jobs(&w).await;

    assert_eq!(state(&w, &s.meetings).await, before);
    assert_eq!(versions(&w).await, version);
    assert_eq!(w.events("meetings.meeting.updated").await, updated);
    assert_eq!(outcomes(&w, record).await, log);
}

/// Meetings is off through the merge and its undo: when it comes back, the consumer and the
/// reconciler apply nothing (the record is undone) and no row is logged.
#[tokio::test]
async fn meetings_merge_skips_an_undone_merge() {
    let w = world().await;
    let s = setup(&w, "sk", 9280).await;
    let before = state(&w, &s.meetings).await;
    w.drain().await;
    force_state(&w.t, "meetings", PluginState::Disabled).await;
    let done = w
        .merges()
        .merge_organization(&w.admin, s.loser.1, s.survivor.1)
        .await
        .unwrap();
    w.merges()
        .unmerge(&w.admin, done.merge_record)
        .await
        .unwrap();
    w.drain().await;

    force_state(&w.t, "meetings", PluginState::Enabled).await;
    let report = w.drain().await;
    assert!(report.parked.values().all(|n| *n == 0), "{report:?}");
    run_jobs(&w).await;
    let p = &w.t.app.platform;
    let progress = wrapt_app::modules::meetings::directory_merged(p)
        .run(&w.cx, 0)
        .await
        .unwrap();
    assert_eq!(progress.applied, 0, "{progress:?}");
    run_jobs(&w).await;
    assert_eq!(w.count("SELECT count(*) FROM meetings.merge_move").await, 0);
    assert_eq!(state(&w, &s.meetings).await, before);
}

/// The log is gone (the plugin's purge or an erasure removed it): the undo succeeds, Meetings
/// restores nothing and nothing fails.
#[tokio::test]
async fn meetings_unmerge_with_purged_log_restores_nothing() {
    let w = world().await;
    let s = setup(&w, "pg", 9290).await;
    let record = s.merge(&w).await;
    let merged = state(&w, &s.meetings).await;
    sqlx::query("DELETE FROM meetings.merge_move")
        .execute(w.t.test.admin())
        .await
        .unwrap();

    w.merges().unmerge(&w.admin, record).await.unwrap();
    let report = w.drain().await;
    assert!(report.parked.values().all(|n| *n == 0), "{report:?}");
    run_jobs(&w).await;
    let p = &w.t.app.platform;
    let progress = wrapt_app::modules::meetings::directory_unmerged(p)
        .run(&w.cx, 0)
        .await
        .unwrap();
    assert_eq!(progress.applied, 0, "{progress:?}");
    assert_eq!(state(&w, &s.meetings).await, merged);
    assert_eq!(w.count("SELECT count(*) FROM meetings.merge_move").await, 0);
}

/// A fold logged by the previous release keys the `coalesced` row by the survivor's ref alone; the
/// undo reads both forms.
#[tokio::test]
async fn meetings_undo_reads_both_coalesced_row_forms() {
    let w = world().await;
    let s = setup(&w, "bf", 9300).await;
    let before = state(&w, &s.meetings).await;
    let record = s.merge(&w).await;
    let rewritten = sqlx::query(
        "UPDATE meetings.merge_move SET row_id = split_part(row_id, '+', 1) \
         WHERE merge_record_id = $1 AND action = 'coalesced'",
    )
    .bind(record)
    .execute(w.t.test.admin())
    .await
    .unwrap()
    .rows_affected();
    assert_eq!(rewritten, 1);
    unmerge(&w, record).await;
    assert_eq!(state(&w, &s.meetings).await, before);
    let log = outcomes(&w, record).await;
    assert_eq!(
        outcome(&log, "meeting_company", &s.survivor.0, "coalesced").as_deref(),
        Some("restored"),
        "{log:?}"
    );
}

/// Two companies merged into one survivor in two merges, both in one meeting: undone latest first,
/// the link ends as before both merges; undone earliest first, the survivor row no longer equals
/// what the first merge left, so it stays and is recorded as kept.
#[tokio::test]
async fn two_folds_into_one_survivor_unwind_in_order() {
    for latest_first in [true, false] {
        let w = world().await;
        let (ak, a) = w.company("Alpha Two", "alpha-two.example").await;
        let (bk, b) = w.company("Bravo Two", "bravo-two.example").await;
        let (sk, s) = w.company("Sierra Two", "sierra-two.example").await;
        let m = meeting(&w, 9310).await;
        link(&w, m, (&ak, a, "Alpha Two"), None, false, 2).await;
        link(&w, m, (&bk, b, "Bravo Two"), Some("partner"), false, 3).await;
        link(&w, m, (&sk, s, "Sierra Two"), Some("customer"), true, 4).await;
        let before = state(&w, &[m]).await;

        let r1 = w
            .merges()
            .merge_organization(&w.admin, a, s)
            .await
            .unwrap()
            .merge_record;
        w.drain().await;
        run_jobs(&w).await;
        let after_first = state(&w, &[m]).await;
        let r2 = w
            .merges()
            .merge_organization(&w.admin, b, s)
            .await
            .unwrap()
            .merge_record;
        w.drain().await;
        run_jobs(&w).await;
        let participants: i32 = sqlx::query_scalar(
            "SELECT participants FROM meetings.meeting_company \
             WHERE meeting_id = $1 AND company_ref = $2",
        )
        .bind(m)
        .bind(&sk)
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
        assert_eq!(participants, 9);
        let after_both = state(&w, &[m]).await;

        if latest_first {
            unmerge(&w, r2).await;
            assert_eq!(state(&w, &[m]).await, after_first);
            unmerge(&w, r1).await;
            assert_eq!(state(&w, &[m]).await, before);
            for r in [r1, r2] {
                let log = outcomes(&w, r).await;
                assert!(
                    log.iter().all(|(.., o)| o.as_deref() == Some("restored")),
                    "{log:?}"
                );
            }
        } else {
            unmerge(&w, r1).await;
            assert_eq!(state(&w, &[m]).await, after_both, "kept as it is");
            let log = outcomes(&w, r1).await;
            assert_eq!(
                outcome(&log, "meeting_company", &format!("{sk}+{ak}"), "coalesced").as_deref(),
                Some("kept_changed"),
                "{log:?}"
            );
            assert_eq!(
                outcome(&log, "meeting_company", &ak, "deleted").as_deref(),
                Some("kept_changed"),
                "{log:?}"
            );
            unmerge(&w, r2).await;
            assert_eq!(state(&w, &[m]).await, after_first);
        }
    }
}

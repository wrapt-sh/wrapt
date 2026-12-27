//! Campaigns' side of undoing a merge (ADR-0126 section 8, OD4 a, plan DR5c part 2): when a
//! Directory person merge is undone, Campaigns puts back the lead links, person redirects,
//! partners and their history, feedback and tracked links its own merge consumers moved, only the
//! ones still as the merge left them; a row edited, moved or deleted after the merge stays and is
//! recorded as kept in `campaigns.merge_move.undo_outcome`. The consumer
//! `campaigns.directory_unmerged` and the reconciler `campaigns.directory_unmerged_reconcile` do
//! it, idempotently by the log row. A `merged` history row the merge wrote stays (the history is an
//! audit trail) and a `Merge undone` entry is added next to it. Needs `WRAPT_TEST_DATABASE_URL`.

use uuid::Uuid;
use wrapt_plugins_api::PluginState;

use crate::merge::{W, force_state, world};
use crate::merge_plugins::{
    campaign, key_of, lead, lead_person, redeliver, run_jobs, trim_events_past,
};
use crate::support::MAYA;

/// Everything Campaigns keeps about the two people, as sorted text: partners (versions and audit
/// columns left out, an undo bumps them), their history without the `merged` rows of the merge and
/// the `Merge undone` entries of the undo, feedback, tracked links, lead links and redirects (the
/// redirect's date is left out).
async fn state(w: &W) -> Vec<String> {
    let mut rows: Vec<String> = sqlx::query_scalar(
        "SELECT 'partner ' || (to_jsonb(p) - 'version' - 'updated_at' - 'updated_by')::text \
           FROM campaigns.partner p \
         UNION ALL \
         SELECT 'event ' || to_jsonb(e)::text FROM campaigns.partner_event e \
           WHERE e.kind <> 'merged' AND NOT (e.kind = 'updated' AND e.detail LIKE 'Merge undone%') \
         UNION ALL \
         SELECT 'feedback ' || to_jsonb(f)::text FROM campaigns.partner_feedback f \
         UNION ALL \
         SELECT 'link ' || to_jsonb(t)::text FROM campaigns.tracked_link t \
         UNION ALL \
         SELECT 'lead ' || to_jsonb(l)::text FROM campaigns.lead_link l \
         UNION ALL \
         SELECT 'redirect ' || loser_key || '>' || winner_key FROM campaigns.person_redirect",
    )
    .fetch_all(w.t.test.admin())
    .await
    .unwrap();
    rows.sort();
    rows
}

type Outcomes = Vec<(String, String, String, Option<String>)>;

/// The log of a merge: `(table, row id, action, outcome)`, sorted.
async fn outcomes(w: &W, record: Uuid) -> Outcomes {
    sqlx::query_as(
        "SELECT table_name, row_id, action, undo_outcome FROM campaigns.merge_move \
         WHERE merge_record_id = $1 ORDER BY table_name, row_id, action",
    )
    .bind(record)
    .fetch_all(w.t.test.admin())
    .await
    .unwrap()
}

fn outcome(list: &Outcomes, table: &str, row: &str, action: &str) -> Option<String> {
    list.iter()
        .find(|(t, r, a, _)| t == table && r == row && a == action)
        .unwrap_or_else(|| panic!("{table} {row} {action}: {list:?}"))
        .3
        .clone()
}

async fn undone_rows(w: &W, record: Uuid) -> i64 {
    w.count(&format!(
        "SELECT count(*) FROM campaigns.merge_move \
         WHERE merge_record_id = '{record}' AND undone_at IS NOT NULL"
    ))
    .await
}

async fn partner(w: &W, campaign: Uuid, person_key: &str, outlet: &str, notes: &str) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO campaigns.partner (id, campaign_id, person_key, outlet, stage, stage_since, \
           deliverables, notes, version, created_at, created_by, updated_at, updated_by) \
         VALUES ($1, $2, $3, $4, 'researching', '2026-11-01', \
           jsonb_build_array(jsonb_build_object('kind', 'post', 'title', $4::text)), $5, 1, \
           now(), $6, now(), $6)",
    )
    .bind(id)
    .bind(campaign)
    .bind(person_key)
    .bind(outlet)
    .bind(notes)
    .bind(MAYA.as_uuid())
    .execute(w.t.test.admin())
    .await
    .unwrap();
    id
}

async fn history(w: &W, partner: Uuid) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO campaigns.partner_event (id, partner_id, at, actor_id, kind, detail) \
         VALUES ($1, $2, now(), $3, 'created', 'Added')",
    )
    .bind(id)
    .bind(partner)
    .bind(MAYA.as_uuid())
    .execute(w.t.test.admin())
    .await
    .unwrap();
    id
}

async fn feedback(w: &W, partner: Uuid, campaign: Uuid) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO campaigns.partner_feedback (id, partner_id, campaign_id, quote, created_by, \
           created_at) VALUES ($1, $2, $3, 'It reads well', $4, now())",
    )
    .bind(id)
    .bind(partner)
    .bind(campaign)
    .bind(MAYA.as_uuid())
    .execute(w.t.test.admin())
    .await
    .unwrap();
    id
}

async fn tracked_link(w: &W, partner: Uuid, campaign: Uuid) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO campaigns.tracked_link (id, campaign_id, code, destination_url, utm_source, \
           utm_medium, utm_campaign, utm_content, partner_ref, created_at, created_by) \
         VALUES ($1, $2, $3, 'https://example.com/start', 'blog', 'partner', 'undo', 'a', $4, \
           now(), $5)",
    )
    .bind(id)
    .bind(campaign)
    .bind(format!("undo-{}", id.simple()))
    .bind(partner.to_string())
    .bind(MAYA.as_uuid())
    .execute(w.t.test.admin())
    .await
    .unwrap();
    id
}

struct Setup {
    loser_key: String,
    survivor_key: String,
    loser: Uuid,
    survivor: Uuid,
    /// The loser's partner of the first campaign (which has a partner and a lead link of both
    /// people; the second has the loser's only) (coalesced into the survivor's), the survivor's, the loser's
    /// partner of `c2` (moved).
    folded: Uuid,
    kept: Uuid,
    moved: Uuid,
    /// The folded partner's history row, feedback and tracked link.
    event: Uuid,
    feedback: Uuid,
    link: Uuid,
    /// The loser's lead link of `c1` (retracted by the merge), the survivor's (coalesced) and the
    /// loser's of `c2` (moved).
    lead_folded: Uuid,
    lead_kept: Uuid,
    lead_moved: Uuid,
}

async fn setup(w: &W, tag: i64) -> Setup {
    let (_, survivor) = w
        .person("Sam Survivor", &format!("sam@undo-cmp{tag}.example"))
        .await;
    let loser = w
        .web_person("web-analytics", &format!("wes@undo-cmp{tag}.example"))
        .await;
    let (loser_key, survivor_key) = (key_of(w, loser).await, key_of(w, survivor).await);
    let (c1, c2) = (campaign(w, tag).await, campaign(w, tag + 1).await);
    let folded = partner(w, c1, &loser_key, "Loser Blog", "Loser note").await;
    let kept = partner(w, c1, &survivor_key, "Survivor Blog", "Survivor note").await;
    let moved = partner(w, c2, &loser_key, "Lone Blog", "").await;
    let event = history(w, folded).await;
    let feedback = feedback(w, folded, c1).await;
    let link = tracked_link(w, folded, c1).await;
    let lead_folded = lead(w, c1, &loser_key).await;
    let lead_kept = lead(w, c1, &survivor_key).await;
    let lead_moved = lead(w, c2, &loser_key).await;
    Setup {
        loser_key,
        survivor_key,
        loser,
        survivor,
        folded,
        kept,
        moved,
        event,
        feedback,
        link,
        lead_folded,
        lead_kept,
        lead_moved,
    }
}

impl Setup {
    /// Merges the loser into the survivor and lets Campaigns apply it; the merge record.
    async fn merge(&self, w: &W) -> Uuid {
        let record = w
            .merges()
            .merge_person(&w.admin, self.loser, self.survivor)
            .await
            .unwrap()
            .merge_record;
        w.drain().await;
        run_jobs(w).await;
        record
    }
}

/// Undoes the merge and lets Campaigns restore.
async fn unmerge(w: &W, record: Uuid) {
    w.merges().unmerge(&w.admin, record).await.unwrap();
    w.drain().await;
    run_jobs(w).await;
}

async fn run_sql(w: &W, sql: &str, id: Uuid) {
    sqlx::query(sqlx::AssertSqlSafe(sql.to_owned()))
        .bind(id)
        .execute(w.t.test.admin())
        .await
        .unwrap();
}

async fn undone_entries(w: &W) -> Vec<Uuid> {
    sqlx::query_scalar(
        "SELECT partner_id FROM campaigns.partner_event \
         WHERE kind = 'updated' AND detail LIKE 'Merge undone%' ORDER BY partner_id",
    )
    .fetch_all(w.t.test.admin())
    .await
    .unwrap()
}

/// A merge undone: every Campaigns row of the two people is as before the merge, every log row is
/// marked restored, and the history keeps the merge's rows with a `Merge undone` entry added.
#[tokio::test]
async fn unmerge_round_trip_campaigns() {
    let w = world().await;
    let s = setup(&w, 9401).await;
    let before = state(&w).await;
    let record = s.merge(&w).await;
    assert_ne!(state(&w).await, before);
    assert_eq!(lead_person(&w, s.lead_moved).await, s.survivor_key);
    let updated = w.events("campaigns.partner.updated").await;

    unmerge(&w, record).await;
    assert_eq!(state(&w).await, before);
    assert_eq!(lead_person(&w, s.lead_moved).await, s.loser_key);
    assert_eq!(lead_person(&w, s.lead_folded).await, s.loser_key);
    assert_eq!(lead_person(&w, s.lead_kept).await, s.survivor_key);
    let log = outcomes(&w, record).await;
    assert_eq!(log.len(), 12, "{log:?}");
    assert!(
        log.iter().all(|(.., o)| o.as_deref() == Some("restored")),
        "{log:?}"
    );
    assert_eq!(undone_rows(&w, record).await, 12);
    // The coalesced partner and the moved one are back with their children.
    for (id, key) in [(s.folded, &s.loser_key), (s.kept, &s.survivor_key)] {
        let at: String =
            sqlx::query_scalar("SELECT person_key FROM campaigns.partner WHERE id = $1")
                .bind(id)
                .fetch_one(w.t.test.admin())
                .await
                .unwrap();
        assert_eq!(&at, key);
    }
    for (table, id) in [("partner_event", s.event), ("partner_feedback", s.feedback)] {
        let owner: Uuid = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT partner_id FROM campaigns.{table} WHERE id = $1"
        )))
        .bind(id)
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
        assert_eq!(owner, s.folded, "{table}");
    }
    let owner: Option<String> =
        sqlx::query_scalar("SELECT partner_ref FROM campaigns.tracked_link WHERE id = $1")
            .bind(s.link)
            .fetch_one(w.t.test.admin())
            .await
            .unwrap();
    assert_eq!(owner, Some(s.folded.to_string()));
    // The history is an audit trail: the merge's `merged` rows stay, and an entry says the merge
    // was undone on the survivor's partner and on the one that moved.
    assert_eq!(
        w.count("SELECT count(*) FROM campaigns.partner_event WHERE kind = 'merged'")
            .await,
        2
    );
    let mut entries = undone_entries(&w).await;
    entries.sort();
    let mut expected = vec![s.kept, s.moved];
    expected.sort();
    assert_eq!(entries, expected);
    assert!(w.events("campaigns.partner.updated").await > updated);
}

/// Rows edited after the merge keep the later value and are recorded as kept (`kept_changed`): the
/// survivor's partner, the partner that moved, the lead link that moved, a tracked link moved on,
/// the redirect pointed elsewhere. What nobody touched is restored.
#[tokio::test]
async fn campaigns_undo_keeps_edit_made_after_merge() {
    let w = world().await;
    let s = setup(&w, 9411).await;
    let record = s.merge(&w).await;
    run_sql(
        &w,
        "UPDATE campaigns.partner SET notes = notes || ' edited', version = version + 1 \
         WHERE id = $1",
        s.kept,
    )
    .await;
    run_sql(
        &w,
        "UPDATE campaigns.partner SET outlet = 'Lone Edited', version = version + 1 WHERE id = $1",
        s.moved,
    )
    .await;
    run_sql(
        &w,
        "UPDATE campaigns.lead_link SET last_touch_at = now() WHERE id = $1",
        s.lead_moved,
    )
    .await;
    sqlx::query("UPDATE campaigns.tracked_link SET partner_ref = $2 WHERE id = $1")
        .bind(s.link)
        .bind(s.moved.to_string())
        .execute(w.t.test.admin())
        .await
        .unwrap();
    sqlx::query(
        "UPDATE campaigns.person_redirect SET winner_key = 'P-999999' WHERE loser_key = $1",
    )
    .bind(&s.loser_key)
    .execute(w.t.test.admin())
    .await
    .unwrap();

    unmerge(&w, record).await;
    let log = outcomes(&w, record).await;
    let changed = |table: &str, row: Uuid, action: &str| {
        assert_eq!(
            outcome(&log, table, &row.to_string(), action).as_deref(),
            Some("kept_changed"),
            "{table}: {log:?}"
        );
    };
    changed("partner", s.kept, "coalesced");
    changed("partner", s.moved, "moved");
    changed("lead_link", s.lead_moved, "moved");
    changed("tracked_link", s.link, "moved");
    assert_eq!(
        outcome(&log, "person_redirect", &s.loser_key, "redirected").as_deref(),
        Some("kept_changed"),
        "{log:?}"
    );
    // The history rows of the merge named partners that were not restored: no entry says so.
    assert!(undone_entries(&w).await.is_empty());
    // What nobody touched is back.
    for (table, row, action) in [
        ("partner", s.folded, "deleted"),
        ("partner_event", s.event, "moved"),
        ("partner_feedback", s.feedback, "moved"),
        ("lead_link", s.lead_folded, "retracted"),
        ("lead_link", s.lead_kept, "coalesced"),
    ] {
        assert_eq!(
            outcome(&log, table, &row.to_string(), action).as_deref(),
            Some("restored"),
            "{table}: {log:?}"
        );
    }
    let notes: String = sqlx::query_scalar("SELECT notes FROM campaigns.partner WHERE id = $1")
        .bind(s.kept)
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
    assert_eq!(notes, "Survivor note\n\nLoser note edited");
    let at: Option<String> =
        sqlx::query_scalar("SELECT person_key FROM campaigns.partner WHERE id = $1")
            .bind(s.moved)
            .fetch_one(w.t.test.admin())
            .await
            .unwrap();
    assert_eq!(at.as_deref(), Some(s.survivor_key.as_str()));
    assert_eq!(lead_person(&w, s.lead_moved).await, s.survivor_key);
    assert_eq!(lead_person(&w, s.lead_folded).await, s.loser_key);
    let redirect: String =
        sqlx::query_scalar("SELECT winner_key FROM campaigns.person_redirect WHERE loser_key = $1")
            .bind(&s.loser_key)
            .fetch_one(w.t.test.admin())
            .await
            .unwrap();
    assert_eq!(redirect, "P-999999");
}

/// Rows deleted after the merge are not brought back (`kept_deleted`); the loser's partner the
/// merge itself deleted is inserted again.
#[tokio::test]
async fn campaigns_undo_keeps_row_deleted_after_merge() {
    let w = world().await;
    let s = setup(&w, 9421).await;
    let record = s.merge(&w).await;
    // The survivor's partner goes with its history and feedback (the foreign keys cascade).
    run_sql(&w, "DELETE FROM campaigns.partner WHERE id = $1", s.kept).await;
    run_sql(
        &w,
        "DELETE FROM campaigns.tracked_link WHERE id = $1",
        s.link,
    )
    .await;
    run_sql(&w, "DELETE FROM campaigns.partner WHERE id = $1", s.moved).await;
    run_sql(
        &w,
        "DELETE FROM campaigns.lead_link WHERE id = $1",
        s.lead_moved,
    )
    .await;
    sqlx::query("DELETE FROM campaigns.person_redirect WHERE loser_key = $1")
        .bind(&s.loser_key)
        .execute(w.t.test.admin())
        .await
        .unwrap();

    unmerge(&w, record).await;
    let log = outcomes(&w, record).await;
    for (table, row, action) in [
        ("partner", s.kept.to_string(), "coalesced"),
        ("partner", s.moved.to_string(), "moved"),
        ("partner_event", s.event.to_string(), "moved"),
        ("partner_feedback", s.feedback.to_string(), "moved"),
        ("tracked_link", s.link.to_string(), "moved"),
        ("lead_link", s.lead_moved.to_string(), "moved"),
        ("person_redirect", s.loser_key.clone(), "redirected"),
    ] {
        assert_eq!(
            outcome(&log, table, &row, action).as_deref(),
            Some("kept_deleted"),
            "{table} {row}: {log:?}"
        );
    }
    for (table, row, action) in [
        ("partner", s.folded, "deleted"),
        ("lead_link", s.lead_folded, "retracted"),
        ("lead_link", s.lead_kept, "coalesced"),
    ] {
        assert_eq!(
            outcome(&log, table, &row.to_string(), action).as_deref(),
            Some("restored"),
            "{table}: {log:?}"
        );
    }
    assert_eq!(
        w.count("SELECT count(*) FROM campaigns.partner").await,
        1,
        "only the loser's own partner is back"
    );
    assert_eq!(
        w.count("SELECT count(*) FROM campaigns.tracked_link").await,
        0
    );
    assert_eq!(
        w.count("SELECT count(*) FROM campaigns.lead_link").await,
        2,
        "the deleted lead link does not come back"
    );
    assert_eq!(
        w.count("SELECT count(*) FROM campaigns.person_redirect")
            .await,
        0
    );
}

/// Campaigns is off through the undo and the events are trimmed past its cursor: when it is enabled
/// again the reconciler restores.
#[tokio::test]
async fn campaigns_unmerge_after_events_expired() {
    let w = world().await;
    let s = setup(&w, 9431).await;
    let before = state(&w).await;
    let record = s.merge(&w).await;
    force_state(&w.t, "campaigns", PluginState::Disabled).await;
    w.merges().unmerge(&w.admin, record).await.unwrap();
    let report = w.drain().await;
    assert_eq!(
        report
            .handled
            .get("campaigns.directory_unmerged")
            .copied()
            .unwrap_or(0),
        0,
        "{report:?}"
    );
    trim_events_past(&w, "campaigns.directory_unmerged").await;
    assert_eq!(w.events("directory.person.unmerged").await, 0);

    force_state(&w.t, "campaigns", PluginState::Enabled).await;
    let p = &w.t.app.platform;
    wrapt_app::modules::campaigns::request_directory_unmerged(p, p.clock.now())
        .await
        .unwrap();
    assert_eq!(
        w.count(
            "SELECT count(*) FROM jobs.job WHERE kind = 'campaigns.directory_unmerged_reconcile'"
        )
        .await,
        1,
        "the enable step queues a reconciliation"
    );
    assert_eq!(undone_rows(&w, record).await, 0);
    let progress = wrapt_app::modules::campaigns::directory_unmerged(p)
        .run(&w.cx, 0)
        .await
        .unwrap();
    assert_eq!(progress.applied, 1, "{progress:?}");
    run_jobs(&w).await;
    assert_eq!(state(&w).await, before);
    let again = wrapt_app::modules::campaigns::directory_unmerged(p)
        .run(&w.cx, 0)
        .await
        .unwrap();
    assert_eq!(again.applied, 0, "{again:?}");
}

/// The event delivered again and the reconciler after it restore once: no second entry, no second
/// update event.
#[tokio::test]
async fn campaigns_unmerge_is_idempotent() {
    let w = world().await;
    let s = setup(&w, 9441).await;
    let before = state(&w).await;
    let record = s.merge(&w).await;
    unmerge(&w, record).await;
    assert_eq!(state(&w).await, before);
    let updated = w.events("campaigns.partner.updated").await;
    let log = outcomes(&w, record).await;
    let entries = undone_entries(&w).await;
    assert_eq!(entries.len(), 2);

    redeliver(&w, "campaigns.directory_unmerged", "campaigns").await;
    let report = w.drain().await;
    assert_eq!(
        report.handled["campaigns.directory_unmerged"], 1,
        "{report:?}"
    );
    run_jobs(&w).await;
    let p = &w.t.app.platform;
    let progress = wrapt_app::modules::campaigns::directory_unmerged(p)
        .run(&w.cx, 0)
        .await
        .unwrap();
    assert_eq!(progress.applied, 0, "{progress:?}");
    run_jobs(&w).await;

    assert_eq!(state(&w).await, before);
    assert_eq!(w.events("campaigns.partner.updated").await, updated);
    assert_eq!(outcomes(&w, record).await, log);
    assert_eq!(undone_entries(&w).await, entries);
}

/// Campaigns is off through the merge and its undo: when it comes back, the consumers and the
/// reconciler apply nothing (the record is undone) and no row is logged.
#[tokio::test]
async fn campaigns_merge_skips_an_undone_merge() {
    let w = world().await;
    let s = setup(&w, 9451).await;
    let before = state(&w).await;
    w.drain().await;
    force_state(&w.t, "campaigns", PluginState::Disabled).await;
    let done = w
        .merges()
        .merge_person(&w.admin, s.loser, s.survivor)
        .await
        .unwrap();
    w.merges()
        .unmerge(&w.admin, done.merge_record)
        .await
        .unwrap();
    w.drain().await;

    force_state(&w.t, "campaigns", PluginState::Enabled).await;
    let report = w.drain().await;
    assert!(report.parked.values().all(|n| *n == 0), "{report:?}");
    run_jobs(&w).await;
    let p = &w.t.app.platform;
    let progress = wrapt_app::modules::campaigns::directory_merged(p)
        .run(&w.cx, 0)
        .await
        .unwrap();
    assert_eq!(progress.applied, 0, "{progress:?}");
    run_jobs(&w).await;
    assert_eq!(
        w.count("SELECT count(*) FROM campaigns.merge_move").await,
        0
    );
    assert_eq!(state(&w).await, before);
}

/// The log is gone (the plugin's purge or an erasure removed it): the undo succeeds, Campaigns
/// restores nothing and nothing fails.
#[tokio::test]
async fn campaigns_unmerge_with_purged_log_restores_nothing() {
    let w = world().await;
    let s = setup(&w, 9461).await;
    let record = s.merge(&w).await;
    let merged = state(&w).await;
    sqlx::query("DELETE FROM campaigns.merge_move")
        .execute(w.t.test.admin())
        .await
        .unwrap();

    w.merges().unmerge(&w.admin, record).await.unwrap();
    let report = w.drain().await;
    assert!(report.parked.values().all(|n| *n == 0), "{report:?}");
    run_jobs(&w).await;
    let p = &w.t.app.platform;
    let progress = wrapt_app::modules::campaigns::directory_unmerged(p)
        .run(&w.cx, 0)
        .await
        .unwrap();
    assert_eq!(progress.applied, 0, "{progress:?}");
    assert_eq!(state(&w).await, merged);
    assert_eq!(
        w.count("SELECT count(*) FROM campaigns.merge_move").await,
        0
    );
}

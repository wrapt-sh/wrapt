//! Loops' C15 privacy handler (SV7 G7, plan D3, D5, D6, D11 "loops"): run text, step events,
//! outputs, loop names and version instructions are redacted without events; held loops are
//! retained; the run transcript rule expires old rows; exports carry the loop's ACL.

use super::support::runs::{digest, number, run_and_drain};
use super::support::*;
use serde_json::{Value, json};
use sqlx::Row;
use std::sync::Arc;
use uuid::Uuid;
use wrapt_core::Timestamp;
use wrapt_loops::{LoopsPrivacy, privacy_entry};
use wrapt_loops_api::CreateLoop;
use wrapt_privacy_api::{
    Cutoffs, Enforcement, EraseAction, EraseMode, EraseReport, LegalHolds, PrivacyCtx,
    PrivacyError, PrivacyHandler, RowVisibility, SubjectIdentifiers, SubjectKind,
};

const NAME: &str = "Rowan Vale";
const EMAIL: &str = "rowan.vale@wrapt.example";
const HANDLE: &str = "@rowan";
const DAY: i64 = 24 * 60 * 60;

fn subject(n: u128) -> SubjectIdentifiers {
    let mut s = SubjectIdentifiers::new(SubjectKind::Staff);
    s.user_ids = vec![user(n).as_uuid()];
    s.emails = vec![EMAIL.to_owned()];
    s.names = vec![NAME.to_owned()];
    s.handles = vec![HANDLE.to_owned()];
    s.normalized()
}

fn handler(f: &Fx) -> LoopsPrivacy {
    LoopsPrivacy::new(f.deps.clone())
}

fn pcx(f: &Fx, holds: LegalHolds) -> PrivacyCtx {
    PrivacyCtx::system("loops", f.clock.clone(), holds, None)
}

fn cutoffs(f: &Fx, holds: LegalHolds) -> Cutoffs {
    let entry = privacy_entry(Arc::new(handler(f)), 365);
    let now = wrapt_core::time::Clock::now(f.clock.as_ref());
    Cutoffs {
        now,
        before: entry
            .retention
            .iter()
            .filter(|r| matches!(r.enforcement, Enforcement::Sweeper))
            .filter_map(|r| r.default.cutoff_from(now).map(|c| (r.key.to_owned(), c)))
            .collect(),
        holds,
    }
}

fn count_of(report: &EraseReport, store: &str, action: &EraseAction) -> u64 {
    report
        .entries
        .iter()
        .find(|e| e.store == store && &e.action == action)
        .map_or(0, |e| e.count)
}

fn held() -> EraseAction {
    EraseAction::Retained {
        reason: "legal hold".to_owned(),
    }
}

fn ago(f: &Fx, days: i64) -> Timestamp {
    let now = wrapt_core::time::Clock::now(f.clock.as_ref());
    Timestamp::from_jiff(now.as_jiff() - jiff::SignedDuration::from_secs(days * DAY))
}

async fn loop_id(f: &Fx, key: &str) -> Uuid {
    let number: i64 = key.trim_start_matches("L-").parse().unwrap();
    sqlx::query_scalar("SELECT id FROM loops.loop WHERE number = $1")
        .bind(number)
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

async fn version_id(f: &Fx, loop_id: Uuid) -> Uuid {
    sqlx::query_scalar("SELECT id FROM loops.loop_version WHERE loop_id = $1 LIMIT 1")
        .bind(loop_id)
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

/// A finished run of `loop_id` with the given text.
#[allow(clippy::too_many_arguments)] // a fixture row, plain parameters
async fn put_run(
    f: &Fx,
    loop_id: Uuid,
    number: i64,
    queued: Timestamp,
    summary: &str,
    result: Value,
    error: &str,
    requested_by: Option<Uuid>,
) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO loops.run (id, loop_id, loop_version_id, number, trigger_kind, trigger_key, \
             status, queued_at, finished_at, summary, result, error_message, requested_by, project_id) \
         VALUES ($1, $2, $3, $4, 'manual', $5, 'failed', $6, $6, $7, $8, $9, $10, '01930000-0000-7000-8000-00000000de01')",
    )
    .bind(id)
    .bind(loop_id)
    .bind(version_id(f, loop_id).await)
    .bind(number)
    .bind(format!("run-{id}"))
    .bind(queued)
    .bind(summary)
    .bind(result)
    .bind(error)
    .bind(requested_by)
    .execute(f.test.admin())
    .await
    .unwrap();
    id
}

async fn put_event(f: &Fx, run: Uuid, seq: i64, at: Timestamp, payload: Value) {
    sqlx::query("INSERT INTO loops.run_event (run_id, seq, at, kind, payload) VALUES ($1, $2, $3, 'step', $4)")
        .bind(run)
        .bind(seq)
        .bind(at)
        .bind(payload)
        .execute(f.test.admin())
        .await
        .unwrap();
}

async fn put_output(f: &Fx, run: Uuid, at: Timestamp, preview: Value, diff: Option<Value>) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO loops.output (id, run_id, kind, idempotency_key, state, preview, edit_diff, created_at, updated_at) \
         VALUES ($1, $2, 'run_report', $3, 'recorded', $4, $5, $6, $6)",
    )
    .bind(id)
    .bind(run)
    .bind(format!("key-{id}"))
    .bind(preview)
    .bind(diff)
    .bind(at)
    .execute(f.test.admin())
    .await
    .unwrap();
    id
}

async fn n(f: &Fx, sql: &str) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn run_text_events_outputs_names_and_instructions_are_redacted_without_events() {
    let f = Fx::new().await;
    let named = f
        .create(
            &format!("Digest for {NAME}"),
            sandbox_def(&format!("Write to {EMAIL} every week")),
        )
        .await;
    let plain = f
        .create("Plain loop", sandbox_def("Nothing personal"))
        .await;
    let (named_id, plain_id) = (
        loop_id(&f, &named.loop_.key).await,
        loop_id(&f, &plain.loop_.key).await,
    );
    sqlx::query("UPDATE loops.loop SET paused_reason = $2 WHERE id = $1")
        .bind(named_id)
        .bind(format!("{HANDLE} paused it"))
        .execute(f.test.admin())
        .await
        .unwrap();
    let now = ago(&f, 0);
    let run = put_run(
        &f,
        named_id,
        1,
        now,
        &format!("Sent to {NAME}"),
        json!({"to": [EMAIL], "count": 2}),
        &format!("{HANDLE} bounced"),
        None,
    )
    .await;
    put_event(
        &f,
        run,
        1,
        now,
        json!({"text": format!("hello {NAME}"), "n": 1}),
    )
    .await;
    put_event(&f, run, 2, now, json!({"text": "no match"})).await;
    let output = put_output(
        &f,
        run,
        now,
        json!({"body": format!("Dear {NAME}")}),
        Some(json!({"diff": [format!("-{EMAIL}")]})),
    )
    .await;
    let plain_run = put_run(
        &f,
        plain_id,
        1,
        now,
        "All fine",
        json!({"ok": true}),
        "",
        None,
    )
    .await;
    put_event(&f, plain_run, 1, now, json!({"text": "plain"})).await;
    let version: i64 = n(
        &f,
        &format!("SELECT version FROM loops.loop WHERE id = '{named_id}'"),
    )
    .await;
    let plain_version: i64 = n(
        &f,
        &format!("SELECT version FROM loops.loop WHERE id = '{plain_id}'"),
    )
    .await;
    let outbox: i64 = n(&f, "SELECT count(*) FROM events.outbox").await;

    let report = handler(&f)
        .erase(
            &pcx(&f, LegalHolds::empty()),
            &subject(2),
            EraseMode::Delete,
        )
        .await
        .unwrap();

    let row = sqlx::query("SELECT name, paused_reason, version FROM loops.loop WHERE id = $1")
        .bind(named_id)
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(row.get::<String, _>("name"), "Digest for [erased]");
    assert_eq!(
        row.get::<Option<String>, _>("paused_reason").as_deref(),
        Some("[erased] paused it")
    );
    assert_eq!(row.get::<i64, _>("version"), version + 1);
    let title: String = sqlx::query_scalar("SELECT title FROM graph.entity WHERE id = $1")
        .bind(named_id)
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(title, "Digest for [erased]");
    let instructions: String =
        sqlx::query_scalar("SELECT instructions FROM loops.loop_version WHERE loop_id = $1")
            .bind(named_id)
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(instructions, "Write to [erased] every week");
    let run_row = sqlx::query("SELECT summary, result, error_message FROM loops.run WHERE id = $1")
        .bind(run)
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(
        run_row.get::<Option<String>, _>("summary").as_deref(),
        Some("Sent to [erased]")
    );
    assert_eq!(
        run_row.get::<Option<Value>, _>("result"),
        Some(json!({"to": ["[erased]"], "count": 2}))
    );
    assert_eq!(
        run_row.get::<Option<String>, _>("error_message").as_deref(),
        Some("[erased] bounced")
    );
    let events: Vec<Value> =
        sqlx::query_scalar("SELECT payload FROM loops.run_event WHERE run_id = $1 ORDER BY seq")
            .bind(run)
            .fetch_all(f.test.admin())
            .await
            .unwrap();
    assert_eq!(
        events,
        [
            json!({"text": "hello [erased]", "n": 1}),
            json!({"text": "no match"})
        ]
    );
    let out = sqlx::query("SELECT preview, edit_diff FROM loops.output WHERE id = $1")
        .bind(output)
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(
        out.get::<Option<Value>, _>("preview"),
        Some(json!({"body": "Dear [erased]"}))
    );
    assert_eq!(
        out.get::<Option<Value>, _>("edit_diff"),
        Some(json!({"diff": ["-[erased]"]}))
    );
    // Other loops are left alone.
    assert_eq!(
        n(
            &f,
            &format!("SELECT version FROM loops.loop WHERE id = '{plain_id}'")
        )
        .await,
        plain_version
    );
    assert_eq!(
        n(
            &f,
            &format!(
                "SELECT count(*) FROM loops.run WHERE id = '{plain_run}' AND summary = 'All fine'"
            )
        )
        .await,
        1
    );
    // No event, no activity: an event diff would carry the old text again.
    assert_eq!(n(&f, "SELECT count(*) FROM events.outbox").await, outbox);
    for (store, want) in [
        ("loops.loop", 1),
        ("loops.loop_version", 1),
        ("loops.run", 1),
        ("loops.run_event", 1),
        ("loops.output", 1),
    ] {
        assert_eq!(
            count_of(&report, store, &EraseAction::Redacted),
            want,
            "{store}"
        );
    }
    // A re-run finds nothing.
    let again = handler(&f)
        .erase(
            &pcx(&f, LegalHolds::empty()),
            &subject(2),
            EraseMode::Delete,
        )
        .await
        .unwrap();
    assert_eq!(again.total_changed(), 0, "{again:?}");
}

#[tokio::test]
async fn a_held_loop_is_retained_in_every_store_and_reported() {
    let f = Fx::new().await;
    let named = f
        .create(
            &format!("Digest for {NAME}"),
            sandbox_def(&format!("Write to {EMAIL}")),
        )
        .await;
    let id = loop_id(&f, &named.loop_.key).await;
    let now = ago(&f, 0);
    let run = put_run(&f, id, 1, now, NAME, json!({"to": EMAIL}), HANDLE, None).await;
    put_event(&f, run, 1, now, json!({"text": NAME})).await;
    put_output(&f, run, now, json!({"body": NAME}), None).await;

    let report = handler(&f)
        .erase(
            &pcx(&f, LegalHolds::new([id])),
            &subject(2),
            EraseMode::Pseudonymize,
        )
        .await
        .unwrap();

    let name: String = sqlx::query_scalar("SELECT name FROM loops.loop WHERE id = $1")
        .bind(id)
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(name, format!("Digest for {NAME}"));
    assert_eq!(
        n(
            &f,
            &format!("SELECT count(*) FROM loops.run WHERE summary = '{NAME}'")
        )
        .await,
        1
    );
    assert_eq!(
        n(
            &f,
            &format!("SELECT count(*) FROM loops.run_event WHERE payload::text LIKE '%{NAME}%'")
        )
        .await,
        1
    );
    for store in [
        "loops.loop",
        "loops.loop_version",
        "loops.run",
        "loops.run_event",
        "loops.output",
    ] {
        assert_eq!(count_of(&report, store, &held()), 1, "{store}");
        assert_eq!(
            count_of(&report, store, &EraseAction::Redacted),
            0,
            "{store}"
        );
    }
}

#[tokio::test]
async fn expire_deletes_old_run_transcripts_and_skips_held_loops() {
    let f = Fx::new().await;
    let a = f.create("Old and new", sandbox_def("x")).await;
    let b = f.create("Held loop", sandbox_def("x")).await;
    let (a, b) = (
        loop_id(&f, &a.loop_.key).await,
        loop_id(&f, &b.loop_.key).await,
    );
    let (old, fresh) = (ago(&f, 400), ago(&f, 60));
    let mut old_runs = Vec::new();
    for loop_ in [a, b] {
        let old_run = put_run(&f, loop_, 1, old, "old", json!({"r": 1}), "old err", None).await;
        let new_run = put_run(&f, loop_, 2, fresh, "new", json!({"r": 2}), "new err", None).await;
        put_event(&f, old_run, 1, old, json!({"t": "old"})).await;
        put_event(&f, new_run, 1, fresh, json!({"t": "new"})).await;
        put_output(
            &f,
            old_run,
            old,
            json!({"p": "old"}),
            Some(json!({"d": "old"})),
        )
        .await;
        put_output(&f, new_run, fresh, json!({"p": "new"}), None).await;
        old_runs.push(old_run);
    }

    let report = handler(&f)
        .expire(
            &pcx(&f, LegalHolds::new([b])),
            &cutoffs_run(&f, LegalHolds::new([b]), None),
        )
        .await
        .unwrap();

    let events_of = |loop_: Uuid| {
        let f = &f;
        async move {
            n(f, &format!("SELECT count(*) FROM loops.run_event e JOIN loops.run r ON r.id = e.run_id WHERE r.loop_id = '{loop_}'")).await
        }
    };
    assert_eq!(events_of(a).await, 1, "only the fresh event stays");
    assert_eq!(events_of(b).await, 2, "a held loop keeps both");
    let cleared = |run: Uuid| {
        let f = &f;
        async move {
            sqlx::query("SELECT summary, result, error_message FROM loops.run WHERE id = $1")
                .bind(run)
                .fetch_one(f.test.admin())
                .await
                .unwrap()
        }
    };
    let row = cleared(old_runs[0]).await;
    assert!(row.get::<Option<String>, _>("summary").is_none());
    assert!(row.get::<Option<Value>, _>("result").is_none());
    assert!(row.get::<Option<String>, _>("error_message").is_none());
    let row = cleared(old_runs[1]).await;
    assert_eq!(
        row.get::<Option<String>, _>("summary").as_deref(),
        Some("old")
    );
    // The fresh run of the unheld loop keeps its text; the old run itself stays.
    assert_eq!(
        n(
            &f,
            &format!("SELECT count(*) FROM loops.run WHERE loop_id = '{a}' AND summary = 'new'")
        )
        .await,
        1
    );
    assert_eq!(
        n(
            &f,
            &format!("SELECT count(*) FROM loops.run WHERE loop_id = '{a}'")
        )
        .await,
        2
    );
    assert_eq!(
        n(&f, &format!("SELECT count(*) FROM loops.output o JOIN loops.run r ON r.id = o.run_id WHERE r.loop_id = '{a}' AND o.preview IS NOT NULL")).await,
        1
    );
    assert_eq!(
        n(&f, &format!("SELECT count(*) FROM loops.output o JOIN loops.run r ON r.id = o.run_id WHERE r.loop_id = '{b}' AND o.preview IS NOT NULL")).await,
        2
    );
    let deleted = |store: &str| {
        report
            .entries
            .iter()
            .filter(|e| e.rule == "loops.run_transcripts" && e.store == store)
            .map(|e| e.deleted)
            .sum::<u64>()
    };
    assert_eq!(
        (
            deleted("loops.run_event"),
            deleted("loops.run"),
            deleted("loops.output")
        ),
        (1, 1, 1)
    );
    let again = handler(&f)
        .expire(
            &pcx(&f, LegalHolds::new([b])),
            &cutoffs_run(&f, LegalHolds::new([b]), None),
        )
        .await
        .unwrap();
    assert_eq!(again.total_deleted(), 0, "{again:?}");
}

#[tokio::test]
async fn export_lists_owned_loops_and_requested_runs_with_the_loops_acl() {
    let f = Fx::new().await;
    let owned = f
        .service
        .create(
            &f.cx(member(2)),
            CreateLoop {
                project: None,
                name: "Subject's loop".to_owned(),
                task_ref: None,
                definition: sandbox_def("Mine"),
                keep_unavailable_plugin_tools: false,
            },
        )
        .await
        .unwrap();
    let other = f.create("Not theirs", sandbox_def("x")).await;
    let (owned_id, other_id) = (
        loop_id(&f, &owned.loop_.key).await,
        loop_id(&f, &other.loop_.key).await,
    );
    sqlx::query(
        "UPDATE graph.entity SET data_class = 'revenue', data_classes = ARRAY['revenue', 'crm.pii'], \
         visibility = 'restricted', acl_principals = ARRAY[$2::uuid] WHERE id = $1",
    )
    .bind(owned_id)
    .bind(user(2).as_uuid())
    .execute(f.test.admin())
    .await
    .unwrap();
    let now = ago(&f, 0);
    // Two requested a run of somebody else's loop; one of their own loop was requested by one.
    put_run(
        &f,
        other_id,
        1,
        now,
        "secret summary",
        json!({"k": "secret result"}),
        "",
        Some(user(2).as_uuid()),
    )
    .await;
    put_run(
        &f,
        other_id,
        2,
        now,
        "other",
        json!({}),
        "",
        Some(user(1).as_uuid()),
    )
    .await;

    let bundle = handler(&f)
        .export(&pcx(&f, LegalHolds::empty()), &subject(2))
        .await
        .unwrap();
    assert_eq!(bundle.module, "loops");
    let loops = bundle
        .sections
        .iter()
        .find(|s| s.store == "loops.loop")
        .unwrap();
    assert_eq!(loops.rows.len(), 1);
    let row = &loops.rows[0];
    assert_eq!(row.data["ref"], owned.loop_.key);
    assert_eq!(row.data["name"], "Subject's loop");
    let acl = row.acl.as_ref().unwrap();
    assert_eq!(acl.visibility, RowVisibility::Restricted);
    assert!(acl.principals.contains(&user(2).as_uuid()));
    let mut classes: Vec<&str> = acl.data_classes.iter().map(|c| c.as_str()).collect();
    classes.sort_unstable();
    assert_eq!(classes, ["crm.pii", "revenue"]);
    let runs = bundle
        .sections
        .iter()
        .find(|s| s.store == "loops.run")
        .unwrap();
    assert_eq!(runs.rows.len(), 1);
    assert_eq!(
        runs.rows[0].data["ref"],
        format!("{}/run-1", other.loop_.key)
    );
    assert_eq!(runs.rows[0].data["status"], "failed");
    assert_eq!(
        runs.rows[0].acl.as_ref().unwrap().visibility,
        RowVisibility::Org
    );
    // Metadata only: run content never leaves.
    assert!(!serde_json::to_string(&bundle).unwrap().contains("secret"));
}

#[tokio::test]
async fn find_counts_the_subjects_rows() {
    let f = Fx::new().await;
    let named = f
        .service
        .create(
            &f.cx(member(2)),
            CreateLoop {
                project: None,
                name: format!("Loop of {NAME}"),
                task_ref: None,
                definition: sandbox_def("x"),
                keep_unavailable_plugin_tools: false,
            },
        )
        .await
        .unwrap();
    let id = loop_id(&f, &named.loop_.key).await;
    let run = put_run(
        &f,
        id,
        1,
        ago(&f, 0),
        "s",
        json!({}),
        "",
        Some(user(2).as_uuid()),
    )
    .await;
    put_event(&f, run, 1, ago(&f, 0), json!({"t": EMAIL})).await;
    let found = handler(&f)
        .find(&pcx(&f, LegalHolds::empty()), &subject(2))
        .await
        .unwrap();
    let get = |store: &str, relation: &str| {
        found
            .iter()
            .find(|x| x.store == store && x.relation == relation)
            .map_or(0, |x| x.count)
    };
    assert_eq!(get("loops.loop", "owner"), 1);
    assert_eq!(get("loops.loop", "text"), 1);
    assert_eq!(get("loops.run", "requested_by"), 1);
    assert_eq!(get("loops.run_event", "text"), 1);
}

#[tokio::test]
async fn a_non_system_caller_is_refused() {
    let f = Fx::new().await;
    let h = handler(&f);
    let cx = PrivacyCtx {
        ctx: f.cx(member(1)),
        holds: LegalHolds::empty(),
        request: None,
    };
    let s = subject(2);
    assert_eq!(h.find(&cx, &s).await.unwrap_err(), PrivacyError::Forbidden);
    assert_eq!(
        h.export(&cx, &s).await.unwrap_err(),
        PrivacyError::Forbidden
    );
    assert_eq!(
        h.erase(&cx, &s, EraseMode::Delete).await.unwrap_err(),
        PrivacyError::Forbidden
    );
    assert_eq!(
        h.expire(&cx, &cutoffs(&f, LegalHolds::empty()))
            .await
            .unwrap_err(),
        PrivacyError::Forbidden
    );
}

#[tokio::test]
async fn the_entry_lists_every_table_once_and_the_transcript_rule() {
    let f = Fx::new().await;
    let entry = privacy_entry(Arc::new(handler(&f)), 365);
    let stores: Vec<&str> = entry
        .categories
        .iter()
        .flat_map(|c| c.stores.iter().copied())
        .chain(entry.not_personal.iter().copied())
        .collect();
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT 'loops.' || tablename FROM pg_tables \
         WHERE schemaname = 'loops' AND tablename NOT LIKE '\\_%' ORDER BY 1",
    )
    .fetch_all(f.test.admin())
    .await
    .unwrap();
    assert_eq!(tables.len(), 9, "{tables:?}");
    for table in &tables {
        assert_eq!(
            stores.iter().filter(|s| **s == table).count(),
            1,
            "{table} is listed exactly once"
        );
    }
    let rule = entry
        .retention
        .iter()
        .find(|r| r.key == "loops.run_transcripts")
        .unwrap();
    assert!(matches!(rule.enforcement, Enforcement::Sweeper));
    let now = wrapt_core::time::Clock::now(f.clock.as_ref());
    assert_eq!(
        rule.default.cutoff_from(now),
        wrapt_privacy_api::Retention::Months(12).cutoff_from(now)
    );
}

// ---- `loops.run`: finished runs expire with their events, outputs and graph rows ----

const RUN_RULE: &str = "loops.run";

/// The default cutoffs plus the `loops.run` rule at `days` (`None`: the rule is off, as at 0 days).
fn cutoffs_run(f: &Fx, holds: LegalHolds, days: Option<i64>) -> Cutoffs {
    let mut c = cutoffs(f, holds);
    c.before.remove(RUN_RULE);
    if let Some(days) = days {
        c.before.insert(RUN_RULE.to_owned(), ago(f, days));
    }
    c
}

async fn run_exists(f: &Fx, run: Uuid) -> bool {
    n(
        f,
        &format!("SELECT count(*) FROM loops.run WHERE id = '{run}'"),
    )
    .await
        == 1
}

async fn set_status(f: &Fx, run: Uuid, status: &str) {
    sqlx::query("UPDATE loops.run SET status = $2 WHERE id = $1")
        .bind(run)
        .bind(status)
        .execute(f.test.admin())
        .await
        .unwrap();
}

async fn expire_runs(f: &Fx, holds: LegalHolds, days: Option<i64>) {
    handler(f)
        .expire(&pcx(f, holds.clone()), &cutoffs_run(f, holds, days))
        .await
        .unwrap();
}

#[tokio::test]
async fn expire_deletes_old_finished_runs_with_their_events_outputs_and_graph_rows() {
    let f = Fx::new().await;
    let key = digest(&f).await;
    let (first, second) = (run_and_drain(&f, &key).await, run_and_drain(&f, &key).await);
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT r.id FROM loops.run r JOIN loops.loop l ON l.id = r.loop_id \
         WHERE l.number = $1 ORDER BY r.number",
    )
    .bind(number(&key))
    .fetch_all(f.test.admin())
    .await
    .unwrap();
    let (old, last) = (ids[0], ids[1]);
    assert_eq!((first, second), (1, 2));
    sqlx::query("UPDATE loops.run SET queued_at = $1, finished_at = $1")
        .bind(ago(&f, 400))
        .execute(f.test.admin())
        .await
        .unwrap();
    put_event(&f, old, 900, ago(&f, 400), json!({"t": "old"})).await;
    put_output(&f, old, ago(&f, 400), json!({"p": "old"}), None).await;

    expire_runs(&f, LegalHolds::empty(), Some(365)).await;

    assert!(!run_exists(&f, old).await, "the old finished run is gone");
    for table in ["loops.run_event", "loops.output"] {
        assert_eq!(
            n(
                &f,
                &format!("SELECT count(*) FROM {table} WHERE run_id = '{old}'")
            )
            .await,
            0,
            "{table}"
        );
    }
    assert_eq!(
        n(
            &f,
            &format!(
                "SELECT count(*) FROM graph.entity WHERE id = '{old}' AND state::text <> 'purged'"
            )
        )
        .await,
        0,
        "the run's graph entity is purged"
    );
    // The loop's last run stays, however old, with its graph entity.
    assert!(run_exists(&f, last).await, "the loop's last run stays");
    assert_eq!(
        n(
            &f,
            &format!(
                "SELECT count(*) FROM graph.entity WHERE id = '{last}' AND state::text <> 'purged'"
            )
        )
        .await,
        1
    );
}

#[tokio::test]
async fn expire_keeps_young_runs_live_runs_unresolved_runs_and_held_loops() {
    let f = Fx::new().await;
    let key = digest(&f).await;
    run_and_drain(&f, &key).await;
    let b = f.create("Held loop", sandbox_def("x")).await;
    let (a, b) = (loop_id(&f, &key).await, loop_id(&f, &b.loop_.key).await);
    let old = ago(&f, 400);
    let gone: Uuid = sqlx::query_scalar("SELECT id FROM loops.run WHERE loop_id = $1")
        .bind(a)
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    sqlx::query("UPDATE loops.run SET queued_at = $2, finished_at = $2 WHERE id = $1")
        .bind(gone)
        .bind(old)
        .execute(f.test.admin())
        .await
        .unwrap();
    let young = put_run(&f, a, 20, ago(&f, 60), "s", json!({}), "e", None).await;
    let mut kept_old = Vec::new();
    for (number, status) in [(23, "running"), (24, "needs_review"), (25, "queued")] {
        let run = put_run(&f, a, number, old, "s", json!({}), "e", None).await;
        set_status(&f, run, status).await;
        kept_old.push(run);
    }
    // A finished run with a pending output, and one with a write still in flight.
    let pending = put_run(&f, a, 26, old, "s", json!({}), "e", None).await;
    put_output(&f, pending, old, json!({}), None).await;
    sqlx::query("UPDATE loops.output SET state = 'pending' WHERE run_id = $1")
        .bind(pending)
        .execute(f.test.admin())
        .await
        .unwrap();
    let in_flight = put_run(&f, a, 27, old, "s", json!({}), "e", None).await;
    sqlx::query("UPDATE loops.run SET writes_in_flight = 1 WHERE id = $1")
        .bind(in_flight)
        .execute(f.test.admin())
        .await
        .unwrap();
    let held_run = put_run(&f, b, 1, old, "s", json!({}), "e", None).await;
    sqlx::query("UPDATE loops.loop SET last_run_id = NULL")
        .execute(f.test.admin())
        .await
        .unwrap();

    expire_runs(&f, LegalHolds::new([b]), Some(365)).await;

    assert!(!run_exists(&f, gone).await, "the old finished run goes");
    assert!(run_exists(&f, young).await, "a young run stays");
    for run in kept_old {
        assert!(run_exists(&f, run).await, "a live run stays");
    }
    assert!(
        run_exists(&f, pending).await,
        "a pending output keeps its run"
    );
    assert!(
        run_exists(&f, in_flight).await,
        "a write in flight keeps its run"
    );
    assert!(run_exists(&f, held_run).await, "a held loop's runs stay");
}

#[tokio::test]
async fn expire_at_zero_days_keeps_every_run() {
    let f = Fx::new().await;
    let a = f.create("Plain loop", sandbox_def("x")).await;
    let a = loop_id(&f, &a.loop_.key).await;
    let run = put_run(&f, a, 1, ago(&f, 4000), "s", json!({}), "e", None).await;
    put_output(&f, run, ago(&f, 4000), json!({}), None).await;

    expire_runs(&f, LegalHolds::empty(), None).await;

    assert!(run_exists(&f, run).await);
    assert_eq!(
        n(
            &f,
            &format!("SELECT count(*) FROM loops.output WHERE run_id = '{run}'")
        )
        .await,
        1
    );
}

#[tokio::test]
async fn the_run_rule_defaults_to_the_configured_days_and_zero_keeps() {
    let f = Fx::new().await;
    let now = wrapt_core::time::Clock::now(f.clock.as_ref());
    let rule_of = |days: u32| {
        privacy_entry(Arc::new(handler(&f)), days)
            .retention
            .into_iter()
            .find(|r| r.key == RUN_RULE)
            .unwrap()
    };
    let rule = rule_of(365);
    assert!(matches!(rule.enforcement, Enforcement::Sweeper));
    assert_eq!(
        rule.default.cutoff_from(now),
        wrapt_privacy_api::Retention::Days(365).cutoff_from(now)
    );
    assert_eq!(rule_of(0).default.cutoff_from(now), None, "0 days keeps");
}

#[tokio::test]
async fn expire_removes_runs_whose_graph_entity_is_missing_or_already_deleted() {
    let f = Fx::new().await;
    let key = digest(&f).await;
    run_and_drain(&f, &key).await;
    run_and_drain(&f, &key).await;
    let a = loop_id(&f, &key).await;
    let old = ago(&f, 400);
    // Two real runs: one whose entity is then deleted, one left alone as the last run.
    let ids: Vec<Uuid> =
        sqlx::query_scalar("SELECT id FROM loops.run WHERE loop_id = $1 ORDER BY number")
            .bind(a)
            .fetch_all(f.test.admin())
            .await
            .unwrap();
    sqlx::query("UPDATE graph.entity SET state = 'deleted' WHERE id = $1")
        .bind(ids[0])
        .execute(f.test.admin())
        .await
        .unwrap();
    // A fixture run with no graph entity at all, and a young run whose events the transcript rule
    // (in the same expire) must still clear.
    let no_entity = put_run(&f, a, 30, old, "s", json!({}), "e", None).await;
    let young = put_run(&f, a, 31, ago(&f, 60), "s", json!({}), "e", None).await;
    put_event(&f, young, 1, old, json!({"t": "old"})).await;
    sqlx::query("UPDATE loops.run SET queued_at = $1, finished_at = $1 WHERE id = ANY($2)")
        .bind(old)
        .bind(&ids)
        .execute(f.test.admin())
        .await
        .unwrap();
    sqlx::query("UPDATE loops.loop SET last_run_id = NULL")
        .execute(f.test.admin())
        .await
        .unwrap();

    expire_runs(&f, LegalHolds::empty(), Some(365)).await;

    for run in [ids[0], ids[1], no_entity] {
        assert!(!run_exists(&f, run).await, "{run} is removed");
    }
    assert!(run_exists(&f, young).await);
    assert_eq!(
        n(
            &f,
            &format!("SELECT count(*) FROM loops.run_event WHERE run_id = '{young}'")
        )
        .await,
        0,
        "the transcript rule still ran"
    );
}

#[tokio::test]
async fn expire_keeps_a_held_run_with_its_transcript_while_its_loop_is_not_held() {
    let f = Fx::new().await;
    let key = digest(&f).await;
    for _ in 0..3 {
        run_and_drain(&f, &key).await;
    }
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT r.id FROM loops.run r JOIN loops.loop l ON l.id = r.loop_id \
         WHERE l.number = $1 ORDER BY r.number",
    )
    .bind(number(&key))
    .fetch_all(f.test.admin())
    .await
    .unwrap();
    let (held_run, sibling) = (ids[0], ids[1]);
    sqlx::query("UPDATE loops.run SET queued_at = $1, finished_at = $1, summary = 'keep me'")
        .bind(ago(&f, 400))
        .execute(f.test.admin())
        .await
        .unwrap();
    for run in [held_run, sibling] {
        put_event(&f, run, 900, ago(&f, 400), json!({"t": "old"})).await;
        put_output(
            &f,
            run,
            ago(&f, 400),
            json!({"p": "old"}),
            Some(json!({"d": 1})),
        )
        .await;
    }

    let before = (
        n(
            &f,
            &format!("SELECT count(*) FROM loops.run_event WHERE run_id = '{held_run}'"),
        )
        .await,
        n(
            &f,
            &format!("SELECT count(*) FROM loops.output WHERE run_id = '{held_run}'"),
        )
        .await,
    );
    // Only the run is held, not its loop.
    expire_runs(&f, LegalHolds::new([held_run]), Some(365)).await;

    assert!(run_exists(&f, held_run).await, "the held run stays");
    assert!(!run_exists(&f, sibling).await, "the unheld sibling goes");
    for table in ["loops.run_event", "loops.output"] {
        assert_eq!(
            n(
                &f,
                &format!("SELECT count(*) FROM {table} WHERE run_id = '{held_run}'")
            )
            .await,
            if table == "loops.run_event" {
                before.0
            } else {
                before.1
            },
            "{table} of the held run stay"
        );
        assert_eq!(
            n(
                &f,
                &format!("SELECT count(*) FROM {table} WHERE run_id = '{sibling}'")
            )
            .await,
            0,
            "{table} of the sibling go"
        );
    }
    assert_eq!(
        n(
            &f,
            &format!(
                "SELECT count(*) FROM graph.entity WHERE id = '{held_run}' AND state::text <> 'purged'"
            )
        )
        .await,
        1,
        "the held run's graph entity stays"
    );
    assert_eq!(
        n(
            &f,
            &format!(
                "SELECT count(*) FROM loops.run WHERE id = '{held_run}' AND summary = 'keep me'"
            )
        )
        .await,
        1,
        "the held run's text stays"
    );
    assert_eq!(
        n(
            &f,
            &format!("SELECT count(*) FROM loops.output WHERE run_id = '{held_run}' AND preview IS NOT NULL AND edit_diff IS NOT NULL")
        )
        .await,
        1,
        "the held run's output text stays"
    );
}

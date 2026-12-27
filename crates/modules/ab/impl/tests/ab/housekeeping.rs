//! The `ab.result_snapshot` and `ab.payload` sweeper rules of the privacy handler (retention plan
//! D4, D8): result snapshots of experiments that finished long ago are summarised (interim ones
//! go, decision-grade, decision-referenced and the latest per phase and kind stay, and so does
//! everything of a held experiment), and old compiled payload versions go while the latest of
//! each client stays. Fictional data only.

use std::collections::BTreeSet;
use std::sync::Arc;

use serde_json::json;
use uuid::Uuid;
use wrapt_ab::{AbPrivacy, ExposureSubjects, RULE_PAYLOAD, RULE_SNAPSHOT, SubjectExpander};
use wrapt_core::Timestamp;
use wrapt_core::time::Clock;
use wrapt_privacy_api::{Cutoffs, ExpireReport, LegalHolds, PrivacyCtx, PrivacyHandler, Retention};

use crate::support::{Fx, SYSTEM, number_of};

async fn stop(fx: &Fx, key: &str, days_ago: i64) {
    fx.sql(
        key,
        &format!(
            "status = 'stopped', stopped_at = '{}'::timestamptz",
            fx.in_days(-days_ago)
        ),
    )
    .await;
}

async fn snapshot(
    fx: &Fx,
    key: &str,
    phase: i64,
    kind: &str,
    days_ago: i64,
    decision_grade: bool,
) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO experiments.result_snapshot
             (id, experiment_id, phase, computed_at, kind, stats, decision_grade)
         SELECT $1, e.id, $2, $3, $4, '{}', $5 FROM experiments.experiment e WHERE e.number = $6",
    )
    .bind(id)
    .bind(phase)
    .bind(fx.in_days(-days_ago))
    .bind(kind)
    .bind(decision_grade)
    .bind(number_of(key))
    .execute(fx.test.admin())
    .await
    .unwrap();
    id
}

async fn decide_on(fx: &Fx, key: &str, graded: Option<Uuid>, latest: Option<Uuid>) {
    sqlx::query(
        "INSERT INTO experiments.decision
             (id, experiment_id, outcome, variant_key, rationale, decided_by,
              decision_grade_snapshot_id, latest_snapshot_id)
         SELECT $1, e.id, 'ship', 'B', 'B won on signups', $2::uuid, $3, $4
         FROM experiments.experiment e WHERE e.number = $5",
    )
    .bind(Uuid::now_v7())
    .bind(SYSTEM)
    .bind(graded)
    .bind(latest)
    .bind(number_of(key))
    .execute(fx.test.admin())
    .await
    .unwrap();
}

async fn snapshots_left(fx: &Fx, key: &str) -> BTreeSet<Uuid> {
    sqlx::query_scalar(
        "SELECT s.id FROM experiments.result_snapshot s
         JOIN experiments.experiment e ON e.id = s.experiment_id WHERE e.number = $1",
    )
    .bind(number_of(key))
    .fetch_all(fx.test.admin())
    .await
    .unwrap()
    .into_iter()
    .collect()
}

/// How many rows one expiry deleted per rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Housekept {
    snapshots: u64,
    payloads: u64,
}

fn deleted(report: &ExpireReport, rule: &str) -> u64 {
    report
        .entries
        .iter()
        .filter(|e| e.rule == rule)
        .map(|e| e.deleted)
        .sum()
}

/// One sweep of the two rules with the cutoffs the sweeper would hand over: `now` minus the
/// days, no cutoff at all for 0 days (keep); `held` is the legal-hold snapshot.
async fn retain(fx: &Fx, held: &[Uuid], snapshot_days: u32, payload_days: u32) -> Housekept {
    let now = fx.clock.now();
    let mut before = std::collections::BTreeMap::new();
    for (rule, days) in [(RULE_SNAPSHOT, snapshot_days), (RULE_PAYLOAD, payload_days)] {
        if let Some(at) = Retention::days_or_keep(days).cutoff_from(now) {
            before.insert(rule.to_owned(), at);
        }
    }
    let holds = LegalHolds::new(held.iter().copied());
    let cutoffs = Cutoffs {
        now,
        before,
        holds: holds.clone(),
    };
    let handler = AbPrivacy::new(
        fx.deps.db.clone(),
        <dyn ExposureSubjects>::unavailable(),
        <dyn SubjectExpander>::unavailable(),
    );
    let cx = PrivacyCtx::system("ab", fx.clock.clone(), holds, None);
    let report = handler.expire(&cx, &cutoffs).await.unwrap();
    Housekept {
        snapshots: deleted(&report, RULE_SNAPSHOT),
        payloads: deleted(&report, RULE_PAYLOAD),
    }
}

async fn purge(fx: &Fx, snapshot_days: u32, payload_days: u32) -> Housekept {
    retain(fx, &[], snapshot_days, payload_days).await
}

#[tokio::test]
async fn a_year_old_stopped_experiment_keeps_its_decisions_and_its_last_look_per_phase_and_kind() {
    let fx = Fx::new().await;
    let key = fx.running().await;
    stop(&fx, &key, 400).await;
    // Phase 1, kind scheduled: two interim looks go, the newest stays.
    let interim_a = snapshot(&fx, &key, 1, "scheduled", 420, false).await;
    let interim_b = snapshot(&fx, &key, 1, "scheduled", 410, false).await;
    let latest_scheduled = snapshot(&fx, &key, 1, "scheduled", 405, false).await;
    // Decision-grade and final snapshots stay.
    let graded = snapshot(&fx, &key, 1, "decision_grade", 430, true).await;
    let manual_graded = snapshot(&fx, &key, 1, "manual", 425, true).await;
    let finished = snapshot(&fx, &key, 1, "final", 401, false).await;
    // An older manual look that the decision names stays; the newest manual one stays too.
    let referenced = snapshot(&fx, &key, 1, "manual", 418, false).await;
    let latest_manual = snapshot(&fx, &key, 1, "manual", 402, false).await;
    // The only look of a later phase is its latest.
    let phase_two = snapshot(&fx, &key, 2, "scheduled", 412, false).await;
    decide_on(&fx, &key, Some(graded), Some(referenced)).await;

    let done = purge(&fx, 365, 90).await;

    assert_eq!(done.snapshots, 2);
    let left = snapshots_left(&fx, &key).await;
    assert!(
        !left.contains(&interim_a) && !left.contains(&interim_b),
        "{left:?}"
    );
    for kept in [
        latest_scheduled,
        graded,
        manual_graded,
        finished,
        referenced,
        latest_manual,
        phase_two,
    ] {
        assert!(left.contains(&kept), "{kept} was deleted");
    }
}

#[tokio::test]
async fn a_running_experiments_old_snapshots_stay() {
    let fx = Fx::new().await;
    let key = fx.running().await;
    for days in [500, 480, 460] {
        snapshot(&fx, &key, 1, "scheduled", days, false).await;
    }
    assert_eq!(purge(&fx, 365, 90).await.snapshots, 0);
    assert_eq!(snapshots_left(&fx, &key).await.len(), 3);
}

#[tokio::test]
async fn an_experiment_stopped_a_hundred_days_ago_keeps_all_its_snapshots() {
    let fx = Fx::new().await;
    let key = fx.running().await;
    stop(&fx, &key, 100).await;
    for days in [200, 190, 180] {
        snapshot(&fx, &key, 1, "scheduled", days, false).await;
    }
    assert_eq!(purge(&fx, 365, 90).await.snapshots, 0);
    assert_eq!(snapshots_left(&fx, &key).await.len(), 3);
}

#[tokio::test]
async fn zero_days_keeps_every_snapshot_and_payload() {
    let fx = Fx::new().await;
    let key = fx.running().await;
    stop(&fx, &key, 800).await;
    for days in [900, 890, 880] {
        snapshot(&fx, &key, 1, "scheduled", days, false).await;
    }
    let client = client(&fx, 1).await;
    for (version, days) in [(1, 700), (2, 600), (3, 500)] {
        payload(&fx, client, version, days).await;
    }
    assert_eq!(purge(&fx, 0, 0).await, Housekept::default());
    assert_eq!(snapshots_left(&fx, &key).await.len(), 3);
    assert_eq!(versions(&fx, client).await, [1, 2, 3]);
}

async fn client(fx: &Fx, property: i64) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO experiments.sdk_client (id, client_key, property_id, environment, kind)
         VALUES ($1, $2, $3, 'production', 'browser')",
    )
    .bind(id)
    .bind(format!("sdk-{:016x}", id.as_u128() & 0xffff_ffff_ffff_ffff))
    .bind(property)
    .execute(fx.test.admin())
    .await
    .unwrap();
    id
}

async fn payload(fx: &Fx, client: Uuid, version: i64, days_ago: i64) {
    sqlx::query(
        "INSERT INTO experiments.payload (client_id, version, body, etag, sha256, created_at)
         VALUES ($1, $2, $3, 'etag', $4, $5)",
    )
    .bind(client)
    .bind(version)
    .bind(json!({"version": version}))
    .bind("0".repeat(64))
    .bind::<Timestamp>(fx.in_days(-days_ago))
    .execute(fx.test.admin())
    .await
    .unwrap();
}

async fn versions(fx: &Fx, client: Uuid) -> Vec<i64> {
    sqlx::query_scalar("SELECT version FROM experiments.payload WHERE client_id = $1 ORDER BY 1")
        .bind(client)
        .fetch_all(fx.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn old_payload_versions_go_and_the_latest_of_each_client_stays_even_when_old() {
    let fx = Fx::new().await;
    let old = client(&fx, 1).await;
    for (version, days) in [(1, 200), (2, 150), (3, 100)] {
        payload(&fx, old, version, days).await;
    }
    // A busier client: its older versions are still young, so they stay.
    let busy = client(&fx, 2).await;
    for (version, days) in [(1, 10), (2, 5)] {
        payload(&fx, busy, version, days).await;
    }
    // A client with one old version only.
    let single = client(&fx, 3).await;
    payload(&fx, single, 1, 300).await;

    let done = purge(&fx, 365, 90).await;

    assert_eq!(done.payloads, 2);
    assert_eq!(versions(&fx, old).await, [3]);
    assert_eq!(versions(&fx, busy).await, [1, 2]);
    assert_eq!(versions(&fx, single).await, [1]);
}

async fn experiment_id(fx: &Fx, key: &str) -> Uuid {
    sqlx::query_scalar("SELECT id FROM experiments.experiment WHERE number = $1")
        .bind(number_of(key))
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn old_interim_snapshots_of_a_held_experiment_stay_while_an_unheld_one_loses_them() {
    let fx = Fx::new().await;
    let mut older = Vec::new();
    let mut keys = Vec::new();
    for _ in 0..2 {
        // Stopped before the next one starts: two running tests on a property need an overlap
        // acceptance.
        let key = fx.running().await;
        stop(&fx, &key, 400).await;
        older.push(snapshot(&fx, &key, 1, "scheduled", 420, false).await);
        snapshot(&fx, &key, 1, "scheduled", 410, false).await;
        keys.push(key);
    }
    let (held, free) = (keys[0].clone(), keys[1].clone());
    let held_id = experiment_id(&fx, &held).await;

    let done = retain(&fx, &[held_id], 365, 90).await;

    assert_eq!(
        done.snapshots, 1,
        "only the unheld experiment's older look goes"
    );
    assert!(snapshots_left(&fx, &held).await.contains(&older[0]));
    assert!(!snapshots_left(&fx, &free).await.contains(&older[1]));
    assert_eq!(snapshots_left(&fx, &held).await.len(), 2);

    // Released, the same look goes at the next sweep.
    assert_eq!(retain(&fx, &[], 365, 90).await.snapshots, 1);
    assert!(!snapshots_left(&fx, &held).await.contains(&older[0]));
}

#[tokio::test]
async fn a_second_sweep_changes_nothing_and_the_payload_rule_is_the_only_one_exempt_from_holds() {
    let fx = Fx::new().await;
    let key = fx.running().await;
    stop(&fx, &key, 400).await;
    let gone = snapshot(&fx, &key, 1, "scheduled", 420, false).await;
    let kept = snapshot(&fx, &key, 1, "scheduled", 410, false).await;
    let client = client(&fx, 1).await;
    for (version, days) in [(1, 200), (2, 100)] {
        payload(&fx, client, version, days).await;
    }

    let first = retain(&fx, &[], 365, 90).await;

    assert_eq!(
        first,
        Housekept {
            snapshots: 1,
            payloads: 1
        }
    );
    assert_eq!(snapshots_left(&fx, &key).await, BTreeSet::from([kept]));
    assert!(!snapshots_left(&fx, &key).await.contains(&gone));
    assert_eq!(versions(&fx, client).await, [2]);
    assert_eq!(retain(&fx, &[], 365, 90).await, Housekept::default());

    // A payload belongs to an SDK client (a property and an environment), not to an entity, so no
    // hold can name it: the registry says so for that rule only.
    let entry = wrapt_ab::privacy_entry(
        Arc::new(AbPrivacy::new(
            fx.deps.db.clone(),
            <dyn ExposureSubjects>::unavailable(),
            <dyn SubjectExpander>::unavailable(),
        )),
        365,
        90,
    );
    let rule = |key: &str| entry.retention.iter().find(|r| r.key == key).unwrap();
    assert!(rule(RULE_PAYLOAD).hold_exempt_reason.is_some());
    assert!(rule(RULE_SNAPSHOT).hold_exempt_reason.is_none());
    assert_eq!(rule(RULE_SNAPSHOT).default, Retention::Days(365));
    let keeping = wrapt_ab::privacy_entry(
        Arc::new(AbPrivacy::new(
            fx.deps.db.clone(),
            <dyn ExposureSubjects>::unavailable(),
            <dyn SubjectExpander>::unavailable(),
        )),
        0,
        0,
    );
    assert!(
        keeping
            .retention
            .iter()
            .filter(|r| r.key == RULE_SNAPSHOT || r.key == RULE_PAYLOAD)
            .all(|r| r.default == Retention::Indefinite)
    );
}

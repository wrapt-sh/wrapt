//! The CRM's domain rules and match overrides in the Directory (DR4 task 7, ADR-0126 section 4):
//! every writer mirrors in the same transaction, the back-fill copies both tables (the seeded
//! rules too) once even where the row copy is already complete, and a rolled-back CRM
//! transaction leaves nothing. Fictional data only.

use serde_json::json;
use sqlx::AssertSqlSafe;
use wrapt_crm::CrmDirectoryBackfill;

use crate::support::{Fx, admin, cmd, member, pii_admin};

/// The instance project the CRM files its overrides under (the Default project).
const INSTANCE: &str = "0193000000007000800000000000de01";

async fn differences(fx: &Fx, what: &str, crm: &str, directory: &str) {
    for (label, sql) in [
        ("only in the CRM", format!("({crm}) EXCEPT ({directory})")),
        (
            "only in the Directory",
            format!("({directory}) EXCEPT ({crm})"),
        ),
    ] {
        let rows = sqlx::query(AssertSqlSafe(sql))
            .fetch_all(fx.test.admin())
            .await
            .unwrap()
            .len();
        assert_eq!(rows, 0, "{what}: {rows} rows {label}");
    }
}

/// The Directory's rules equal the CRM's: same patterns, kinds, sources, authors and times for
/// the domain rules (workspace-wide), same ids, subjects, targets, authors and times for the
/// overrides (filed under the instance project).
async fn assert_rules_mirror(fx: &Fx, step: &str) {
    differences(
        fx,
        &format!("{step}: domain rules"),
        "SELECT pattern, kind, source, created_at, created_by FROM crm.domain_rule",
        "SELECT pattern, kind, source, created_at, created_by FROM directory.domain_rule \
         WHERE project_id IS NULL",
    )
    .await;
    differences(
        fx,
        &format!("{step}: match overrides"),
        "SELECT id, subject_kind, subject_key, target_ref, created_by, created_at \
         FROM crm.match_override",
        &format!(
            "SELECT id, subject_kind, subject_key, target_ref, created_by, created_at \
             FROM directory.match_override WHERE replace(project_id::text, '-', '') = '{INSTANCE}'"
        ),
    )
    .await;
    let strays: i64 = fx
        .scalar(
            "SELECT (SELECT count(*) FROM directory.domain_rule WHERE project_id IS NOT NULL) \
             + (SELECT count(*) FROM directory.match_override \
                WHERE replace(project_id::text, '-', '') <> '0193000000007000800000000000de01')",
        )
        .await;
    assert_eq!(strays, 0, "{step}: every rule is filed as the CRM's");
}

async fn count(fx: &Fx, sql: &'static str) -> i64 {
    fx.scalar(sql).await
}

/// The Directory has the seeded rules and nothing else is pending: a first pass of the job.
async fn baseline(fx: &Fx) {
    let progress = CrmDirectoryBackfill::new(fx.deps.clone())
        .run(&fx.system_cx(), 0, || false)
        .await
        .unwrap();
    assert!(progress.done);
    assert_rules_mirror(fx, "baseline").await;
}

#[tokio::test]
async fn rules_dual_write() {
    let fx = Fx::new().await;
    let cx = fx.cx(pii_admin(1));
    for (name, site) in [
        ("Kestrel Robotics", "kestrel-robotics.example"),
        ("Northwind Logistics", "northwind-logistics.example"),
        ("Orbit Labs", "orbit.example"),
    ] {
        fx.service
            .create_company(&cx, cmd(json!({"name": name, "website": site})))
            .await
            .unwrap();
    }
    fx.service
        .add_contact(
            &cx,
            "C-1",
            cmd(json!({"person": {"full_name": "Ada Example", "emails": [{"email": "ada@kestrel-robotics.example"}]}})),
        )
        .await
        .unwrap();
    baseline(&fx).await;
    assert!(count(&fx, "SELECT count(*) FROM directory.domain_rule").await >= 20);

    // A suggestion that is ignored writes an ignored domain rule.
    fx.service
        .match_participants(
            &fx.cx(member(2)),
            cmd(json!({
                "meeting_ref": "M-7", "owner_id": crate::support::user(2),
                "participants": [{"email": "dana@unknown-startup.example"}]
            })),
        )
        .await
        .unwrap();
    fx.service
        .ignore_suggestion(&fx.cx(member(2)), "unknown-startup.example")
        .await
        .unwrap();
    assert_rules_mirror(&fx, "ignore a suggestion").await;
    let kind: String = fx
        .scalar("SELECT kind FROM directory.domain_rule WHERE pattern = 'unknown-startup.example'")
        .await;
    assert_eq!(kind, "ignored");

    // Overrides of every subject kind; a second set of the same subject keeps the row's id.
    let adm = fx.cx(admin(1));
    let mut first = None;
    for body in [
        json!({"subject_kind": "domain", "subject_key": "orbit-labs.example", "target": "C-3"}),
        json!({"subject_kind": "email", "subject_key": "Boss@Kestrel-Robotics.example"}),
        json!({"subject_kind": "meeting", "subject_key": "M-91", "target": "C-1"}),
    ] {
        let o = fx.service.set_override(&adm, cmd(body)).await.unwrap();
        first.get_or_insert(o.id);
        assert_rules_mirror(&fx, "set an override").await;
    }
    fx.service
        .set_override(
            &adm,
            cmd(json!({"subject_kind": "domain", "subject_key": "orbit-labs.example", "target": "C-2"})),
        )
        .await
        .unwrap();
    assert_rules_mirror(&fx, "change an override").await;
    let target: String = fx
        .scalar("SELECT target_ref FROM directory.match_override WHERE subject_key = 'orbit-labs.example'")
        .await;
    assert_eq!(target, "C-2");

    // The remove.
    fx.service
        .remove_override(&adm, first.unwrap())
        .await
        .unwrap();
    assert_rules_mirror(&fx, "remove an override").await;
    assert_eq!(
        count(
            &fx,
            "SELECT count(*) FROM directory.match_override WHERE subject_key = 'orbit-labs.example'"
        )
        .await,
        0
    );

    // A merge rewrites the targets that named the loser.
    fx.service
        .set_override(
            &adm,
            cmd(json!({"subject_kind": "domain", "subject_key": "loser-alias.example", "target": "C-3"})),
        )
        .await
        .unwrap();
    fx.service
        .merge_company(&adm, "C-3", cmd(json!({"into": "C-2"})), None)
        .await
        .unwrap();
    assert_rules_mirror(&fx, "merge a company").await;
    let target: String = fx
        .scalar("SELECT target_ref FROM directory.match_override WHERE subject_key = 'loser-alias.example'")
        .await;
    assert_eq!(target, "C-2");

    // The erasure of an address deletes the overrides about it.
    fx.service
        .set_override(
            &adm,
            cmd(json!({"subject_kind": "email", "subject_key": "ada@kestrel-robotics.example", "target": "C-1"})),
        )
        .await
        .unwrap();
    assert_rules_mirror(&fx, "override about an address").await;
    wrapt_crm::privacy(fx.deps.clone())
        .erase(
            &fx.system_cx(),
            &wrapt_crm_api::SubjectIdentifiers {
                emails: Vec::new(),
                person_refs: vec!["P-1".to_owned()],
            },
            wrapt_crm_api::EraseMode::Delete,
        )
        .await
        .unwrap();
    assert_rules_mirror(&fx, "erase the person").await;
    assert_eq!(
        count(
            &fx,
            "SELECT count(*) FROM directory.match_override WHERE subject_key = 'ada@kestrel-robotics.example'"
        )
        .await,
        0
    );

    // A rolled-back CRM transaction leaves no Directory row.
    sqlx::raw_sql(
        "CREATE FUNCTION public.rule_fail() RETURNS trigger LANGUAGE plpgsql AS \
         $$ BEGIN RAISE EXCEPTION 'forced rollback at commit'; END $$; \
         CREATE CONSTRAINT TRIGGER rule_fail AFTER INSERT ON crm.match_override \
         DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION public.rule_fail()",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
    let failed = fx
        .service
        .set_override(
            &adm,
            cmd(json!({"subject_kind": "domain", "subject_key": "never.example", "target": "C-1"})),
        )
        .await;
    assert!(failed.is_err());
    assert_rules_mirror(&fx, "rolled back").await;
    assert_eq!(
        count(
            &fx,
            "SELECT count(*) FROM directory.match_override WHERE subject_key = 'never.example'"
        )
        .await,
        0
    );
}

#[tokio::test]
async fn backfill_copies_rules() {
    let fx = Fx::new().await;
    let adm = fx.cx(admin(1));
    fx.service
        .create_company(
            &adm,
            cmd(json!({"name": "Kestrel Robotics", "website": "kestrel-robotics.example"})),
        )
        .await
        .unwrap();
    fx.service
        .set_override(
            &adm,
            cmd(json!({"subject_kind": "domain", "subject_key": "kestrel-alias.example", "target": "C-1"})),
        )
        .await
        .unwrap();
    // The Directory knows no rule yet: the seeded ones and the override are copied by the pass.
    assert_eq!(
        count(&fx, "SELECT count(*) FROM directory.domain_rule").await,
        0
    );
    let not_copied: bool = fx
        .scalar("SELECT rules_copied_at IS NULL FROM directory.sync_state")
        .await;
    assert!(not_copied);
    let job = CrmDirectoryBackfill::new(fx.deps.clone());
    // A cancelled run copies nothing and records nothing.
    assert!(!job.run(&fx.system_cx(), 0, || true).await.unwrap().done);
    assert!(
        fx.scalar::<bool>("SELECT rules_copied_at IS NULL FROM directory.sync_state")
            .await
    );
    assert!(job.run(&fx.system_cx(), 0, || false).await.unwrap().done);
    assert_rules_mirror(&fx, "after the back-fill").await;
    let seeded: i64 = fx
        .scalar("SELECT count(*) FROM directory.domain_rule WHERE source = 'seed'")
        .await;
    assert_eq!(seeded, 23, "the seeded rules came along");
    assert!(
        fx.scalar::<bool>("SELECT rules_copied_at IS NOT NULL FROM directory.sync_state")
            .await
    );

    // A Directory row the CRM does not have goes with the next copy, and a stray override too.
    sqlx::raw_sql(
        "INSERT INTO directory.domain_rule (pattern, kind, source) VALUES ('stray.example', 'ignored', 'manual'); \
         UPDATE directory.sync_state SET rules_copied_at = NULL",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
    assert!(job.run(&fx.system_cx(), 0, || false).await.unwrap().done);
    assert_rules_mirror(&fx, "stray removed").await;
}

#[tokio::test]
async fn backfill_copies_rules_when_the_row_copy_is_already_complete() {
    let fx = Fx::new().await;
    let adm = fx.cx(admin(1));
    fx.service
        .create_company(
            &adm,
            cmd(json!({"name": "Kestrel Robotics", "website": "kestrel-robotics.example"})),
        )
        .await
        .unwrap();
    let job = CrmDirectoryBackfill::new(fx.deps.clone());
    assert!(job.run(&fx.system_cx(), 0, || false).await.unwrap().done);
    // An installation that finished the DR3 copy before this release: no rules, no mark.
    sqlx::raw_sql(
        "DELETE FROM directory.domain_rule; DELETE FROM directory.match_override; \
         UPDATE directory.sync_state SET rules_copied_at = NULL",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
    let completed: String =
        sqlx::query_scalar("SELECT backfill_completed_at::text FROM directory.sync_state")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    let people: i64 = fx
        .scalar("SELECT count(*) FROM directory.organization")
        .await;
    let again = job.run(&fx.system_cx(), 0, || false).await.unwrap();
    assert!(again.done);
    assert_eq!(again.rows, 0, "the rows are not copied again");
    assert_rules_mirror(&fx, "copied once").await;
    let kept: String =
        sqlx::query_scalar("SELECT backfill_completed_at::text FROM directory.sync_state")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(completed, kept, "the pass was not reset");
    assert_eq!(
        people,
        fx.scalar::<i64>("SELECT count(*) FROM directory.organization")
            .await
    );
    // And once is enough: a second run changes nothing.
    let at: String = sqlx::query_scalar("SELECT rules_copied_at::text FROM directory.sync_state")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    job.run(&fx.system_cx(), 0, || false).await.unwrap();
    let same: String = sqlx::query_scalar("SELECT rules_copied_at::text FROM directory.sync_state")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(at, same);

    // A full drift run that found a difference after the copy asks for the copy again.
    sqlx::raw_sql(
        "INSERT INTO directory.domain_rule (pattern, kind, source) VALUES ('stray.example', 'ignored', 'manual'); \
         UPDATE directory.sync_state SET last_drift_full_at = now() + interval '1 minute', last_drift_count = 1",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
    job.run(&fx.system_cx(), 0, || false).await.unwrap();
    assert_rules_mirror(&fx, "repaired after drift").await;
}

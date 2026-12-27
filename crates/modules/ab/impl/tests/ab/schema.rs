//! The `experiments` schema and its constraints on a real Postgres database.

use rstest::rstest;
use uuid::Uuid;

use crate::support::{Fx, SYSTEM, constraint_of};

#[rstest]
#[case::status("status = 'paused'", "experiment_status_check")]
#[case::surface("surface = 'mobile'", "experiment_surface_check")]
#[case::unit_type("unit_type = 'device'", "experiment_unit_type_check")]
#[case::stop_reason("stop_reason = 'bored'", "experiment_stop_reason_check")]
#[case::review_state("review_state = 'maybe'", "experiment_review_state_check")]
#[case::delivery("delivery = 'carrier_pigeon'", "experiment_delivery_check")]
#[case::coverage("coverage = 1.5", "experiment_coverage_check")]
#[case::empty_title("title = ''", "experiment_title_check")]
#[tokio::test]
async fn experiment_checks_refuse_bad_rows(#[case] assignment: &str, #[case] constraint: &str) {
    let fx = Fx::new().await;
    let id = fx.experiment(1).await;
    let sql = format!("UPDATE experiments.experiment SET {assignment} WHERE id = $1");
    let error = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(id)
        .execute(fx.test.admin())
        .await
        .unwrap_err();
    assert_eq!(
        constraint_of(&error),
        (Some("23514".into()), Some(constraint.into()))
    );
}

#[rstest]
#[case::negative(-0.1)]
#[case::above_one(1.1)]
#[tokio::test]
async fn a_variant_weight_outside_zero_and_one_is_refused(#[case] weight: f64) {
    let fx = Fx::new().await;
    let id = fx.experiment(1).await;
    let error = fx.variant(id, 0, "A", weight).await.unwrap_err();
    assert_eq!(
        constraint_of(&error),
        (Some("23514".into()), Some("variant_weight_check".into()))
    );
    fx.variant(id, 0, "A", 0.5).await.unwrap();
    fx.variant(id, 1, "B", 1.0).await.unwrap();
}

#[tokio::test]
async fn a_variant_key_outside_a_to_d_and_a_second_control_are_refused() {
    let fx = Fx::new().await;
    let id = fx.experiment(1).await;
    let error = fx.variant(id, 0, "E", 0.5).await.unwrap_err();
    assert_eq!(
        constraint_of(&error).1.as_deref(),
        Some("variant_key_check")
    );
    fx.variant(id, 0, "A", 0.5).await.unwrap();
    // Index 0 is the control; a second control is refused by the partial unique index.
    let error = sqlx::query(
        "INSERT INTO experiments.variant (id, experiment_id, idx, key, name, weight, is_control)
         VALUES ($1, $2, 1, 'B', 'Variant', 0.5, true)",
    )
    .bind(Uuid::now_v7())
    .bind(id)
    .execute(fx.test.admin())
    .await
    .unwrap_err();
    assert_eq!(
        constraint_of(&error),
        (Some("23505".into()), Some("one_control_variant".into()))
    );
}

#[rstest]
#[case::role("bystander", "experiment_metric_role_check")]
#[case::primary("primary", "")]
#[tokio::test]
async fn a_metric_role_outside_the_vocabulary_is_refused(
    #[case] role: &str,
    #[case] constraint: &str,
) {
    let fx = Fx::new().await;
    let id = fx.experiment(1).await;
    let result = sqlx::query(
        "INSERT INTO experiments.experiment_metric (id, experiment_id, metric_name, role)
         VALUES ($1, $2, 'Paid conversion', $3)",
    )
    .bind(Uuid::now_v7())
    .bind(id)
    .bind(role)
    .execute(fx.test.admin())
    .await;
    if constraint.is_empty() {
        result.unwrap();
    } else {
        assert_eq!(
            constraint_of(&result.unwrap_err()),
            (Some("23514".into()), Some(constraint.into()))
        );
    }
}

#[tokio::test]
async fn an_experiment_has_at_most_one_primary_metric() {
    let fx = Fx::new().await;
    let id = fx.experiment(1).await;
    let insert = |role: &'static str| {
        let pool = fx.test.admin().clone();
        async move {
            sqlx::query(
                "INSERT INTO experiments.experiment_metric (id, experiment_id, metric_name, role)
                 VALUES ($1, $2, 'Paid conversion', $3)",
            )
            .bind(Uuid::now_v7())
            .bind(id)
            .bind(role)
            .execute(&pool)
            .await
        }
    };
    insert("primary").await.unwrap();
    insert("guardrail").await.unwrap();
    insert("guardrail").await.unwrap();
    let error = insert("primary").await.unwrap_err();
    assert_eq!(
        constraint_of(&error),
        (Some("23505".into()), Some("one_primary_metric".into()))
    );
}

#[rstest]
#[case::boolean("boolean", true)]
#[case::string("string", true)]
#[case::number("number", true)]
#[case::json("json", true)]
#[case::bad("list", false)]
#[tokio::test]
async fn a_flag_type_must_be_one_of_the_four(#[case] flag_type: &str, #[case] ok: bool) {
    let fx = Fx::new().await;
    let result = sqlx::query(
        "INSERT INTO experiments.flag (id, number, key, type, default_value,
          created_by, updated_by, created_via, updated_via, project_id)
         VALUES ($1, 1, 'pricing-annual-default', $2, 'false'::jsonb, $3::uuid, $3::uuid, '{}', '{}',
                 '01930000-0000-7000-8000-00000000de01')",
    )
    .bind(Uuid::now_v7())
    .bind(flag_type)
    .bind(SYSTEM)
    .execute(fx.test.admin())
    .await;
    if ok {
        result.unwrap();
    } else {
        assert_eq!(
            constraint_of(&result.unwrap_err()),
            (Some("23514".into()), Some("flag_type_check".into()))
        );
    }
}

#[rstest]
#[case::uppercase("Pricing")]
#[case::space("pricing annual")]
#[case::leading_dash("-pricing")]
#[case::too_short("p")]
#[tokio::test]
async fn a_flag_key_must_be_a_slug(#[case] key: &str) {
    let fx = Fx::new().await;
    let error = fx.flag(1, key).await.unwrap_err();
    assert_eq!(
        constraint_of(&error),
        (Some("23514".into()), Some("flag_key_check".into()))
    );
}

#[tokio::test]
async fn a_flag_key_is_unique() {
    let fx = Fx::new().await;
    fx.flag(1, "pricing-annual-default").await.unwrap();
    let error = fx.flag(2, "pricing-annual-default").await.unwrap_err();
    assert_eq!(
        constraint_of(&error),
        (Some("23505".into()), Some("flag_project_key".into()))
    );
    fx.flag(3, "onboarding-requirements-first").await.unwrap();
}

async fn alert(fx: &Fx, experiment: Uuid, kind: &str, resolved: bool) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO experiments.alert (id, experiment_id, kind, resolved_at)
         VALUES ($1, $2, $3, CASE WHEN $4 THEN now() END)",
    )
    .bind(Uuid::now_v7())
    .bind(experiment)
    .bind(kind)
    .bind(resolved)
    .execute(fx.test.admin())
    .await
    .map(|_| ())
}

#[tokio::test]
async fn only_one_alert_per_experiment_and_kind_can_be_open() {
    let fx = Fx::new().await;
    let one = fx.experiment(1).await;
    let two = fx.experiment(2).await;
    alert(&fx, one, "srm", false).await.unwrap();
    let error = alert(&fx, one, "srm", false).await.unwrap_err();
    assert_eq!(
        constraint_of(&error),
        (Some("23505".into()), Some("one_open_alert".into()))
    );
    // Another kind, another experiment and resolved history are all fine.
    alert(&fx, one, "guardrail", false).await.unwrap();
    alert(&fx, two, "srm", false).await.unwrap();
    alert(&fx, one, "srm", true).await.unwrap();
    alert(&fx, one, "srm", true).await.unwrap();
    // A resolved alert frees the slot.
    sqlx::query("UPDATE experiments.alert SET resolved_at = now() WHERE experiment_id = $1 AND kind = 'srm' AND resolved_at IS NULL")
        .bind(one)
        .execute(fx.test.admin())
        .await
        .unwrap();
    alert(&fx, one, "srm", false).await.unwrap();
}

#[tokio::test]
async fn an_unknown_alert_kind_is_refused_and_handoff_mismatch_is_allowed() {
    let fx = Fx::new().await;
    let id = fx.experiment(1).await;
    let error = alert(&fx, id, "boredom", false).await.unwrap_err();
    assert_eq!(constraint_of(&error).1.as_deref(), Some("alert_kind_check"));
    alert(&fx, id, "handoff_mismatch", false).await.unwrap();
}

#[tokio::test]
async fn a_decision_names_the_decision_grade_and_the_latest_snapshot() {
    let fx = Fx::new().await;
    let id = fx.experiment(1).await;
    let snapshot = |grade: bool| {
        let pool = fx.test.admin().clone();
        async move {
            let sid = Uuid::now_v7();
            sqlx::query(
                "INSERT INTO experiments.result_snapshot (id, experiment_id, computed_at, kind, stats, decision_grade)
                 VALUES ($1, $2, now(), $3, '{}', $4)",
            )
            .bind(sid)
            .bind(id)
            .bind(if grade { "decision_grade" } else { "scheduled" })
            .bind(grade)
            .execute(&pool)
            .await
            .unwrap();
            sid
        }
    };
    let (grade, latest) = (snapshot(true).await, snapshot(false).await);
    sqlx::query(
        "INSERT INTO experiments.decision (id, experiment_id, outcome, variant_key, rationale, decided_by,
          decision_grade_snapshot_id, latest_snapshot_id)
         VALUES ($1, $2, 'ship', 'B', 'Lift held.', $3::uuid, $4, $5)",
    )
    .bind(Uuid::now_v7())
    .bind(id)
    .bind(SYSTEM)
    .bind(grade)
    .bind(latest)
    .execute(fx.test.admin())
    .await
    .unwrap();
    let error = sqlx::query(
        "INSERT INTO experiments.decision (id, experiment_id, outcome, rationale, decided_by)
         VALUES ($1, $2, 'postpone', 'Later.', $3::uuid)",
    )
    .bind(Uuid::now_v7())
    .bind(id)
    .bind(SYSTEM)
    .execute(fx.test.admin())
    .await
    .unwrap_err();
    assert_eq!(
        constraint_of(&error).1.as_deref(),
        Some("decision_outcome_check")
    );
}

#[tokio::test]
async fn every_d2_table_exists_in_the_experiments_schema() {
    let fx = Fx::new().await;
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT table_name FROM information_schema.tables WHERE table_schema = 'experiments'
         AND table_name <> '_sqlx_migrations' ORDER BY 1",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    for expected in [
        "experiment",
        "variant",
        "experiment_metric",
        "phase",
        "replan",
        "dependency",
        "audience",
        "attribute",
        "result_snapshot",
        "decision",
        "alert",
        "flag",
        "flag_environment",
        "flag_rule",
        "flag_change",
        "layer",
        "layer_allocation",
        "sdk_client",
        "payload",
        "property_aa",
        "apply_ledger",
        "tool_request",
        "processed_event",
    ] {
        assert!(
            tables.iter().any(|t| t == expected),
            "missing {expected}: {tables:?}"
        );
    }
    let schemas: Vec<String> =
        sqlx::query_scalar("SELECT schema_name FROM information_schema.schemata WHERE schema_name IN ('ab', 'experiments')")
            .fetch_all(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(schemas, ["experiments"]);
}

/// Retention plan D7: the autovacuum and fillfactor profile of every approved `ab` table.
#[tokio::test]
async fn ab_tables_carry_their_autovacuum_profile() {
    let test = wrapt_testkit::TestDb::new().await.unwrap();
    let cases: &[(&str, &[&str])] = &[
        (
            "experiments.tool_request",
            &[
                "autovacuum_vacuum_scale_factor=0.01",
                "autovacuum_vacuum_threshold=100",
                "fillfactor=70",
            ],
        ),
        (
            "experiments.processed_event",
            &[
                "autovacuum_analyze_scale_factor=0.1",
                "autovacuum_vacuum_insert_scale_factor=0.05",
                "autovacuum_vacuum_scale_factor=0.02",
            ],
        ),
    ];
    for (table, expected) in cases {
        let mut options: Vec<String> =
            sqlx::query_scalar("SELECT unnest(reloptions) FROM pg_class WHERE oid = $1::regclass")
                .bind(table)
                .fetch_all(test.admin())
                .await
                .unwrap();
        options.sort();
        assert_eq!(options, *expected, "{table}");
    }
}

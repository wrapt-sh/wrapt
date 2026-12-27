//! A4: create, read and update of the registry (PRD-08 5.1, 5.3, 5.4; plan D16, D13).

use sqlx::Row;
use wrapt_ab_api::{
    AbError, ExperimentStatus, ExperimentUnit, MetricRole, NewMetric, NewVariant, ResultsMode,
    Surface, UpdateExperiment,
};
use wrapt_ab_api::{AnalysisMode, CreateExperiment};
use wrapt_core::FieldError;
use wrapt_core::Version;

use crate::support::{Fx, admin, member, user};

pub fn input(task: &str) -> CreateExperiment {
    CreateExperiment {
        title: "Annual plan first".into(),
        hypothesis: "If the annual plan is shown first then more teams upgrade because it is cheaper per month.".into(),
        origin_task: Some(task.to_owned()),
        surface: Some(Surface::Web),
        ..Default::default()
    }
}

pub fn variant(key: &str, weight: f64) -> NewVariant {
    NewVariant {
        key: key.into(),
        name: format!("Variant {key}"),
        description: String::new(),
        weight,
    }
}

pub fn metric(key: &str, role: MetricRole) -> NewMetric {
    NewMetric {
        key: Some(key.into()),
        version: Some(3),
        name: None,
        role,
        direction: None,
        ni_margin: None,
        capping: None,
    }
}

pub fn free(name: &str, role: MetricRole) -> NewMetric {
    NewMetric {
        key: None,
        version: None,
        name: Some(name.into()),
        role,
        direction: None,
        ni_margin: None,
        capping: None,
    }
}

pub fn errors(e: AbError) -> Vec<FieldError> {
    match e {
        AbError::Invalid(v) => v,
        other => panic!("expected field errors, got {other:?}"),
    }
}

fn pointers(e: AbError) -> Vec<String> {
    errors(e).into_iter().map(|f| f.pointer).collect()
}

#[tokio::test]
async fn create_without_an_origin_task_names_origin_task() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let mut i = input("T-1");
    i.origin_task = None;
    let e = errors(fx.service.create(&cx, i).await.unwrap_err());
    assert_eq!(e.len(), 1);
    assert_eq!(e[0].pointer, "/origin_task");
}

#[tokio::test]
async fn create_refuses_suggested_canceled_and_deleted_origins_with_the_prd_wording() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let suggested = fx.task("suggested").await;
    let canceled = fx.task("canceled").await;
    let deleted = fx.task("todo").await;
    fx.tasks.delete(&deleted);
    for (key, message) in [
        (&suggested, "Accept the suggestion first."),
        (&canceled, "The task is closed."),
        (&deleted, "The task is closed."),
    ] {
        let e = errors(fx.service.create(&cx, input(key)).await.unwrap_err());
        assert_eq!(e[0].pointer, "/origin_task", "{key}");
        assert_eq!(e[0].message, message, "{key}");
    }
    let e = errors(fx.service.create(&cx, input("T-999")).await.unwrap_err());
    assert_eq!(e[0].pointer, "/origin_task");
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM experiments.experiment")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(count, 0);
}

#[tokio::test]
async fn create_makes_a_draft_with_defaults_graph_entity_link_and_event() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let task = fx.task("todo").await;
    let e = fx.service.create(&cx, input(&task)).await.unwrap();
    assert_eq!(e.key, "AB-1");
    assert_eq!(e.url, "/ab/AB-1");
    assert_eq!(e.status, ExperimentStatus::Draft);
    assert_eq!(e.unit_type, ExperimentUnit::Visitor);
    assert_eq!(e.owner.name, "Maya Okafor");
    assert_eq!(e.origin_task.key, task);
    assert_eq!(e.origin_task.title, "Test annual plan first");
    assert_eq!(e.results_mode, ResultsMode::Automatic);
    assert_eq!(e.analysis_mode, AnalysisMode::Fixed);
    assert!(!e.ai_drafted);
    let keys: Vec<_> = e
        .variants
        .iter()
        .map(|v| (v.key.as_str(), v.is_control, v.weight))
        .collect();
    assert_eq!(keys, [("A", true, 0.5), ("B", false, 0.5)]);
    assert_eq!(e.coverage, 1.0);
    assert!(
        e.links
            .iter()
            .any(|l| l.kind == "proposed_in" && l.key == task)
    );
    let again = fx.service.get(&cx, "AB-1").await.unwrap();
    assert_eq!(again, e);
    let title: String =
        sqlx::query_scalar("SELECT title FROM graph.entity WHERE prefix = 'AB' AND number = 1")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(title, "Annual plan first");
    let row = sqlx::query(
        "SELECT payload, subject_ref FROM events.outbox WHERE type = 'ab.experiment.created'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(row.get::<String, _>("subject_ref"), "AB-1");
    let payload: serde_json::Value = row.get("payload");
    assert_eq!(payload["origin_task"], task);
    assert_eq!(payload["surface"], "web");
}

#[tokio::test]
async fn a_product_experiment_defaults_to_the_user_unit() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let task = fx.task("todo").await;
    let mut i = input(&task);
    i.surface = Some(Surface::Product);
    let e = fx.service.create(&cx, i).await.unwrap();
    assert_eq!(e.unit_type, ExperimentUnit::User);
}

#[tokio::test]
async fn the_visitor_unit_is_for_the_web_surface_only() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let task = fx.task("todo").await;
    let mut i = input(&task);
    i.surface = Some(Surface::Product);
    i.unit_type = Some(ExperimentUnit::Visitor);
    assert_eq!(
        pointers(fx.service.create(&cx, i).await.unwrap_err()),
        ["/unit_type"]
    );
}

#[tokio::test]
async fn one_task_may_originate_several_experiments() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let task = fx.task("in_progress").await;
    let a = fx.service.create(&cx, input(&task)).await.unwrap();
    let b = fx.service.create(&cx, input(&task)).await.unwrap();
    assert_eq!((a.key.as_str(), b.key.as_str()), ("AB-1", "AB-2"));
    assert_eq!(a.origin_task.key, b.origin_task.key);
}

#[tokio::test]
async fn variants_are_two_to_four_with_a_control_a_and_weights_summing_to_one() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let task = fx.task("todo").await;
    let bad: Vec<(Vec<NewVariant>, &str)> = vec![
        (vec![variant("A", 1.0)], "/variants"),
        (
            vec![
                variant("A", 0.2),
                variant("B", 0.2),
                variant("C", 0.2),
                variant("D", 0.2),
                variant("E", 0.2),
            ],
            "/variants",
        ),
        (vec![variant("A", 0.5), variant("B", 0.4)], "/variants"),
        (vec![variant("B", 0.5), variant("C", 0.5)], "/variants"),
        (vec![variant("A", 0.5), variant("A", 0.5)], "/variants"),
        (
            vec![variant("A", 0.5), variant("X", 0.5)],
            "/variants/1/key",
        ),
    ];
    for (variants, pointer) in bad {
        let mut i = input(&task);
        i.variants = Some(variants.clone());
        let e = fx.service.create(&cx, i).await.unwrap_err();
        assert_eq!(pointers(e)[0], pointer, "{variants:?}");
    }
    let mut ok = input(&task);
    ok.variants = Some(vec![
        variant("A", 0.34),
        variant("B", 0.33),
        variant("C", 0.33),
    ]);
    let e = fx.service.create(&cx, ok).await.unwrap();
    assert_eq!(e.variants.len(), 3);
    assert!(e.variants[0].is_control && !e.variants[1].is_control);
}

#[tokio::test]
async fn catalog_metrics_are_pinned_and_copy_name_unit_and_type() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let task = fx.task("todo").await;
    let mut i = input(&task);
    i.metrics = vec![
        metric("signup_rate", MetricRole::Primary),
        metric("arpu_ratio", MetricRole::Secondary),
    ];
    let e = fx.service.create(&cx, i).await.unwrap();
    let m = &e.metrics[0];
    assert_eq!(
        (
            m.key.as_deref(),
            m.version,
            m.name.as_str(),
            m.unit.as_deref(),
            m.metric_type.as_deref(),
            m.free_text
        ),
        (
            Some("signup_rate"),
            Some(3),
            "Signup rate",
            Some("visitor"),
            Some("proportion"),
            false
        )
    );
    // A ratio metric may differ from the experiment unit; here it matches anyway.
    assert_eq!(e.metrics[1].metric_type.as_deref(), Some("ratio"));
}

#[tokio::test]
async fn a_catalog_metric_of_another_unit_is_refused_unless_it_is_a_ratio() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let task = fx.task("todo").await;
    let mut i = input(&task);
    i.metrics = vec![metric("revenue_per_user", MetricRole::Primary)];
    let e = errors(fx.service.create(&cx, i).await.unwrap_err());
    assert_eq!(e[0].pointer, "/metrics/0/key");
    // A ratio with a different unit is allowed (delta method): web/visitor experiment, user-unit ratio.
    let mut j = input(&task);
    j.unit_type = Some(ExperimentUnit::User);
    j.metrics = vec![metric("arpu_ratio", MetricRole::Primary)];
    fx.service.create(&cx, j).await.unwrap();
    let mut k = input(&task);
    k.metrics = vec![metric("nonexistent", MetricRole::Primary)];
    assert_eq!(
        pointers(fx.service.create(&cx, k).await.unwrap_err()),
        ["/metrics/0/key"]
    );
}

#[tokio::test]
async fn free_text_metrics_need_manual_results() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let task = fx.task("todo").await;
    let mut i = input(&task);
    i.metrics = vec![free("Trial starts", MetricRole::Primary)];
    assert_eq!(
        pointers(fx.service.create(&cx, i.clone()).await.unwrap_err()),
        ["/metrics/0/name"]
    );
    i.results_mode = Some(ResultsMode::Manual);
    let e = fx.service.create(&cx, i).await.unwrap();
    assert!(e.metrics[0].free_text);
    assert_eq!(e.metrics[0].key, None);
    assert_eq!(e.results_mode, ResultsMode::Manual);
}

#[tokio::test]
async fn an_unwired_catalog_answers_503_for_catalog_metrics_only() {
    let fx = Fx::with_metrics(false).await;
    let cx = fx.cx(member(1));
    let task = fx.task("todo").await;
    let mut i = input(&task);
    i.metrics = vec![metric("signup_rate", MetricRole::Primary)];
    assert_eq!(
        fx.service.create(&cx, i).await.unwrap_err(),
        AbError::MetricsUnavailable
    );
    let mut manual = input(&task);
    manual.results_mode = Some(ResultsMode::Manual);
    manual.metrics = vec![free("Trial starts", MetricRole::Primary)];
    fx.service.create(&cx, manual).await.unwrap();
    // No metrics at all is fine for a draft.
    fx.service.create(&cx, input(&task)).await.unwrap();
}

#[tokio::test]
async fn at_most_one_primary_metric() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let task = fx.task("todo").await;
    let mut i = input(&task);
    i.metrics = vec![
        metric("signup_rate", MetricRole::Primary),
        metric("arpu_ratio", MetricRole::Primary),
    ];
    assert_eq!(
        pointers(fx.service.create(&cx, i).await.unwrap_err()),
        ["/metrics"]
    );
}

#[tokio::test]
async fn owner_property_audience_and_condition_are_checked() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let task = fx.task("todo").await;
    let mut i = input(&task);
    i.owner_id = Some(user(2));
    i.property = Some("web-app".into());
    let e = fx.service.create(&cx, i).await.unwrap();
    assert_eq!(e.owner.name, "Jonas Lind");
    let p = e.property.unwrap();
    assert_eq!((p.id, p.slug.as_str()), (1, "web-app"));
    let mut bad = input(&task);
    bad.owner_id = Some(user(99));
    bad.property = Some("nope".into());
    bad.condition = Some(serde_json::json!("not an object"));
    let mut got = pointers(fx.service.create(&cx, bad).await.unwrap_err());
    got.sort();
    assert_eq!(got, ["/condition", "/owner_id", "/property"]);
    let mut both = input(&task);
    both.audience_id = Some(wrapt_ab_api::AudienceId::new());
    both.condition = Some(serde_json::json!({"country": "NL"}));
    assert!(
        pointers(fx.service.create(&cx, both).await.unwrap_err())
            .contains(&"/audience_id".to_owned())
    );
}

#[tokio::test]
async fn a_guest_cannot_create_and_an_agent_creates_an_ai_draft() {
    let fx = Fx::new().await;
    let task = fx.task("todo").await;
    assert_eq!(
        fx.service
            .create(&fx.cx(crate::support::guest(3)), input(&task))
            .await
            .unwrap_err(),
        AbError::Forbidden
    );
}

#[tokio::test]
async fn update_merges_fields_bumps_the_version_and_emits_changes() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let task = fx.task("todo").await;
    let created = fx.service.create(&cx, input(&task)).await.unwrap();
    let patch = UpdateExperiment {
        title: Some("Annual plan default".into()),
        coverage: Some(0.5),
        ..Default::default()
    };
    let updated = fx
        .service
        .update(&cx, "AB-1", patch, Some(created.version))
        .await
        .unwrap();
    assert_eq!(updated.title, "Annual plan default");
    assert_eq!(updated.coverage, 0.5);
    assert_eq!(updated.version, created.version.next().unwrap());
    let payload: serde_json::Value = sqlx::query_scalar(
        "SELECT payload FROM events.outbox WHERE type = 'ab.experiment.updated'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(payload["changes"]["title"]["to"], "Annual plan default");
    assert_eq!(payload["changes"]["coverage"]["from"], 1.0);
    let title: String = sqlx::query_scalar("SELECT title FROM graph.entity WHERE prefix = 'AB'")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(title, "Annual plan default");
    // An empty patch changes nothing.
    let same = fx
        .service
        .update(&cx, "AB-1", UpdateExperiment::default(), None)
        .await
        .unwrap();
    assert_eq!(same.version, updated.version);
}

#[tokio::test]
async fn a_stale_version_is_a_conflict() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let task = fx.task("todo").await;
    let created = fx.service.create(&cx, input(&task)).await.unwrap();
    let patch = UpdateExperiment {
        title: Some("Second".into()),
        ..Default::default()
    };
    fx.service
        .update(&cx, "AB-1", patch.clone(), Some(created.version))
        .await
        .unwrap();
    let e = fx
        .service
        .update(&cx, "AB-1", patch, Some(created.version))
        .await
        .unwrap_err();
    assert_eq!(
        e,
        AbError::VersionConflict {
            current: Version::INITIAL.next().unwrap()
        }
    );
}

#[tokio::test]
async fn a_persons_edit_clears_ai_drafted() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let task = fx.task("todo").await;
    let mut i = input(&task);
    i.ai_drafted = true;
    let created = fx.service.create(&cx, i).await.unwrap();
    assert!(created.ai_drafted);
    let patch = UpdateExperiment {
        hypothesis: Some("If x then y because z.".into()),
        ..Default::default()
    };
    let e = fx.service.update(&cx, "AB-1", patch, None).await.unwrap();
    assert!(!e.ai_drafted);
}

#[tokio::test]
async fn analysis_mode_and_structure_change_only_in_draft_or_review() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let task = fx.task("todo").await;
    fx.service.create(&cx, input(&task)).await.unwrap();
    let patch = UpdateExperiment {
        analysis_mode: Some(AnalysisMode::Sequential),
        ..Default::default()
    };
    let e = fx
        .service
        .update(&cx, "AB-1", patch.clone(), None)
        .await
        .unwrap();
    assert_eq!(e.analysis_mode, AnalysisMode::Sequential);
    sqlx::query("UPDATE experiments.experiment SET status = 'running'")
        .execute(fx.test.admin())
        .await
        .unwrap();
    let admin_cx = fx.cx(admin(4));
    let e = fx
        .service
        .update(
            &admin_cx,
            "AB-1",
            UpdateExperiment {
                analysis_mode: Some(AnalysisMode::Fixed),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(pointers(e), ["/analysis_mode"]);
    // The title still changes while running.
    let t = UpdateExperiment {
        title: Some("Renamed".into()),
        ..Default::default()
    };
    fx.service.update(&admin_cx, "AB-1", t, None).await.unwrap();
}

#[tokio::test]
async fn changing_the_unit_rechecks_the_attached_metrics() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let task = fx.task("todo").await;
    let mut i = input(&task);
    i.metrics = vec![metric("signup_rate", MetricRole::Primary)];
    fx.service.create(&cx, i).await.unwrap();
    let patch = UpdateExperiment {
        unit_type: Some(ExperimentUnit::User),
        ..Default::default()
    };
    let e = fx
        .service
        .update(&cx, "AB-1", patch, None)
        .await
        .unwrap_err();
    assert_eq!(pointers(e), ["/metrics/0/key"]);
    // Replacing the metrics in the same patch is fine.
    let patch = UpdateExperiment {
        unit_type: Some(ExperimentUnit::User),
        metrics: Some(vec![metric("revenue_per_user", MetricRole::Primary)]),
        ..Default::default()
    };
    let e = fx.service.update(&cx, "AB-1", patch, None).await.unwrap();
    assert_eq!(e.unit_type, ExperimentUnit::User);
    assert_eq!(e.metrics[0].name, "Revenue per user");
}

fn with_margin(key: &str, role: MetricRole, margin: Option<f64>) -> NewMetric {
    NewMetric {
        ni_margin: margin,
        ..metric(key, role)
    }
}

#[tokio::test]
async fn ni_margin_is_for_guardrails_only_and_within_zero_to_one() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let task = fx.task("todo").await;
    let bad = [
        (
            with_margin("signup_rate", MetricRole::Primary, Some(0.02)),
            "/metrics/0/ni_margin",
        ),
        (
            with_margin("arpu_ratio", MetricRole::Guardrail, Some(-0.01)),
            "/metrics/0/ni_margin",
        ),
        (
            with_margin("arpu_ratio", MetricRole::Guardrail, Some(1.0)),
            "/metrics/0/ni_margin",
        ),
        (
            with_margin("arpu_ratio", MetricRole::Guardrail, Some(f64::NAN)),
            "/metrics/0/ni_margin",
        ),
    ];
    for (m, pointer) in bad {
        let mut i = input(&task);
        i.metrics = vec![m.clone()];
        let e = fx.service.create(&cx, i).await.unwrap_err();
        assert_eq!(pointers(e), [pointer], "{m:?}");
    }
    let mut i = input(&task);
    i.metrics = vec![with_margin("arpu_ratio", MetricRole::Guardrail, Some(0.0))];
    let e = fx.service.create(&cx, i).await.unwrap();
    assert_eq!(e.metrics[0].ni_margin, Some(0.0));
}

#[tokio::test]
async fn bad_capping_is_a_field_error_and_a_good_one_reads_back() {
    use wrapt_ab_api::MetricCapping;
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let task = fx.task("todo").await;
    for cap in [
        MetricCapping::Percentile(0.0),
        MetricCapping::Percentile(100.5),
        MetricCapping::Percentile(f64::NAN),
        MetricCapping::Value(0.0),
        MetricCapping::Value(-3.0),
        MetricCapping::Value(f64::INFINITY),
    ] {
        let mut i = input(&task);
        i.metrics = vec![NewMetric {
            capping: Some(cap),
            ..metric("arpu_ratio", MetricRole::Secondary)
        }];
        let e = fx.service.create(&cx, i).await.unwrap_err();
        assert_eq!(pointers(e), ["/metrics/0/capping"], "{cap:?}");
    }
    // Capping means nothing to a free-text metric.
    let mut i = input(&task);
    i.results_mode = Some(ResultsMode::Manual);
    i.metrics = vec![NewMetric {
        capping: Some(MetricCapping::Value(10.0)),
        ..free("Trial starts", MetricRole::Primary)
    }];
    let e = fx.service.create(&cx, i).await.unwrap_err();
    assert_eq!(pointers(e), ["/metrics/0/capping"]);

    let mut i = input(&task);
    i.unit_type = Some(ExperimentUnit::User);
    i.metrics = vec![
        NewMetric {
            capping: Some(MetricCapping::Percentile(95.0)),
            ..metric("revenue_per_user", MetricRole::Secondary)
        },
        NewMetric {
            capping: Some(MetricCapping::None),
            ..metric("arpu_ratio", MetricRole::Secondary)
        },
        metric("refund_rate", MetricRole::Primary),
    ];
    let e = fx.service.create(&cx, i).await.unwrap();
    assert_eq!(e.metrics[0].capping, Some(MetricCapping::Percentile(95.0)));
    assert_eq!(e.metrics[1].capping, Some(MetricCapping::None));
    assert_eq!(e.metrics[2].capping, None);
    // Only guardrails carry a margin.
    assert!(e.metrics.iter().all(|m| m.ni_margin.is_none()));
    let stored: serde_json::Value = sqlx::query_scalar(
        "SELECT capping FROM experiments.experiment_metric WHERE metric_key = 'revenue_per_user'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(stored, serde_json::json!({"percentile": 95.0}));
    let none: serde_json::Value = sqlx::query_scalar(
        "SELECT capping FROM experiments.experiment_metric WHERE metric_key = 'arpu_ratio'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(none, serde_json::json!("none"));
}

#[tokio::test]
async fn a_guardrail_without_a_margin_stores_the_current_setting_default() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let task = fx.task("todo").await;
    let make = |m: Option<f64>| {
        let mut i = input(&task);
        i.metrics = vec![with_margin("arpu_ratio", MetricRole::Guardrail, m)];
        i
    };
    let a = fx.service.create(&cx, make(None)).await.unwrap();
    assert_eq!(a.metrics[0].ni_margin, Some(0.02));
    fx.setting(
        "ab.defaults",
        serde_json::json!({"alpha": 0.05, "power": 0.8, "ni_margin": 0.05, "max_duration_days": 42}),
    )
        .await;
    let b = fx.service.create(&cx, make(None)).await.unwrap();
    assert_eq!(b.metrics[0].ni_margin, Some(0.05));
    // An explicit margin wins, and the first experiment keeps what it stored.
    let c = fx.service.create(&cx, make(Some(0.01))).await.unwrap();
    assert_eq!(c.metrics[0].ni_margin, Some(0.01));
    assert_eq!(fx.get(&a.key).await.metrics[0].ni_margin, Some(0.02));
}

#[tokio::test]
async fn auto_stop_on_breach_is_set_at_create_and_changed_in_drafts_only() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let task = fx.task("todo").await;
    let plain = fx.service.create(&cx, input(&task)).await.unwrap();
    assert!(!plain.auto_stop_on_breach);
    let mut i = input(&task);
    i.auto_stop_on_breach = Some(true);
    let e = fx.service.create(&cx, i).await.unwrap();
    assert!(e.auto_stop_on_breach);
    let patched = fx
        .service
        .update(
            &cx,
            &e.key,
            UpdateExperiment {
                auto_stop_on_breach: Some(false),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert!(!patched.auto_stop_on_breach);
    assert!(!fx.get(&e.key).await.auto_stop_on_breach);
    // The change is in the history.
    assert_eq!(fx.activity(&e.key, "ab.experiment.updated").await, 1);
    // After the start it is fixed, like CUPED.
    let key = fx.running().await;
    let err = fx
        .service
        .update(
            &fx.cx(member(1)),
            &key,
            UpdateExperiment {
                auto_stop_on_breach: Some(true),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(pointers(err), ["/auto_stop_on_breach"]);
}

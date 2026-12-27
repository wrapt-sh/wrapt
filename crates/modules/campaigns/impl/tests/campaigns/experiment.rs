//! The holdout and the A/B link (CM7a group C): set, get, replace and clear through the one
//! `setExperiment` action, validation, the lift rule against a fake A/B port, edit rights,
//! `If-Match`, the version and the activity entry, and the HTTP route shape.

use serde_json::{Value, json};
use sqlx::Row;
use wrapt_campaigns::ports::{ResultsFacts, SnapshotFacts, TreatmentFacts};
use wrapt_campaigns_api::{
    CampaignExperiment, CampaignLiftUnavailable, CampaignSetExperiment, CampaignsError,
};

use crate::support::http::Api;
use crate::support::{Fx, cmd, member, version};

fn set(v: Value) -> CampaignSetExperiment {
    cmd(v)
}

fn holdout() -> Value {
    json!({"audience": "Accounts in the EMEA mid-market list", "size_pct": 10, "duration_days": 30, "note": "Same offer, no emails"})
}

fn snapshot(grade: bool, at: &str, lifts: &[f64]) -> SnapshotFacts {
    SnapshotFacts {
        decision_grade: grade,
        computed_at: at.parse().unwrap(),
        primary_metric: Some("Trial starts".into()),
        treatments: lifts
            .iter()
            .enumerate()
            .map(|(i, l)| TreatmentFacts {
                variant: char::from(b'B' + u8::try_from(i).unwrap()).to_string(),
                lift: Some(*l),
                ci_low: Some(l - 0.04),
                ci_high: Some(l + 0.04),
            })
            .collect(),
    }
}

fn results(snapshots: Vec<SnapshotFacts>) -> ResultsFacts {
    ResultsFacts {
        has_primary: true,
        srm: false,
        level: 0.95,
        snapshots,
    }
}

async fn number_version(fx: &Fx, key: &str) -> i64 {
    sqlx::query_scalar("SELECT version FROM campaigns.campaign WHERE number = $1")
        .bind(key.trim_start_matches("MC-").parse::<i64>().unwrap())
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn a_campaign_starts_with_no_experiment() {
    let fx = Fx::new().await;
    let c = fx.draft(&member(1), "Plain").await;
    let e = fx
        .service
        .experiment(&fx.cx(member(1)), &c.key)
        .await
        .unwrap();
    assert_eq!(
        e,
        CampaignExperiment {
            ab: None,
            holdout: None,
            lift: None,
            lift_unavailable: None
        }
    );
    assert_eq!(
        fx.service
            .experiment(&fx.cx(member(1)), "MC-999")
            .await
            .unwrap_err(),
        CampaignsError::NotFound
    );
}

#[tokio::test]
async fn a_holdout_is_stored_replaced_cleared_and_has_no_lift() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let c = fx.draft(&member(1), "Holdout").await;

    let (e, v1) = fx
        .service
        .set_experiment(&cx, &c.key, set(json!({"holdout": holdout()})), version(&c))
        .await
        .unwrap();
    assert_eq!(e.holdout.as_ref().unwrap().size_pct, 10);
    assert!(e.ab.is_none() && e.lift.is_none() && e.lift_unavailable.is_none());
    assert_eq!(v1, c.version.next().unwrap());
    assert_eq!(fx.service.experiment(&cx, &c.key).await.unwrap(), e);

    // Replacement: the new holdout wins, trimmed.
    let (e, v2) = fx
        .service
        .set_experiment(
            &cx,
            &c.key,
            set(json!({"holdout": {"audience": "  Trial users  ", "size_pct": 5, "duration_days": 14}})),
            Some(v1),
        )
        .await
        .unwrap();
    let h = e.holdout.unwrap();
    assert_eq!(
        (h.audience.as_str(), h.size_pct, h.note),
        ("Trial users", 5, None)
    );
    assert!(v2 > v1);

    // Both null clears it; clearing again changes nothing and keeps the version.
    let (e, v3) = fx
        .service
        .set_experiment(
            &cx,
            &c.key,
            set(json!({"ab_key": null, "holdout": null})),
            Some(v2),
        )
        .await
        .unwrap();
    assert!(e.holdout.is_none());
    assert!(v3 > v2);
    let (_, v4) = fx
        .service
        .set_experiment(&cx, &c.key, set(json!({})), Some(v3))
        .await
        .unwrap();
    assert_eq!(v4, v3);
}

#[tokio::test]
async fn the_version_advances_and_an_activity_entry_is_written_without_the_holdout_text() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let c = fx.draft(&member(1), "Versions").await;
    fx.service
        .set_experiment(&cx, &c.key, set(json!({"holdout": holdout()})), None)
        .await
        .unwrap();
    assert_eq!(number_version(&fx, &c.key).await, c.version.get() + 1);
    let payloads: Vec<Value> = fx
        .events("campaigns.campaign.updated")
        .await
        .iter()
        .map(|r| r.get("payload"))
        .filter(|p: &Value| p["changes"].get("experiment").is_some())
        .collect();
    assert_eq!(payloads.len(), 1);
    assert_eq!(
        payloads[0]["changes"]["experiment"]["to"],
        json!({"ab_key": null, "holdout": true})
    );
    assert!(!payloads[0].to_string().contains("EMEA"));
}

#[tokio::test]
async fn holdout_and_link_bounds_are_validated() {
    let fx = Fx::new().await;
    fx.experiments.add("AB-1", "Pricing page", "running");
    let cx = fx.cx(member(1));
    let c = fx.draft(&member(1), "Bounds").await;
    let before = fx.event_count("campaigns.campaign.updated").await;
    let bad = |h: Value| set(json!({"holdout": h}));
    let h = |audience: &str, pct: u64, days: u64| json!({"audience": audience, "size_pct": pct, "duration_days": days});
    for (body, pointer) in [
        (bad(h("", 10, 30)), "/holdout/audience"),
        (bad(h("   ", 10, 30)), "/holdout/audience"),
        (bad(h(&"x".repeat(501), 10, 30)), "/holdout/audience"),
        (bad(h("ok", 0, 30)), "/holdout/size_pct"),
        (bad(h("ok", 51, 30)), "/holdout/size_pct"),
        (bad(h("ok", 10, 0)), "/holdout/duration_days"),
        (bad(h("ok", 10, 366)), "/holdout/duration_days"),
        (
            set(
                json!({"holdout": {"audience": "ok", "size_pct": 10, "duration_days": 30, "note": "n".repeat(2001)}}),
            ),
            "/holdout/note",
        ),
        (set(json!({"ab_key": "pricing"})), "/ab_key"),
        (set(json!({"ab_key": "AB-"})), "/ab_key"),
        (set(json!({"ab_key": "AB-1", "holdout": holdout()})), "/"),
    ] {
        let CampaignsError::Invalid(errors) = fx
            .service
            .set_experiment(&cx, &c.key, body, None)
            .await
            .unwrap_err()
        else {
            panic!("expected a validation error for {pointer}")
        };
        assert_eq!(errors[0].pointer, pointer);
    }
    // The edges are accepted.
    for (pct, days) in [(1_u64, 1_u64), (50, 365)] {
        fx.service
            .set_experiment(&cx, &c.key, bad(h("ok", pct, days)), None)
            .await
            .unwrap();
    }
    assert_eq!(
        fx.event_count("campaigns.campaign.updated").await,
        before + 2
    );
}

#[tokio::test]
async fn an_unknown_or_unreadable_test_is_refused_and_a_known_one_links() {
    let fx = Fx::new().await;
    fx.experiments.add("AB-1", "Pricing page", "running");
    let cx = fx.cx(member(1));
    let c = fx.draft(&member(1), "Link").await;
    for key in ["AB-404", "AB-2"] {
        fx.experiments.add("AB-2", "Hidden", "draft");
        fx.experiments.hide("AB-2");
        assert_eq!(
            fx.service
                .set_experiment(&cx, &c.key, set(json!({"ab_key": key})), None)
                .await
                .unwrap_err(),
            CampaignsError::UnknownExperiment
        );
    }
    assert_eq!(number_version(&fx, &c.key).await, c.version.get());

    let (e, _) = fx
        .service
        .set_experiment(&cx, &c.key, set(json!({"ab_key": "AB-1"})), None)
        .await
        .unwrap();
    let ab = e.ab.unwrap();
    assert_eq!(
        (
            ab.key.as_str(),
            ab.title.as_str(),
            ab.status.as_str(),
            ab.url.as_str()
        ),
        ("AB-1", "Pricing page", "running", "/ab/AB-1")
    );
    // No results yet.
    assert_eq!(e.lift_unavailable, Some(CampaignLiftUnavailable::NoResults));

    // Switching to a holdout drops the link (one of the two at most).
    let (e, _) = fx
        .service
        .set_experiment(&cx, &c.key, set(json!({"holdout": holdout()})), None)
        .await
        .unwrap();
    assert!(e.ab.is_none() && e.holdout.is_some());
    let key: Option<String> =
        sqlx::query_scalar("SELECT ab_key FROM campaigns.campaign WHERE number = $1")
            .bind(c.key.trim_start_matches("MC-").parse::<i64>().unwrap())
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(key, None);
}

#[tokio::test]
async fn the_database_refuses_both_a_link_and_a_holdout() {
    let fx = Fx::new().await;
    let c = fx.draft(&member(1), "Both").await;
    let r = sqlx::query(
        "UPDATE campaigns.campaign SET ab_key = 'AB-1', holdout = '{}' WHERE number = $1",
    )
    .bind(c.key.trim_start_matches("MC-").parse::<i64>().unwrap())
    .execute(fx.test.admin())
    .await;
    assert!(r.is_err());
}

#[tokio::test]
async fn the_lift_comes_from_the_decision_grade_snapshot_else_the_latest_interim() {
    let fx = Fx::new().await;
    fx.experiments.add("AB-1", "Pricing page", "running");
    let cx = fx.cx(member(1));
    let c = fx.draft(&member(1), "Lift").await;
    fx.service
        .set_experiment(&cx, &c.key, set(json!({"ab_key": "AB-1"})), None)
        .await
        .unwrap();

    fx.experiments.set_results(
        "AB-1",
        results(vec![
            snapshot(false, "2026-11-01T00:00:00Z", &[0.20]),
            snapshot(true, "2026-10-28T00:00:00Z", &[0.12]),
        ]),
    );
    let e = fx.service.experiment(&cx, &c.key).await.unwrap();
    let lift = e.lift.unwrap();
    assert!((lift.relative_lift - 0.12).abs() < 1e-9);
    assert_eq!(
        (
            lift.metric.as_str(),
            lift.variant.as_str(),
            lift.level,
            lift.interim,
            lift.label.as_str()
        ),
        ("Trial starts", "B", 0.95, false, "causal")
    );
    assert!((lift.ci_low - 0.08).abs() < 1e-9 && (lift.ci_high - 0.16).abs() < 1e-9);
    assert!(e.lift_unavailable.is_none());

    fx.experiments.set_results(
        "AB-1",
        results(vec![
            snapshot(false, "2026-10-30T00:00:00Z", &[0.05]),
            snapshot(false, "2026-11-01T00:00:00Z", &[0.20]),
        ]),
    );
    let lift = fx
        .service
        .experiment(&cx, &c.key)
        .await
        .unwrap()
        .lift
        .unwrap();
    assert!(lift.interim);
    assert!((lift.relative_lift - 0.20).abs() < 1e-9);
}

#[tokio::test]
async fn the_lift_is_withheld_for_srm_several_treatments_no_results_and_no_primary() {
    let fx = Fx::new().await;
    fx.experiments.add("AB-1", "Pricing page", "running");
    let cx = fx.cx(member(1));
    let c = fx.draft(&member(1), "Withheld").await;
    fx.service
        .set_experiment(&cx, &c.key, set(json!({"ab_key": "AB-1"})), None)
        .await
        .unwrap();
    let ok = snapshot(true, "2026-10-28T00:00:00Z", &[0.12]);
    let cases = [
        (results(vec![]), CampaignLiftUnavailable::NoResults),
        (
            ResultsFacts {
                srm: true,
                ..results(vec![ok.clone()])
            },
            CampaignLiftUnavailable::Srm,
        ),
        (
            results(vec![snapshot(true, "2026-10-28T00:00:00Z", &[0.1, 0.2])]),
            CampaignLiftUnavailable::MultipleTreatments,
        ),
        (
            ResultsFacts {
                has_primary: false,
                ..results(vec![ok])
            },
            CampaignLiftUnavailable::NoPrimaryMetric,
        ),
    ];
    for (facts, why) in cases {
        fx.experiments.set_results("AB-1", facts);
        let e = fx.service.experiment(&cx, &c.key).await.unwrap();
        assert!(e.lift.is_none());
        assert_eq!(e.lift_unavailable, Some(why));
        assert!(e.ab.is_some());
    }
}

#[tokio::test]
async fn the_test_is_hidden_from_a_caller_who_cannot_read_it_and_a_port_failure_is_unavailable() {
    let fx = Fx::new().await;
    fx.experiments.add("AB-1", "Pricing page", "running");
    fx.experiments.set_results(
        "AB-1",
        results(vec![snapshot(true, "2026-10-28T00:00:00Z", &[0.12])]),
    );
    let cx = fx.cx(member(1));
    let c = fx.draft(&member(1), "Hidden").await;
    fx.service
        .set_experiment(&cx, &c.key, set(json!({"ab_key": "AB-1"})), None)
        .await
        .unwrap();
    fx.experiments.hide("AB-1");
    let e = fx.service.experiment(&cx, &c.key).await.unwrap();
    assert!(e.ab.is_none() && e.lift.is_none() && e.lift_unavailable.is_none());

    fx.experiments
        .fail
        .store(true, std::sync::atomic::Ordering::Relaxed);
    assert_eq!(
        fx.service.experiment(&cx, &c.key).await.unwrap_err(),
        CampaignsError::Unavailable
    );
}

#[tokio::test]
async fn edit_rights_if_match_and_a_closed_campaign_follow_the_patch() {
    let fx = Fx::new().await;
    let c = fx.draft(&member(1), "Rights").await;
    let body = || set(json!({"holdout": holdout()}));
    // Another member can read but not edit; a guest-less stranger sees nothing different.
    assert_eq!(
        fx.service
            .set_experiment(&fx.cx(member(2)), &c.key, body(), None)
            .await
            .unwrap_err(),
        CampaignsError::Forbidden
    );
    let cx = fx.cx(member(1));
    // A stale version conflicts and names the current one.
    let stale = c.version.next().unwrap();
    assert_eq!(
        fx.service
            .set_experiment(&cx, &c.key, body(), Some(stale))
            .await
            .unwrap_err(),
        CampaignsError::VersionConflict { current: c.version }
    );
    assert_eq!(number_version(&fx, &c.key).await, c.version.get());
    // An agent must send the version.
    let agent = fx.agent_cx(true);
    assert_eq!(
        fx.service
            .set_experiment(&agent, &c.key, body(), None)
            .await
            .unwrap_err(),
        CampaignsError::PreconditionRequired
    );
    fx.service
        .set_experiment(&agent, &c.key, body(), version(&c))
        .await
        .unwrap();
    // A closed campaign is refused.
    fx.force_status(&c.key, "closed").await;
    assert_eq!(
        fx.service
            .set_experiment(&cx, &c.key, set(json!({})), None)
            .await
            .unwrap_err(),
        CampaignsError::Closed
    );
}

#[tokio::test]
async fn the_route_is_a_post_custom_method_and_never_a_put() {
    let api = Api::new().await;
    let c = api.fx.draft(&member(1), "Http").await;
    let uri = format!("/api/v1/campaigns/{}:setExperiment", c.key);
    let tpl = "/api/v1/campaigns/{key}:setExperiment";
    let r = api
        .send(
            "tok-ann",
            "POST",
            tpl,
            &uri,
            &[],
            Some(json!({"holdout": holdout()})),
        )
        .await;
    assert_eq!(r.status, 200, "{:?}", r.body);
    assert_eq!(r.body["holdout"]["size_pct"], 10);
    assert!(!r.header("etag").is_empty());
    let g = api
        .get(
            "tok-ann",
            "/api/v1/campaigns/{key}/experiment",
            &format!("/api/v1/campaigns/{}/experiment", c.key),
        )
        .await;
    assert_eq!(g.status, 200);
    assert_eq!(g.body["holdout"]["duration_days"], 30);
    assert!(g.body["ab"].is_null());

    // A stale If-Match, and the other verbs.
    let stale = api
        .send(
            "tok-ann",
            "POST",
            tpl,
            &uri,
            &[("if-match", "\"1\"")],
            Some(json!({})),
        )
        .await;
    assert_eq!(stale.status, 412);
    let put = tower::ServiceExt::oneshot(
        api.app.clone(),
        axum::http::Request::builder()
            .method("PUT")
            .uri(format!("/api/v1/campaigns/{}/experiment", c.key))
            .header("authorization", "Bearer tok-ann")
            .header("content-type", "application/json")
            .body(axum::body::Body::from("{}"))
            .unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(put.status().as_u16(), 405);
    let bad = api
        .send(
            "tok-ann",
            "POST",
            tpl,
            &uri,
            &[],
            Some(json!({"ab_key": "AB-1", "holdout": holdout()})),
        )
        .await;
    assert_eq!((bad.status, bad.module()), (422, ""));
    let unknown = api
        .send(
            "tok-ann",
            "POST",
            tpl,
            &uri,
            &[],
            Some(json!({"ab_key": "AB-9"})),
        )
        .await;
    assert_eq!(
        (unknown.status, unknown.module()),
        (422, "campaigns.unknown_experiment")
    );
}

#[tokio::test]
async fn without_the_ab_plugin_a_test_link_is_refused_and_a_stored_link_reads_as_absent() {
    let fx = Fx::new().await;
    fx.experiments.add("AB-1", "Pricing page", "running");
    let cx = fx.cx(member(1));
    let c = fx.draft(&member(1), "Link").await;
    let (_, v1) = fx
        .service
        .set_experiment(&cx, &c.key, set(json!({"ab_key": "AB-1"})), version(&c))
        .await
        .unwrap();

    // The same stores with the A/B handle not available.
    let mut deps = fx.deps.clone();
    deps.experiments =
        wrapt_plugins_api::Optional::new("ab", std::sync::Arc::new(wrapt_plugins_api::AlwaysOn));
    let off = wrapt_campaigns::service(deps);

    let before = number_version(&fx, &c.key).await;
    assert_eq!(
        off.set_experiment(&cx, &c.key, set(json!({"ab_key": "AB-1"})), Some(v1))
            .await
            .unwrap_err(),
        CampaignsError::AbUnavailable
    );
    assert_eq!(number_version(&fx, &c.key).await, before, "nothing changed");
    let e = off.experiment(&cx, &c.key).await.unwrap();
    assert!(e.ab.is_none() && e.lift.is_none(), "{e:?}");

    // A holdout still works.
    off.set_experiment(&cx, &c.key, set(json!({"holdout": holdout()})), Some(v1))
        .await
        .unwrap();
}

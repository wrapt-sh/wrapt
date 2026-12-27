//! A7: the launch checklist, submit, approve and reject, the A/A policy and the review Inbox item
//! (PRD-08 5.1 ABT-FR-02 to ABT-FR-06; plan D4, D5, D25).

use serde_json::json;
use wrapt_ab_api::{
    AbError, ChecklistState, ExperimentStatus, MetricRole, NewMetric, PropertyAaStatus,
    RejectExperiment, ReviewState, SetPropertyAa, UpdateExperiment,
};
use wrapt_core::Timestamp;

use crate::registry::{errors, free};
use crate::support::{Fx, admin, guest, member, user};

async fn item(fx: &Fx, key: &str, name: &str) -> Option<ChecklistState> {
    let list = fx.service.checklist(&fx.cx(member(1)), key).await.unwrap();
    list.items.iter().find(|i| i.key == name).map(|i| i.state)
}

async fn patch(fx: &Fx, key: &str, p: UpdateExperiment) {
    fx.service
        .update(&fx.cx(member(1)), key, p, None)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_complete_draft_has_every_item_done_and_is_ready() {
    let fx = Fx::new().await;
    let key = fx.ready().await;
    let list = fx.service.checklist(&fx.cx(member(1)), &key).await.unwrap();
    assert!(list.ready, "{list:?}");
    let keys: Vec<_> = list.items.iter().map(|i| i.key.as_str()).collect();
    for k in [
        "hypothesis",
        "metrics",
        "plan",
        "variants",
        "flag",
        "qa",
        "dependencies",
        "overlap",
        "metrics_compatible",
        "aa",
    ] {
        assert!(keys.contains(&k), "{k} in {keys:?}");
    }
    assert!(!keys.contains(&"price_signoff"));
    for i in &list.items {
        assert_eq!(i.state, ChecklistState::Done, "{i:?}");
        assert!(!i.label.is_empty());
    }
    // The mockup's labels are reused.
    let labels: Vec<_> = list.items.iter().map(|i| i.label.as_str()).collect();
    assert!(labels.contains(&"Hypothesis written"));
    assert!(labels.contains(&"Primary metric and guardrail chosen"));
    assert!(labels.contains(&"Sample size and end date planned"));
}

#[tokio::test]
async fn each_item_turns_missing_and_done_again() {
    let fx = Fx::new().await;
    let key = fx.ready().await;
    let missing = ChecklistState::Missing;
    let done = ChecklistState::Done;

    // hypothesis
    patch(
        &fx,
        &key,
        UpdateExperiment {
            hypothesis: Some("Annual first.".into()),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(item(&fx, &key, "hypothesis").await, Some(missing));
    patch(
        &fx,
        &key,
        UpdateExperiment {
            hypothesis: Some(
                "If we lead with annual then upgrades rise because it is cheaper.".into(),
            ),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(item(&fx, &key, "hypothesis").await, Some(done));
    // `will` stands in for `then`, case does not matter.
    patch(
        &fx,
        &key,
        UpdateExperiment {
            hypothesis: Some(
                "IF we lead with annual, upgrades WILL rise BECAUSE it is cheaper.".into(),
            ),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(item(&fx, &key, "hypothesis").await, Some(done));
    // The words must come in order.
    patch(
        &fx,
        &key,
        UpdateExperiment {
            hypothesis: Some(
                "Because it is cheaper, then upgrades rise if we lead with annual.".into(),
            ),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(item(&fx, &key, "hypothesis").await, Some(missing));
    patch(
        &fx,
        &key,
        UpdateExperiment {
            hypothesis: Some("If a then b because c".into()),
            ..Default::default()
        },
    )
    .await;

    // exactly one primary metric
    let guardrail = || NewMetric {
        key: Some("arpu_ratio".into()),
        version: Some(3),
        name: None,
        role: MetricRole::Guardrail,
        direction: None,
        ni_margin: None,
        capping: None,
    };
    patch(
        &fx,
        &key,
        UpdateExperiment {
            metrics: Some(vec![guardrail()]),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(item(&fx, &key, "metrics").await, Some(missing));
    patch(
        &fx,
        &key,
        UpdateExperiment {
            metrics: Some(vec![
                NewMetric {
                    key: Some("signup_rate".into()),
                    version: Some(3),
                    name: None,
                    role: MetricRole::Primary,
                    direction: None,
                    ni_margin: None,
                    capping: None,
                },
                guardrail(),
            ]),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(item(&fx, &key, "metrics").await, Some(done));

    // planned units per arm and end date
    patch(
        &fx,
        &key,
        UpdateExperiment {
            planned_units_per_arm: Some(None),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(item(&fx, &key, "plan").await, Some(missing));
    patch(
        &fx,
        &key,
        UpdateExperiment {
            planned_units_per_arm: Some(Some(5_000)),
            end_at: Some(None),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(item(&fx, &key, "plan").await, Some(missing));
    patch(
        &fx,
        &key,
        UpdateExperiment {
            end_at: Some(Some(fx.in_days(10))),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(item(&fx, &key, "plan").await, Some(done));

    // every arm described (or with an asset)
    fx.sql(&key, "id = id").await;
    sqlx::query("UPDATE experiments.variant SET description = '' WHERE key = 'B'")
        .execute(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(item(&fx, &key, "variants").await, Some(missing));
    sqlx::query(
        "UPDATE experiments.variant SET asset_ids = ARRAY[gen_random_uuid()] WHERE key = 'B'",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(item(&fx, &key, "variants").await, Some(done));

    // flag bound
    fx.sql(&key, "flag_id = NULL").await;
    assert_eq!(item(&fx, &key, "flag").await, Some(missing));

    // every arm QA-checked
    sqlx::query("UPDATE experiments.variant SET qa_checked_at = NULL WHERE key = 'B'")
        .execute(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(item(&fx, &key, "qa").await, Some(missing));
}

#[tokio::test]
async fn dependencies_overlap_aa_and_price_items() {
    let fx = Fx::new().await;
    let key = fx.ready().await;
    let missing = ChecklistState::Missing;
    let done = ChecklistState::Done;

    // dependencies: unfinished and unscheduled is missing, scheduled warns, concluded is done.
    let other = fx.ready().await;
    patch(
        &fx,
        &key,
        UpdateExperiment {
            starts_after: Some(vec![other.clone()]),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(item(&fx, &key, "dependencies").await, Some(missing));
    patch(
        &fx,
        &key,
        UpdateExperiment {
            start_at: Some(Some(fx.in_days(30))),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(
        item(&fx, &key, "dependencies").await,
        Some(ChecklistState::Warning)
    );
    let list = fx.service.checklist(&fx.cx(member(1)), &key).await.unwrap();
    let dep = list.items.iter().find(|i| i.key == "dependencies").unwrap();
    assert!(
        dep.label
            .starts_with(&format!("Waits until {other} concludes")),
        "{}",
        dep.label
    );
    fx.sql(&other, "status = 'stopped', stopped_at = now()")
        .await;
    assert_eq!(item(&fx, &key, "dependencies").await, Some(done));

    // overlap: another running experiment on the same property and surface.
    assert_eq!(item(&fx, &key, "overlap").await, Some(done));
    fx.sql(&other, "status = 'running'").await;
    assert_eq!(item(&fx, &key, "overlap").await, Some(missing));
    patch(
        &fx,
        &key,
        UpdateExperiment {
            overlap_ok: Some(true),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(item(&fx, &key, "overlap").await, Some(done));
    patch(
        &fx,
        &key,
        UpdateExperiment {
            overlap_ok: Some(false),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(item(&fx, &key, "overlap").await, Some(missing));
    fx.sql(&other, "status = 'stopped'").await;
    assert_eq!(item(&fx, &key, "overlap").await, Some(done));

    // metrics compatible: a free-text metric cannot be computed automatically.
    assert_eq!(item(&fx, &key, "metrics_compatible").await, Some(done));
    fx.sql(&key, "results_mode = 'manual'").await;
    sqlx::query(
        "UPDATE experiments.experiment_metric SET free_text = true WHERE role = 'guardrail'",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(item(&fx, &key, "metrics_compatible").await, Some(done));
    fx.sql(&key, "results_mode = 'automatic'").await;
    assert_eq!(item(&fx, &key, "metrics_compatible").await, Some(missing));
    sqlx::query("UPDATE experiments.experiment_metric SET free_text = false")
        .execute(fx.test.admin())
        .await
        .unwrap();

    // price sign-off appears with `price_change` and needs a reviewer.
    assert_eq!(item(&fx, &key, "price_signoff").await, None);
    patch(
        &fx,
        &key,
        UpdateExperiment {
            price_change: Some(true),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(item(&fx, &key, "price_signoff").await, Some(missing));
    let denied = fx
        .service
        .update(
            &fx.cx(member(1)),
            &key,
            UpdateExperiment {
                price_signoff: Some(true),
                ..Default::default()
            },
            None,
        )
        .await;
    assert_eq!(denied.unwrap_err(), AbError::Forbidden);
    fx.service
        .update(
            &fx.cx(admin(4)),
            &key,
            UpdateExperiment {
                price_signoff: Some(true),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(item(&fx, &key, "price_signoff").await, Some(done));

    // A/A: recommended needs a pass or a waiver.
    sqlx::query("DELETE FROM experiments.property_aa")
        .execute(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(item(&fx, &key, "aa").await, Some(missing));
}

#[tokio::test]
async fn a_third_guardrail_is_a_warning_not_a_blocker() {
    let fx = Fx::new().await;
    let key = fx.ready().await;
    let g = |n: &str| free(n, MetricRole::Guardrail);
    patch(
        &fx,
        &key,
        UpdateExperiment {
            results_mode: Some(wrapt_ab_api::ResultsMode::Manual),
            metrics: Some(vec![
                free("Signups", MetricRole::Primary),
                g("Refunds"),
                g("Latency"),
                g("Errors"),
            ]),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(
        item(&fx, &key, "metrics").await,
        Some(ChecklistState::Warning)
    );
    let list = fx.service.checklist(&fx.cx(member(1)), &key).await.unwrap();
    assert!(list.ready, "a warning does not block: {list:?}");
}

#[tokio::test]
async fn submit_with_missing_items_is_422_and_lists_them() {
    let fx = Fx::new().await;
    let key = fx.ready().await;
    patch(
        &fx,
        &key,
        UpdateExperiment {
            hypothesis: Some("Annual.".into()),
            planned_units_per_arm: Some(None),
            ..Default::default()
        },
    )
    .await;
    fx.sql(&key, "flag_id = NULL").await;
    let e = errors(
        fx.service
            .submit(&fx.cx(member(1)), &key, None)
            .await
            .unwrap_err(),
    );
    let pointers: Vec<_> = e.iter().map(|f| f.pointer.as_str()).collect();
    assert_eq!(
        pointers,
        [
            "/checklist/hypothesis",
            "/checklist/plan",
            "/checklist/flag"
        ],
        "{e:?}"
    );
    assert_eq!(fx.status(&key).await, "draft");
}

#[tokio::test]
async fn submit_goes_to_review_for_the_owner_and_an_acl_member_not_for_others() {
    let fx = Fx::new().await;
    let key = fx.ready().await;
    for (who, cx) in [
        ("guest", fx.cx(guest(3))),
        ("other member", fx.cx(member(2))),
    ] {
        assert!(
            matches!(
                fx.service.submit(&cx, &key, None).await.unwrap_err(),
                AbError::Forbidden | AbError::NotFound
            ),
            "{who}"
        );
    }
    let e = fx
        .service
        .submit(&fx.cx(member(1)), &key, None)
        .await
        .unwrap();
    assert_eq!(e.status, ExperimentStatus::Review);
    assert_eq!(e.review_state, Some(ReviewState::Pending));
    // Only a draft can be submitted.
    assert_eq!(
        fx.service
            .submit(&fx.cx(member(1)), &key, None)
            .await
            .unwrap_err(),
        AbError::Conflict { existing: None }
    );
    // A stale version is refused.
    let key2 = fx.ready().await;
    let current = fx.get(&key2).await.version;
    fx.service
        .submit(&fx.cx(member(1)), &key2, Some(current))
        .await
        .unwrap();
    let key3 = fx.ready().await;
    let stale = wrapt_core::Version::INITIAL;
    assert!(matches!(
        fx.service
            .submit(&fx.cx(member(1)), &key3, Some(stale))
            .await
            .unwrap_err(),
        AbError::VersionConflict { .. }
    ));
}

#[tokio::test]
async fn the_owner_approves_their_own_test_while_one_reviewer_remains_and_not_with_two() {
    let fx = Fx::new().await;
    // One reviewer in the group (the only admin): the owner may approve.
    fx.reviewers(&[user(4)]).await;
    let key = fx.ready().await;
    fx.service
        .submit(&fx.cx(member(1)), &key, None)
        .await
        .unwrap();
    let e = fx
        .service
        .approve(&fx.cx(member(1)), &key, None)
        .await
        .unwrap();
    assert_eq!(e.review_state, Some(ReviewState::Approved));
    assert_eq!(e.approved_by, Some(user(1)));
    assert!(e.approved_at.is_some());

    // Two reviewers: the owner may not.
    fx.reviewers(&[user(4), user(5)]).await;
    let key = fx.ready().await;
    fx.service
        .submit(&fx.cx(member(1)), &key, None)
        .await
        .unwrap();
    assert_eq!(
        fx.service
            .approve(&fx.cx(member(1)), &key, None)
            .await
            .unwrap_err(),
        AbError::Forbidden
    );
    // A reviewer who is not the owner may.
    let e = fx
        .service
        .approve(&fx.cx(member(5)), &key, None)
        .await
        .unwrap();
    assert_eq!(e.approved_by, Some(user(5)));
    // Approving again is a state conflict.
    assert_eq!(
        fx.service
            .approve(&fx.cx(admin(4)), &key, None)
            .await
            .unwrap_err(),
        AbError::Conflict { existing: None }
    );
}

#[tokio::test]
async fn always_other_refuses_self_approval_even_with_one_reviewer() {
    let fx = Fx::new().await;
    fx.setting("ab.self_approval", json!("always_other")).await;
    fx.reviewers(&[user(4)]).await;
    let key = fx.ready().await;
    fx.service
        .submit(&fx.cx(member(1)), &key, None)
        .await
        .unwrap();
    assert_eq!(
        fx.service
            .approve(&fx.cx(member(1)), &key, None)
            .await
            .unwrap_err(),
        AbError::Forbidden
    );
    // An admin who owns the test is refused as well.
    fx.sql(&key, &format!("owner_id = '{}'", user(4).as_uuid()))
        .await;
    assert_eq!(
        fx.service
            .approve(&fx.cx(admin(4)), &key, None)
            .await
            .unwrap_err(),
        AbError::Forbidden
    );
    // A different reviewer approves.
    fx.reviewers(&[user(4), user(5)]).await;
    fx.service
        .approve(&fx.cx(member(5)), &key, None)
        .await
        .unwrap();
    // A member who reviews nothing never approves.
    let key = fx.ready().await;
    fx.service
        .submit(&fx.cx(member(1)), &key, None)
        .await
        .unwrap();
    assert_eq!(
        fx.service
            .approve(&fx.cx(member(2)), &key, None)
            .await
            .unwrap_err(),
        AbError::Forbidden
    );
}

#[tokio::test]
async fn no_review_approves_a_persons_submit_but_not_an_agents() {
    let fx = Fx::new().await;
    fx.setting("ab.self_approval", json!("no_review")).await;
    // A person's submission is also the approval.
    let key = fx.ready().await;
    let e = fx
        .service
        .submit(&fx.cx(member(1)), &key, None)
        .await
        .unwrap();
    assert_eq!(e.review_state, Some(ReviewState::Approved));
    assert_eq!(e.approved_by, Some(user(1)));
    assert_eq!(fx.outbox("ab.experiment.approved").await.len(), 1);

    // An agent's submission waits for a person, whatever the setting.
    let key = fx.ready().await;
    let e = fx
        .service
        .submit(&fx.agent_cx(1), &key, None)
        .await
        .unwrap();
    assert_eq!(e.status, ExperimentStatus::Review);
    assert_eq!(e.review_state, Some(ReviewState::Pending));
    assert_eq!(e.approved_by, None);
    let payload: serde_json::Value = sqlx::query_scalar(
        "SELECT payload FROM events.outbox WHERE type = 'ab.experiment.submitted' AND subject_ref = $1",
    )
    .bind(&key)
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(payload["by_agent"], true);
    // An agent never approves either.
    assert_eq!(
        fx.service
            .approve(&fx.agent_cx(1), &key, None)
            .await
            .unwrap_err(),
        AbError::Forbidden
    );
    // The owner, a person, does.
    let e = fx
        .service
        .approve(&fx.cx(member(1)), &key, None)
        .await
        .unwrap();
    assert_eq!(e.approved_by, Some(user(1)));
}

#[tokio::test]
async fn reject_needs_a_reason_and_returns_the_test_to_draft() {
    let fx = Fx::new().await;
    let key = fx.ready().await;
    fx.service
        .submit(&fx.cx(member(1)), &key, None)
        .await
        .unwrap();
    let blank = RejectExperiment {
        reason: "  ".into(),
    };
    let e = errors(
        fx.service
            .reject(&fx.cx(admin(4)), &key, blank, None)
            .await
            .unwrap_err(),
    );
    assert_eq!(e[0].pointer, "/reason");
    // A member who is neither reviewer nor owner cannot.
    let why = || RejectExperiment {
        reason: "Sample size too small".into(),
    };
    assert_eq!(
        fx.service
            .reject(&fx.cx(member(2)), &key, why(), None)
            .await
            .unwrap_err(),
        AbError::Forbidden
    );
    let e = fx
        .service
        .reject(&fx.cx(admin(4)), &key, why(), None)
        .await
        .unwrap();
    assert_eq!(e.status, ExperimentStatus::Draft);
    assert_eq!(e.review_state, Some(ReviewState::Rejected));
    assert_eq!(e.rejection_reason.as_deref(), Some("Sample size too small"));
    assert_eq!(e.approved_by, None);
    // Not in review any more.
    assert_eq!(
        fx.service
            .reject(&fx.cx(admin(4)), &key, why(), None)
            .await
            .unwrap_err(),
        AbError::Conflict { existing: None }
    );
    // Submitting again starts a fresh review and clears the rejection.
    let e = fx
        .service
        .submit(&fx.cx(member(1)), &key, None)
        .await
        .unwrap();
    assert_eq!(e.review_state, Some(ReviewState::Pending));
    assert_eq!(e.rejection_reason, None);
    // The owner may also withdraw their own submission.
    let e = fx
        .service
        .reject(&fx.cx(member(1)), &key, why(), None)
        .await
        .unwrap();
    assert_eq!(e.status, ExperimentStatus::Draft);
}

#[tokio::test]
async fn submit_approve_and_reject_emit_events_with_activity() {
    let fx = Fx::new().await;
    let key = fx.ready().await;
    fx.service
        .submit(&fx.cx(member(1)), &key, None)
        .await
        .unwrap();
    fx.service
        .reject(
            &fx.cx(admin(4)),
            &key,
            RejectExperiment {
                reason: "Needs a guardrail".into(),
            },
            None,
        )
        .await
        .unwrap();
    fx.service
        .submit(&fx.cx(member(1)), &key, None)
        .await
        .unwrap();
    fx.service
        .approve(&fx.cx(admin(4)), &key, None)
        .await
        .unwrap();
    for (event, n) in [
        ("ab.experiment.submitted", 2),
        ("ab.experiment.rejected", 1),
        ("ab.experiment.approved", 1),
    ] {
        assert_eq!(fx.outbox(event).await.len(), n, "{event}");
        assert_eq!(fx.activity(&key, event).await, n as i64, "{event} activity");
    }
    // The chip follows the status.
    let chip: Option<String> = sqlx::query_scalar(
        "SELECT chip_state FROM graph.entity WHERE prefix = 'AB' AND number = $1",
    )
    .bind(crate::support::number_of(&key))
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(chip.as_deref(), Some("review"));
}

#[tokio::test]
async fn the_review_request_reaches_the_reviewers_and_resolves_when_decided() {
    use wrapt_shell_api::EventView;
    let fx = Fx::new().await;
    fx.reviewers(&[user(4), user(5), user(1)]).await;
    let key = fx.ready().await;
    fx.service
        .submit(&fx.cx(member(1)), &key, None)
        .await
        .unwrap();

    // The submitted event carries the reviewer group; the describer turns it into one item per
    // reviewer, never one for the submitter.
    let row = fx.outbox("ab.experiment.submitted").await.pop().unwrap();
    use sqlx::Row;
    let view = EventView {
        event_type: "ab.experiment.submitted".into(),
        schema_version: 1,
        occurred_at: row.get::<Timestamp, _>("occurred_at"),
        actor: serde_json::from_value(row.get("actor")).unwrap(),
        subject_ref: key.parse().unwrap(),
        subject_id: row.get("subject_id"),
        subject_version: None,
        payload: row.get("payload"),
        facets: row
            .get::<Option<serde_json::Value>, _>("facets")
            .and_then(|v| v.as_object().cloned()),
    };
    let describers = wrapt_ab::inbox_describers();
    let (kind, describer) = &describers[0];
    assert_eq!(*kind, "ab.experiment.submitted");
    let drafts = describer.describe(&view);
    assert_eq!(drafts.len(), 1);
    assert_eq!(drafts[0].type_id, wrapt_ab::REVIEW_REQUESTED);
    let mut who: Vec<_> = drafts[0]
        .recipients
        .iter()
        .map(wrapt_core::id::UserId::as_uuid)
        .collect();
    who.sort();
    let mut want = vec![user(4).as_uuid(), user(5).as_uuid()];
    want.sort();
    assert_eq!(who, want);
    assert!(drafts[0].title.contains(&key));

    // The type resolves on approval and on rejection, and its condition holds while pending.
    let spec = wrapt_ab::inbox_types()
        .into_iter()
        .find(|s| s.id == "ab.review_requested")
        .unwrap();
    assert_eq!(spec.id, "ab.review_requested");
    assert_eq!(spec.class, wrapt_shell_api::InboxClass::ReviewRequest);
    assert!(spec.resolve_on.contains(&"ab.experiment.approved"));
    assert!(spec.resolve_on.contains(&"ab.experiment.rejected"));
    let checks = wrapt_ab::condition_checks(fx.late.clone());
    let check = &checks[0].1;
    let item = wrapt_shell_api::ConditionItem {
        type_id: "ab.review_requested".into(),
        subject_ref: Some(key.parse().unwrap()),
        source_ref: None,
        dedupe_key: None,
    };
    let cx = fx.cx(admin(4));
    assert!(check.still_true(&cx, &item).await);
    fx.service.approve(&cx, &key, None).await.unwrap();
    assert!(!check.still_true(&cx, &item).await);
    // A rejected one stops being a review request too.
    let key2 = fx.ready().await;
    fx.service
        .submit(&fx.cx(member(1)), &key2, None)
        .await
        .unwrap();
    let item2 = wrapt_shell_api::ConditionItem {
        subject_ref: Some(key2.parse().unwrap()),
        ..item
    };
    assert!(check.still_true(&cx, &item2).await);
    fx.service
        .reject(
            &cx,
            &key2,
            RejectExperiment {
                reason: "No".into(),
            },
            None,
        )
        .await
        .unwrap();
    assert!(!check.still_true(&cx, &item2).await);
}

#[tokio::test]
async fn aa_waiver_needs_a_reason_and_satisfies_the_item_and_mandatory_refuses_it() {
    let fx = Fx::new().await;
    let key = fx.ready().await;
    sqlx::query("DELETE FROM experiments.property_aa")
        .execute(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(item(&fx, &key, "aa").await, Some(ChecklistState::Missing));
    let cx = fx.cx(admin(4));
    // Nothing recorded yet.
    let aa = fx.service.property_aa(&cx, "web-app").await.unwrap();
    assert_eq!(aa.status, PropertyAaStatus::NotRun);
    // A waiver needs a reason; only reviewers and admins record one.
    let waive = |reason: Option<&str>| SetPropertyAa {
        status: PropertyAaStatus::Waived,
        reason: reason.map(Into::into),
    };
    assert_eq!(
        errors(
            fx.service
                .set_property_aa(&cx, "web-app", waive(None))
                .await
                .unwrap_err()
        )[0]
        .pointer,
        "/reason"
    );
    assert_eq!(
        fx.service
            .set_property_aa(&fx.cx(member(1)), "web-app", waive(Some("Low traffic")))
            .await
            .unwrap_err(),
        AbError::Forbidden
    );
    assert_eq!(
        fx.service
            .set_property_aa(&cx, "nope", waive(Some("x")))
            .await
            .unwrap_err(),
        AbError::NotFound
    );
    let aa = fx
        .service
        .set_property_aa(&cx, "web-app", waive(Some("Low traffic")))
        .await
        .unwrap();
    assert_eq!(aa.status, PropertyAaStatus::Waived);
    assert_eq!(aa.waiver_reason.as_deref(), Some("Low traffic"));
    assert_eq!(aa.by, Some(user(4)));
    assert_eq!(item(&fx, &key, "aa").await, Some(ChecklistState::Done));
    // Anyone who can read experiments reads the state.
    assert_eq!(
        fx.service
            .property_aa(&fx.cx(member(2)), "web-app")
            .await
            .unwrap()
            .status,
        PropertyAaStatus::Waived
    );

    // `mandatory`: the waiver no longer counts and none can be recorded.
    fx.setting("ab.aa_policy", json!("mandatory")).await;
    assert_eq!(item(&fx, &key, "aa").await, Some(ChecklistState::Missing));
    let e = errors(
        fx.service
            .set_property_aa(&cx, "web-app", waive(Some("again")))
            .await
            .unwrap_err(),
    );
    assert_eq!(e[0].pointer, "/status");
    let passed = SetPropertyAa {
        status: PropertyAaStatus::Passed,
        reason: None,
    };
    fx.service
        .set_property_aa(&cx, "web-app", passed)
        .await
        .unwrap();
    assert_eq!(item(&fx, &key, "aa").await, Some(ChecklistState::Done));

    // `none` drops the item.
    fx.setting("ab.aa_policy", json!("none")).await;
    assert_eq!(item(&fx, &key, "aa").await, None);
}

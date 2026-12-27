//! Binding a flag to an experiment: variant flag values, the checklist `flag` item, the
//! experiment rule created at start and kept through phases (plan D7, G3's open hook).

use serde_json::{Value, json};
use sqlx::Row;
use std::collections::BTreeMap;
use wrapt_ab_api::{
    AbError, ChecklistState, CreateExperiment, ExperimentStatus, FlagType, NewVariant,
    StopExperiment, StopReason, UpdateExperiment,
};

use crate::flags::{force, make_flag, new_flag, rules};
use crate::registry::errors;
use crate::support::{Fx, admin, member, number_of};

fn values(pairs: &[(&str, Value)]) -> Option<BTreeMap<String, Value>> {
    Some(
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), v.clone()))
            .collect(),
    )
}

async fn flag_item(fx: &Fx, key: &str) -> ChecklistState {
    fx.service
        .checklist(&fx.cx(member(1)), key)
        .await
        .unwrap()
        .items
        .into_iter()
        .find(|i| i.key == "flag")
        .unwrap()
        .state
}

/// A draft that is ready except for the flag.
async fn unbound(fx: &Fx) -> String {
    let key = fx.ready().await;
    fx.sql(&key, "flag_id = NULL").await;
    sqlx::query("UPDATE experiments.variant SET flag_value = NULL")
        .execute(fx.test.admin())
        .await
        .unwrap();
    key
}

async fn rules_of(fx: &Fx, key: &str) -> Vec<(String, String, i64)> {
    sqlx::query("SELECT r.environment, r.kind, r.position FROM experiments.flag_rule r JOIN experiments.experiment e ON e.id = r.experiment_id WHERE e.number = $1 ORDER BY r.position")
        .bind(number_of(key))
        .fetch_all(fx.test.admin())
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect()
}

#[tokio::test]
async fn the_flag_item_is_done_only_when_every_arm_has_a_value_of_the_flags_type() {
    let fx = Fx::new().await;
    let key = unbound(&fx).await;
    let cx = fx.cx(member(1));
    assert_eq!(flag_item(&fx, &key).await, ChecklistState::Missing);

    let flag = make_flag(&fx, "annual-default", FlagType::Boolean, json!(false)).await;
    let bound = fx
        .service
        .update(
            &cx,
            &key,
            UpdateExperiment {
                flag: Some(Some(flag.key.clone())),
                flag_values: values(&[("A", json!(false))]),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(bound.flag.as_deref(), Some("FF-1"));
    assert_eq!(bound.variants[0].flag_value, Some(json!(false)));
    assert_eq!(bound.variants[1].flag_value, None);
    assert_eq!(
        flag_item(&fx, &key).await,
        ChecklistState::Missing,
        "arm B has no value yet"
    );

    fx.service
        .update(
            &cx,
            &key,
            UpdateExperiment {
                flag_values: values(&[("B", json!(true))]),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(flag_item(&fx, &key).await, ChecklistState::Done);

    // Wrong types and unknown arms are field errors and change nothing.
    let e = fx
        .service
        .update(
            &cx,
            &key,
            UpdateExperiment {
                flag_values: values(&[("B", json!("yes"))]),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(errors(e)[0].pointer, "/flag_values/B");
    let e = fx
        .service
        .update(
            &cx,
            &key,
            UpdateExperiment {
                flag_values: values(&[("Z", json!(true))]),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(errors(e)[0].pointer, "/flag_values/Z");
    assert_eq!(fx.get(&key).await.variants[1].flag_value, Some(json!(true)));

    // Rebinding to a flag of another type clears the values; unbinding clears the binding.
    let other = make_flag(&fx, "plan-name", FlagType::String, json!("monthly")).await;
    fx.service
        .update(
            &cx,
            &key,
            UpdateExperiment {
                flag: Some(Some(other.slug.clone())),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(flag_item(&fx, &key).await, ChecklistState::Missing);
    assert!(
        fx.get(&key)
            .await
            .variants
            .iter()
            .all(|v| v.flag_value.is_none())
    );
    fx.service
        .update(
            &cx,
            &key,
            UpdateExperiment {
                flag_values: values(&[("A", json!("monthly")), ("B", json!("annual"))]),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(flag_item(&fx, &key).await, ChecklistState::Done);
    let unbound = fx
        .service
        .update(
            &cx,
            &key,
            UpdateExperiment {
                flag: Some(None),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(unbound.flag, None);
    assert_eq!(flag_item(&fx, &key).await, ChecklistState::Missing);

    // An unknown or archived flag is a field error on /flag.
    let e = fx
        .service
        .update(
            &cx,
            &key,
            UpdateExperiment {
                flag: Some(Some("FF-99".into())),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(errors(e)[0].pointer, "/flag");
    fx.flags.archive_flag(&cx, &other.key, None).await.unwrap();
    let e = fx
        .service
        .update(
            &cx,
            &key,
            UpdateExperiment {
                flag: Some(Some(other.key)),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(errors(e)[0].pointer, "/flag");
}

#[tokio::test]
async fn a_flag_can_be_created_from_the_experiment() {
    let fx = Fx::new().await;
    let key = unbound(&fx).await;
    let cx = fx.cx(member(1));
    let e = fx
        .service
        .update(
            &cx,
            &key,
            UpdateExperiment {
                new_flag: Some(new_flag("created-here", FlagType::String, json!("monthly"))),
                flag_values: values(&[("A", json!("monthly")), ("B", json!("annual"))]),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(e.flag.as_deref(), Some("FF-1"));
    assert_eq!(flag_item(&fx, &key).await, ChecklistState::Done);
    let flag = fx.flags.get_flag(&cx, "created-here").await.unwrap();
    assert_eq!(flag.experiments, std::slice::from_ref(&key));
    assert_eq!(fx.outbox("ab.flag.created").await.len(), 1);
    // Both `flag` and `new_flag` is refused.
    let e = fx
        .service
        .update(
            &cx,
            &key,
            UpdateExperiment {
                flag: Some(Some("FF-1".into())),
                new_flag: Some(new_flag("two", FlagType::Boolean, json!(true))),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(errors(e)[0].pointer, "/new_flag");
}

#[tokio::test]
async fn starting_creates_exactly_one_experiment_rule_after_the_hand_written_ones() {
    let fx = Fx::new().await;
    let key = fx.approved().await;
    let flag_key = fx.get(&key).await.flag.unwrap();
    fx.flags
        .set_flag_rules(
            &fx.cx(admin(4)),
            &flag_key,
            "production",
            rules(vec![force(json!(false)), force(json!(true))]),
            None,
        )
        .await
        .unwrap();
    assert!(
        rules_of(&fx, &key).await.is_empty(),
        "nothing before the start"
    );
    fx.service
        .start(&fx.cx(member(1)), &key, None)
        .await
        .unwrap();
    assert_eq!(
        rules_of(&fx, &key).await,
        [("production".into(), "experiment".into(), 2)]
    );

    // The flag shows it, after the hand-written rules and pointing at the experiment.
    let flag = fx
        .flags
        .get_flag(&fx.cx(member(1)), &flag_key)
        .await
        .unwrap();
    let production = &flag.environments[0];
    assert_eq!(production.rules.len(), 3);
    assert_eq!(
        production.rules[2].experiment.as_deref(),
        Some(key.as_str())
    );
    assert_eq!(flag.experiments, std::slice::from_ref(&key));

    // Replacing the hand-written rules keeps the experiment rule last.
    fx.flags
        .set_flag_rules(
            &fx.cx(admin(4)),
            &flag_key,
            "production",
            rules(vec![force(json!(true))]),
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        rules_of(&fx, &key).await,
        [("production".into(), "experiment".into(), 1)]
    );

    // A second phase keeps one rule.
    fx.service
        .update(
            &fx.cx(member(1)),
            &key,
            UpdateExperiment {
                variants: Some(vec![
                    NewVariant {
                        key: "A".into(),
                        name: "Monthly first".into(),
                        description: "Today's pricing page".into(),
                        weight: 0.7,
                    },
                    NewVariant {
                        key: "B".into(),
                        name: "Annual first".into(),
                        description: "Annual plan on top".into(),
                        weight: 0.3,
                    },
                ]),
                phase_reason: Some("Ramp down".into()),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(fx.get(&key).await.phase, 2);
    assert_eq!(rules_of(&fx, &key).await.len(), 1);

    // Stopping turns it, in place, into a force rule with the control's value (D10).
    fx.service
        .stop(
            &fx.cx(member(1)),
            &key,
            StopExperiment {
                reason: StopReason::ReachedPlan,
                text: None,
            },
            None,
        )
        .await
        .unwrap();
    let after = rules_of(&fx, &key).await;
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].1, "force");
}

#[tokio::test]
async fn the_rule_lives_in_the_experiments_environment() {
    let fx = Fx::new().await;
    let key = fx.ready().await;
    fx.service
        .update(
            &fx.cx(member(1)),
            &key,
            UpdateExperiment {
                environment: Some("staging".into()),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(fx.get(&key).await.environment, "staging");
    fx.service
        .submit(&fx.cx(member(1)), &key, None)
        .await
        .unwrap();
    fx.service
        .approve(&fx.cx(admin(4)), &key, None)
        .await
        .unwrap();
    fx.service
        .start(&fx.cx(member(1)), &key, None)
        .await
        .unwrap();
    assert_eq!(
        rules_of(&fx, &key).await,
        [("staging".into(), "experiment".into(), 0)]
    );

    // Unknown environments are refused at create and update.
    let task = fx.task("todo").await;
    let mut input = crate::registry::input(&task);
    input.environment = Some("mars".into());
    let e = fx
        .service
        .create(&fx.cx(member(1)), input)
        .await
        .unwrap_err();
    assert_eq!(errors(e)[0].pointer, "/environment");
    let other = fx.ready().await;
    let e = fx
        .service
        .update(
            &fx.cx(member(1)),
            &other,
            UpdateExperiment {
                environment: Some("mars".into()),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(errors(e)[0].pointer, "/environment");
    let _ = CreateExperiment::default();
}

#[tokio::test]
async fn binding_is_fixed_once_running_and_a_second_runner_or_a_kill_blocks_the_start() {
    let fx = Fx::new().await;
    let key = fx.running().await;
    let flag_key = fx.get(&key).await.flag.unwrap();
    let e = fx
        .service
        .update(
            &fx.cx(member(1)),
            &key,
            UpdateExperiment {
                flag: Some(None),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(errors(e)[0].pointer, "/flag");

    // A second experiment on the same flag and environment cannot start while the first runs.
    let second = fx.ready().await;
    let flag_id: uuid::Uuid =
        sqlx::query_scalar("SELECT flag_id FROM experiments.experiment WHERE number = $1")
            .bind(number_of(&key))
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    fx.sql(
        &second,
        &format!("flag_id = '{flag_id}', overlap_ok = true"),
    )
    .await;
    fx.service
        .submit(&fx.cx(member(1)), &second, None)
        .await
        .unwrap();
    fx.service
        .approve(&fx.cx(admin(4)), &second, None)
        .await
        .unwrap();
    let e = fx
        .service
        .start(&fx.cx(member(1)), &second, None)
        .await
        .unwrap_err();
    assert_eq!(errors(e)[0].pointer, "/flag");

    // After the first stops, a killed environment still blocks it; a restore opens it.
    fx.flags
        .kill_flag(
            &fx.cx(admin(4)),
            &flag_key,
            wrapt_ab_api::KillFlag {
                environment: "production".into(),
                value: None,
                reason: "Broken".into(),
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(fx.get(&key).await.status, ExperimentStatus::Stopped);
    let e = fx
        .service
        .start(&fx.cx(member(1)), &second, None)
        .await
        .unwrap_err();
    assert_eq!(errors(e)[0].pointer, "/flag");
    fx.flags
        .restore_flag(
            &fx.cx(admin(4)),
            &flag_key,
            wrapt_ab_api::RestoreFlag {
                environment: "production".into(),
            },
            None,
        )
        .await
        .unwrap();
    fx.service
        .start(&fx.cx(member(1)), &second, None)
        .await
        .unwrap();
    assert!(matches!(
        fx.flags
            .archive_flag(&fx.cx(admin(4)), &flag_key, None)
            .await
            .unwrap_err(),
        AbError::Conflict { .. }
    ));
}

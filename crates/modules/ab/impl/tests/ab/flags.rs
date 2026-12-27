//! A10: flags, per-environment rules, the kill switch, production permission and audit, restore,
//! archive and the stale check (PRD-08 ABT-FR-31 to 34; plan D7, D18).

use serde_json::{Value, json};
use sqlx::Row;
use wrapt_ab_api::{
    AbError, ExperimentStatus, Flag, FlagRuleKind, FlagState, FlagType, KillFlag, NewFlagRule,
    RestoreFlag, SetFlagRules, StopReason,
};

use crate::registry::errors;
use crate::support::{Fx, admin, guest, member, number_of, user};

pub fn new_flag(slug: &str, flag_type: FlagType, default: Value) -> wrapt_ab_api::CreateFlag {
    wrapt_ab_api::CreateFlag {
        key: slug.into(),
        description: format!("Controls {slug}"),
        flag_type,
        default_value: default,
        browser_visible: false,
        owner_id: None,
    }
}

pub async fn make_flag(fx: &Fx, slug: &str, flag_type: FlagType, default: Value) -> Flag {
    fx.flags
        .create_flag(&fx.cx(member(1)), new_flag(slug, flag_type, default))
        .await
        .unwrap()
}

pub fn force(value: Value) -> NewFlagRule {
    NewFlagRule {
        kind: FlagRuleKind::Force,
        condition: None,
        value,
        coverage: None,
    }
}

pub fn rollout(value: Value, coverage: f64) -> NewFlagRule {
    NewFlagRule {
        kind: FlagRuleKind::Rollout,
        condition: None,
        value,
        coverage: Some(coverage),
    }
}

/// F4-4: the key is unique among live flags only (ADR-0003 "Archive vs delete"), so a trashed
/// flag does not hold its key, while two live flags still cannot share one.
#[tokio::test]
async fn a_deleted_flags_key_can_be_used_again_but_a_live_key_cannot() {
    let fx = Fx::new().await;
    make_flag(&fx, "reusable", FlagType::Boolean, json!(false)).await;
    sqlx::query("UPDATE experiments.flag SET deleted_at = now() WHERE key = 'reusable'")
        .execute(fx.test.admin())
        .await
        .unwrap();
    let again = fx
        .flags
        .create_flag(
            &fx.cx(member(1)),
            new_flag("reusable", FlagType::Boolean, json!(true)),
        )
        .await
        .expect("a deleted flag's key is free");
    assert_eq!(again.slug, "reusable");
    let e = fx
        .flags
        .create_flag(
            &fx.cx(member(1)),
            new_flag("reusable", FlagType::Boolean, json!(true)),
        )
        .await
        .unwrap_err();
    assert!(matches!(e, AbError::Conflict { .. }), "{e:?}");
    // The database itself enforces it for live rows, through the partial index.
    let live: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_indexes WHERE schemaname = 'experiments' AND indexname = 'flag_project_key'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(live, 1);
}

pub fn rules(list: Vec<NewFlagRule>) -> SetFlagRules {
    SetFlagRules {
        rules: list,
        reason: Some("test".into()),
    }
}

async fn changes(fx: &Fx, flag: &str) -> Vec<(Option<String>, Option<Value>, Option<Value>)> {
    sqlx::query("SELECT c.environment, c.before, c.after FROM experiments.flag_change c JOIN experiments.flag f ON f.id = c.flag_id WHERE f.key = $1 ORDER BY c.at, c.id")
        .bind(flag)
        .fetch_all(fx.test.admin())
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect()
}

/// A second running experiment bound to the first one's flag, in another environment.
async fn start_in(fx: &Fx, key: &str, environment: &str) {
    fx.sql(
        key,
        &format!("environment = '{environment}', overlap_ok = true"),
    )
    .await;
    fx.service
        .submit(&fx.cx(member(1)), key, None)
        .await
        .unwrap();
    fx.service
        .approve(&fx.cx(admin(4)), key, None)
        .await
        .unwrap();
    fx.service
        .start(&fx.cx(member(1)), key, None)
        .await
        .unwrap();
}

#[tokio::test]
async fn create_with_each_type_and_a_default_of_that_type() {
    let fx = Fx::new().await;
    let cases = [
        ("flag-bool", FlagType::Boolean, json!(true)),
        ("flag-string", FlagType::String, json!("monthly")),
        ("flag-number", FlagType::Number, json!(1.5)),
        ("flag-json", FlagType::Json, json!({"plans": ["a", "b"]})),
    ];
    for (i, (slug, ty, default)) in cases.iter().enumerate() {
        let flag = make_flag(&fx, slug, *ty, default.clone()).await;
        assert_eq!(flag.key, format!("FF-{}", i + 1));
        assert_eq!(flag.slug, *slug);
        assert_eq!(flag.flag_type, *ty);
        assert_eq!(&flag.default_value, default);
        assert_eq!(flag.state, FlagState::Active);
        assert!(!flag.killed);
        // Every configured environment is listed, without rules.
        let names: Vec<_> = flag
            .environments
            .iter()
            .map(|e| e.environment.as_str())
            .collect();
        assert_eq!(names, ["production", "staging", "development"]);
        // Addressable by key, slug and id.
        let cx = fx.cx(member(2));
        assert_eq!(fx.flags.get_flag(&cx, &flag.key).await.unwrap().id, flag.id);
        assert_eq!(fx.flags.get_flag(&cx, slug).await.unwrap().id, flag.id);
        assert_eq!(
            fx.flags
                .get_flag(&cx, &flag.id.as_uuid().to_string())
                .await
                .unwrap()
                .id,
            flag.id
        );
    }
    assert_eq!(fx.outbox("ab.flag.created").await.len(), 4);
    assert_eq!(fx.activity("FF-1", "ab.flag.created").await, 1);
}

#[tokio::test]
async fn a_wrong_typed_default_a_bad_key_and_a_taken_key_are_refused() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    for (ty, default) in [
        (FlagType::Boolean, json!("yes")),
        (FlagType::String, json!(3)),
        (FlagType::Number, json!("1")),
        (FlagType::Number, json!(null)),
    ] {
        let e = fx
            .flags
            .create_flag(&cx, new_flag("typed-flag", ty, default))
            .await
            .unwrap_err();
        assert_eq!(errors(e)[0].pointer, "/default_value", "{ty}");
    }
    for slug in ["Bad Key", "a", "-lead", "UPPER"] {
        let e = fx
            .flags
            .create_flag(&cx, new_flag(slug, FlagType::Boolean, json!(false)))
            .await
            .unwrap_err();
        assert_eq!(errors(e)[0].pointer, "/key", "{slug}");
    }
    make_flag(&fx, "taken", FlagType::Boolean, json!(false)).await;
    let e = fx
        .flags
        .create_flag(&cx, new_flag("taken", FlagType::Boolean, json!(true)))
        .await
        .unwrap_err();
    assert_eq!(
        e,
        AbError::Conflict {
            existing: Some("FF-1".into())
        }
    );
    // A guest creates nothing and lists nothing.
    assert_eq!(
        fx.flags
            .create_flag(
                &fx.cx(guest(3)),
                new_flag("g", FlagType::Boolean, json!(false))
            )
            .await
            .unwrap_err(),
        AbError::Forbidden
    );
    assert_eq!(
        fx.flags
            .list_flags(&fx.cx(guest(3)), Default::default())
            .await
            .unwrap_err(),
        AbError::Forbidden
    );
}

#[tokio::test]
async fn rules_per_environment_are_ordered_and_validated() {
    let fx = Fx::new().await;
    let flag = make_flag(&fx, "pricing-annual", FlagType::String, json!("monthly")).await;
    let cx = fx.cx(member(1));
    let after = fx
        .flags
        .set_flag_rules(
            &cx,
            &flag.key,
            "staging",
            rules(vec![
                NewFlagRule {
                    condition: Some(json!({"country": "DE"})),
                    ..force(json!("annual"))
                },
                rollout(json!("annual"), 0.25),
                force(json!("monthly")),
            ]),
            None,
        )
        .await
        .unwrap();
    let staging = after
        .environments
        .iter()
        .find(|e| e.environment == "staging")
        .unwrap();
    let kinds: Vec<_> = staging.rules.iter().map(|r| r.kind).collect();
    assert_eq!(
        kinds,
        [
            FlagRuleKind::Force,
            FlagRuleKind::Rollout,
            FlagRuleKind::Force
        ]
    );
    assert_eq!(staging.rules[0].condition, Some(json!({"country": "DE"})));
    assert_eq!(staging.rules[1].coverage, Some(0.25));
    // Other environments are untouched.
    let production = after
        .environments
        .iter()
        .find(|e| e.environment == "production")
        .unwrap();
    assert!(production.rules.is_empty());
    assert!(after.version > flag.version);

    // Replacing the list replaces the order.
    let after = fx
        .flags
        .set_flag_rules(
            &cx,
            "pricing-annual",
            "staging",
            rules(vec![force(json!("annual"))]),
            None,
        )
        .await
        .unwrap();
    let staging = after
        .environments
        .iter()
        .find(|e| e.environment == "staging")
        .unwrap();
    assert_eq!(staging.rules.len(), 1);

    // Hand-written experiment rules, wrong types, a missing coverage and unknown environments.
    let bad = |rule: NewFlagRule| rules(vec![force(json!("ok")), rule]);
    let e = fx
        .flags
        .set_flag_rules(
            &cx,
            &flag.key,
            "staging",
            bad(NewFlagRule {
                kind: FlagRuleKind::Experiment,
                ..force(json!("x"))
            }),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(errors(e)[0].pointer, "/rules/1/kind");
    let e = fx
        .flags
        .set_flag_rules(&cx, &flag.key, "staging", bad(force(json!(3))), None)
        .await
        .unwrap_err();
    assert_eq!(errors(e)[0].pointer, "/rules/1/value");
    let e = fx
        .flags
        .set_flag_rules(
            &cx,
            &flag.key,
            "staging",
            bad(NewFlagRule {
                coverage: None,
                ..rollout(json!("x"), 0.5)
            }),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(errors(e)[0].pointer, "/rules/1/coverage");
    let e = fx
        .flags
        .set_flag_rules(
            &cx,
            &flag.key,
            "staging",
            bad(rollout(json!("x"), 1.5)),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(errors(e)[0].pointer, "/rules/1/coverage");
    let e = fx
        .flags
        .set_flag_rules(&cx, &flag.key, "mars", rules(vec![]), None)
        .await
        .unwrap_err();
    assert_eq!(errors(e)[0].pointer, "/environment");
    // A stale version is a conflict.
    let current = fx.flags.get_flag(&cx, &flag.key).await.unwrap().version;
    let e = fx
        .flags
        .set_flag_rules(&cx, &flag.key, "staging", rules(vec![]), Some(flag.version))
        .await
        .unwrap_err();
    assert_eq!(e, AbError::VersionConflict { current });
}

#[tokio::test]
async fn the_kill_switch_stops_the_bound_experiment_puts_the_kill_rule_first_and_audits() {
    let fx = Fx::new().await;
    let key = fx.running().await;
    let flag_key = fx.get(&key).await.flag.unwrap();
    let cx = fx.cx(member(1));
    // Hand-written rules exist; the kill rule goes before all of them.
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

    // Members do not kill; reviewers and admins do.
    let input = KillFlag {
        environment: "production".into(),
        value: Some(json!(false)),
        reason: "Checkout broke".into(),
    };
    assert_eq!(
        fx.flags
            .kill_flag(&cx, &flag_key, input.clone(), None)
            .await
            .unwrap_err(),
        AbError::Forbidden
    );
    let killed = fx
        .flags
        .kill_flag(&fx.cx(admin(4)), &flag_key, input.clone(), None)
        .await
        .unwrap();
    assert!(killed.killed);
    let production = killed
        .environments
        .iter()
        .find(|e| e.environment == "production")
        .unwrap();
    assert!(production.killed);
    assert_eq!(production.kill_reason.as_deref(), Some("Checkout broke"));
    assert_eq!(production.killed_by, Some(user(4)));
    assert_eq!(production.rules[0].id, "kill");
    assert_eq!(production.rules[0].kind, FlagRuleKind::Force);
    assert_eq!(production.rules[0].value, Some(json!(false)));
    assert_eq!(
        production.rules[1].kind,
        FlagRuleKind::Force,
        "hand-written rules follow"
    );

    // The bound running experiment stopped with reason business, and lost its flag rule.
    let e = fx.get(&key).await;
    assert_eq!(e.status, ExperimentStatus::Stopped);
    assert_eq!(e.stop_reason, Some(StopReason::Business));
    let experiment_rules: i64 =
        sqlx::query_scalar("SELECT count(*) FROM experiments.flag_rule WHERE kind = 'experiment'")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(experiment_rules, 0);

    // Audit: an event, an activity entry and a flag_change row.
    let ev = fx.outbox("ab.flag.killed").await;
    assert_eq!(ev.len(), 1);
    let payload: Value = ev[0].get("payload");
    assert_eq!(payload["environment"], "production");
    assert_eq!(payload["stopped_experiments"], json!([key]));
    assert_eq!(fx.activity(&flag_key, "ab.flag.killed").await, 1);
    let log = changes(&fx, "flag-1").await;
    let (env, before, after) = log.last().unwrap();
    assert_eq!(env.as_deref(), Some("production"));
    assert_eq!(before.as_ref().unwrap()["killed"], false);
    assert_eq!(after.as_ref().unwrap()["killed"], true);

    // A second kill of the same environment is a conflict; a bad value is a field error.
    assert!(matches!(
        fx.flags
            .kill_flag(&fx.cx(admin(4)), &flag_key, input, None)
            .await
            .unwrap_err(),
        AbError::Conflict { .. }
    ));
    let e = fx
        .flags
        .kill_flag(
            &fx.cx(admin(4)),
            &flag_key,
            KillFlag {
                environment: "staging".into(),
                value: Some(json!("no")),
                reason: "x".into(),
            },
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(errors(e)[0].pointer, "/value");
    let e = fx
        .flags
        .kill_flag(
            &fx.cx(admin(4)),
            &flag_key,
            KillFlag {
                environment: "staging".into(),
                value: None,
                reason: " ".into(),
            },
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(errors(e)[0].pointer, "/reason");
}

#[tokio::test]
async fn killing_staging_leaves_the_production_experiment_running() {
    let fx = Fx::new().await;
    let staging_exp = fx.ready().await;
    let flag_key = fx.get(&staging_exp).await.flag.unwrap();
    start_in(&fx, &staging_exp, "staging").await;

    // A second experiment uses the same flag in production.
    let production_exp = fx.ready().await;
    let flag_id: uuid::Uuid =
        sqlx::query_scalar("SELECT flag_id FROM experiments.experiment WHERE number = $1")
            .bind(number_of(&staging_exp))
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    fx.sql(&production_exp, &format!("flag_id = '{flag_id}'"))
        .await;
    start_in(&fx, &production_exp, "production").await;

    let rules_in = |env: &'static str| {
        let fx = &fx;
        async move {
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM experiments.flag_rule WHERE kind = 'experiment' AND environment = $1")
                .bind(env)
                .fetch_one(fx.test.admin())
                .await
                .unwrap()
        }
    };
    assert_eq!(rules_in("staging").await, 1);
    assert_eq!(rules_in("production").await, 1);

    let killed = fx
        .flags
        .kill_flag(
            &fx.cx(admin(4)),
            &flag_key,
            KillFlag {
                environment: "staging".into(),
                value: None,
                reason: "Staging is broken".into(),
            },
            None,
        )
        .await
        .unwrap();
    // Only the staging environment is killed, and with the flag's default.
    let by_env = |name: &str| {
        killed
            .environments
            .iter()
            .find(|e| e.environment == name)
            .unwrap()
            .clone()
    };
    assert!(by_env("staging").killed);
    assert_eq!(by_env("staging").rules[0].value, Some(json!(false)));
    assert!(!by_env("production").killed);
    assert!(by_env("production").rules.iter().all(|r| r.id != "kill"));

    assert_eq!(fx.get(&staging_exp).await.status, ExperimentStatus::Stopped);
    assert_eq!(
        fx.get(&production_exp).await.status,
        ExperimentStatus::Running
    );
    assert_eq!(rules_in("staging").await, 0);
    assert_eq!(
        rules_in("production").await,
        1,
        "production's payload input is unchanged"
    );

    // Restoring staging clears only staging.
    let restored = fx
        .flags
        .restore_flag(
            &fx.cx(admin(4)),
            &flag_key,
            RestoreFlag {
                environment: "staging".into(),
            },
            None,
        )
        .await
        .unwrap();
    assert!(!restored.killed);
    assert_eq!(
        fx.get(&production_exp).await.status,
        ExperimentStatus::Running
    );
}

#[tokio::test]
async fn production_changes_need_the_flag_write_permission_and_write_before_and_after() {
    let fx = Fx::new().await;
    let flag = make_flag(&fx, "checkout-v2", FlagType::Boolean, json!(false)).await;
    let me = fx.cx(member(1));

    // Staging: any member. Production: not a member without the permission.
    fx.flags
        .set_flag_rules(
            &me,
            &flag.key,
            "staging",
            rules(vec![force(json!(true))]),
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        fx.flags
            .set_flag_rules(
                &me,
                &flag.key,
                "production",
                rules(vec![force(json!(true))]),
                None
            )
            .await
            .unwrap_err(),
        AbError::Forbidden
    );
    assert_eq!(
        fx.flags
            .update_flag(
                &me,
                &flag.key,
                wrapt_ab_api::UpdateFlag {
                    default_value: Some(json!(true)),
                    ..Default::default()
                },
                None
            )
            .await
            .unwrap_err(),
        AbError::Forbidden,
        "the default is served in production"
    );
    // A description is not a production change.
    fx.flags
        .update_flag(
            &me,
            &flag.key,
            wrapt_ab_api::UpdateFlag {
                description: Some("Checkout".into()),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();

    // The writers setting names users per property; `*` covers flags without an experiment.
    fx.setting("ab.flag_writers", json!({"*": [user(1)]})).await;
    let after = fx
        .flags
        .set_flag_rules(
            &me,
            &flag.key,
            "production",
            rules(vec![rollout(json!(true), 0.5)]),
            None,
        )
        .await
        .unwrap();
    assert_eq!(after.environments[0].rules.len(), 1);
    let log = changes(&fx, "checkout-v2").await;
    let prod: Vec<_> = log
        .iter()
        .filter(|(e, ..)| e.as_deref() == Some("production"))
        .collect();
    assert_eq!(prod.len(), 1);
    assert_eq!(prod[0].1.as_ref().unwrap()["rules"], json!([]));
    assert_eq!(prod[0].2.as_ref().unwrap()["rules"][0]["coverage"], 0.5);
    assert_eq!(fx.outbox("ab.flag.changed").await.len(), 3);

    // Another member is still refused; so is an agent even when listed.
    assert_eq!(
        fx.flags
            .set_flag_rules(
                &fx.cx(member(2)),
                &flag.key,
                "production",
                rules(vec![]),
                None
            )
            .await
            .unwrap_err(),
        AbError::Forbidden
    );
    fx.setting("ab.flag_writers", json!({"*": [user(1)]})).await;
    assert_eq!(
        fx.flags
            .set_flag_rules(
                &fx.agent_cx(1),
                &flag.key,
                "production",
                rules(vec![]),
                Some(after.version)
            )
            .await
            .unwrap_err(),
        AbError::Forbidden
    );
    // Admins always may.
    fx.flags
        .set_flag_rules(
            &fx.cx(admin(4)),
            &flag.key,
            "production",
            rules(vec![]),
            None,
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn writers_are_named_per_property_of_the_bound_experiments() {
    let fx = Fx::new().await;
    let key = fx.ready().await; // property web-app, flag bound
    let flag_key = fx.get(&key).await.flag.unwrap();
    let me = fx.cx(member(1));
    assert_eq!(
        fx.flags
            .set_flag_rules(&me, &flag_key, "production", rules(vec![]), None)
            .await
            .unwrap_err(),
        AbError::Forbidden
    );
    fx.setting("ab.flag_writers", json!({"web-app": [user(1)]}))
        .await;
    fx.flags
        .set_flag_rules(&me, &flag_key, "production", rules(vec![]), None)
        .await
        .unwrap();
    // A reviewer is not a writer once the property has an entry.
    fx.reviewers(&[user(5)]).await;
    assert_eq!(
        fx.flags
            .set_flag_rules(
                &fx.cx(member(5)),
                &flag_key,
                "production",
                rules(vec![]),
                None
            )
            .await
            .unwrap_err(),
        AbError::Forbidden
    );
}

#[tokio::test]
async fn restore_and_archive() {
    let fx = Fx::new().await;
    let flag = make_flag(&fx, "old-banner", FlagType::Boolean, json!(false)).await;
    let reviewer = fx.cx(admin(4));
    // Restoring what is not killed is a conflict.
    assert!(matches!(
        fx.flags
            .restore_flag(
                &reviewer,
                &flag.key,
                RestoreFlag {
                    environment: "staging".into()
                },
                None
            )
            .await
            .unwrap_err(),
        AbError::Conflict { .. }
    ));
    fx.flags
        .kill_flag(
            &reviewer,
            &flag.key,
            KillFlag {
                environment: "staging".into(),
                value: None,
                reason: "Test".into(),
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        fx.flags
            .restore_flag(
                &fx.cx(member(1)),
                &flag.key,
                RestoreFlag {
                    environment: "staging".into()
                },
                None
            )
            .await
            .unwrap_err(),
        AbError::Forbidden
    );
    let restored = fx
        .flags
        .restore_flag(
            &reviewer,
            &flag.key,
            RestoreFlag {
                environment: "staging".into(),
            },
            None,
        )
        .await
        .unwrap();
    assert!(!restored.killed);
    assert!(restored.environments.iter().all(|e| !e.killed));

    // Archive: not for a stranger, then done; later writes are conflicts.
    assert_eq!(
        fx.flags
            .archive_flag(&fx.cx(member(2)), &flag.key, None)
            .await
            .unwrap_err(),
        AbError::Forbidden
    );
    let archived = fx
        .flags
        .archive_flag(&fx.cx(member(1)), &flag.key, None)
        .await
        .unwrap();
    assert_eq!(archived.state, FlagState::Archived);
    assert!(archived.archived_at.is_some());
    assert_eq!(fx.outbox("ab.flag.archived").await.len(), 1);
    assert!(matches!(
        fx.flags
            .set_flag_rules(&fx.cx(member(1)), &flag.key, "staging", rules(vec![]), None)
            .await
            .unwrap_err(),
        AbError::Conflict { .. }
    ));
    let history = fx
        .flags
        .flag_changes(&fx.cx(member(2)), &flag.key)
        .await
        .unwrap();
    assert!(
        history.len() >= 3,
        "kill, restore and archive are all in the history"
    );
    assert!(history[0].at >= history[1].at, "newest first");
}

#[tokio::test]
async fn a_flag_with_a_running_experiment_cannot_be_archived() {
    let fx = Fx::new().await;
    let key = fx.running().await;
    let flag_key = fx.get(&key).await.flag.unwrap();
    assert_eq!(
        fx.flags
            .archive_flag(&fx.cx(admin(4)), &flag_key, None)
            .await
            .unwrap_err(),
        AbError::Conflict {
            existing: Some(key)
        }
    );
}

#[tokio::test]
async fn the_stale_check_raises_once_at_100_percent_and_after_30_untouched_days() {
    let fx = Fx::new().await;
    let everyone = make_flag(&fx, "everyone-flag", FlagType::Boolean, json!(false)).await;
    let rolled = make_flag(&fx, "rolled-flag", FlagType::Boolean, json!(false)).await;
    let partial = make_flag(&fx, "partial-flag", FlagType::Boolean, json!(false)).await;
    let _idle = make_flag(&fx, "idle-flag", FlagType::Boolean, json!(false)).await;
    let admin_cx = fx.cx(admin(4));
    fx.setting("ab.flag_writers", json!({"*": [user(4)]})).await;
    fx.flags
        .set_flag_rules(
            &admin_cx,
            &everyone.key,
            "production",
            rules(vec![force(json!(true))]),
            None,
        )
        .await
        .unwrap();
    fx.flags
        .set_flag_rules(
            &admin_cx,
            &rolled.key,
            "staging",
            rules(vec![rollout(json!(true), 1.0)]),
            None,
        )
        .await
        .unwrap();
    fx.flags
        .set_flag_rules(
            &admin_cx,
            &partial.key,
            "staging",
            rules(vec![rollout(json!(true), 0.5)]),
            None,
        )
        .await
        .unwrap();

    fx.enqueue("ab.flag_stale_check", json!({})).await;
    fx.run_jobs(false).await;
    let stale = fx.outbox("ab.flag.stale").await;
    let subjects: Vec<String> = stale.iter().map(|r| r.get("subject_ref")).collect();
    assert_eq!(subjects, [everyone.key.clone(), rolled.key.clone()]);
    assert_eq!(
        stale[0].get::<Value, _>("payload")["reason"],
        "at_100_percent"
    );
    assert_eq!(
        stale[0].get::<Value, _>("payload")["environment"],
        "production"
    );
    // The owner hears about it.
    assert_eq!(
        stale[0].get::<Value, _>("payload")["recipients"],
        json!([user(1).to_string()])
    );

    // Raised once: a second run adds nothing.
    fx.enqueue("ab.flag_stale_check", json!({})).await;
    fx.run_jobs(false).await;
    assert_eq!(fx.outbox("ab.flag.stale").await.len(), 2);

    // Thirty-one days later the untouched flags follow; the already-notified ones do not repeat.
    fx.clock.set(fx.in_days(31));
    fx.enqueue("ab.flag_stale_check", json!({})).await;
    fx.run_jobs(false).await;
    let stale = fx.outbox("ab.flag.stale").await;
    let subjects: Vec<String> = stale.iter().map(|r| r.get("subject_ref")).collect();
    assert_eq!(subjects.len(), 4);
    assert!(subjects.contains(&partial.key));
    let last: Value = stale.last().unwrap().get("payload");
    assert_eq!(last["reason"], "untouched_30_days");

    // The describer turns the event into an Inbox item with the "create task" action.
    use wrapt_shell_api::EventView;
    let row = &stale[0];
    let view = EventView {
        event_type: "ab.flag.stale".into(),
        schema_version: 1,
        occurred_at: row.get("occurred_at"),
        actor: serde_json::from_value(row.get("actor")).unwrap(),
        subject_ref: everyone.key.parse().unwrap(),
        subject_id: row.get("subject_id"),
        subject_version: None,
        payload: row.get("payload"),
        facets: None,
    };
    let describers = wrapt_ab::inbox_describers();
    let (_, describer) = describers
        .iter()
        .find(|(k, _)| *k == "ab.flag.stale")
        .unwrap();
    let drafts = describer.describe(&view);
    assert_eq!(drafts.len(), 1);
    assert_eq!(drafts[0].type_id, wrapt_ab::FLAG_STALE);
    assert_eq!(
        drafts[0].primary_action,
        wrapt_shell_api::PrimaryAction::CreateTask
    );
    assert_eq!(
        drafts[0].dedupe_key.as_deref(),
        Some(format!("stale:{}", everyone.id.as_uuid()).as_str())
    );
}

#[tokio::test]
async fn a_flag_used_by_a_running_experiment_is_not_stale() {
    let fx = Fx::new().await;
    fx.running().await;
    fx.clock.set(fx.in_days(40));
    fx.enqueue("ab.flag_stale_check", json!({})).await;
    fx.run_jobs(false).await;
    assert!(fx.outbox("ab.flag.stale").await.is_empty());
}

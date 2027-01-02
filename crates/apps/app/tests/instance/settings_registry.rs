//! KR11 A1–A2: settings registration through the composition root.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::json;
use support::build::of_this_build;
use support::{Adapter, WIDGETS, app_with, config};
use wrapt_app::settings::{MAINTENANCE, Maintenance, RELEASE, ReleaseAnnouncement};
use wrapt_app::{BuildError, Overrides, ProcessRole, build_with};
use wrapt_settings::{SettingKey, SettingKind};
use wrapt_testkit::TestDb;

async fn failure(extra: Vec<Adapter>) -> Vec<String> {
    let test = TestDb::new().await.unwrap();
    let error = build_with(
        config(&test, &[]),
        ProcessRole::Server,
        Overrides {
            db: Some(support::app_pool(&test).await),
            extra,
            ..Overrides::default()
        },
    )
    .await
    .expect_err("invalid settings must refuse composition");
    match error {
        BuildError::Registration { problems } => problems,
        other => panic!("expected registration errors: {other}"),
    }
}

#[tokio::test]
async fn a_duplicate_key_names_both_registrants() {
    let problems = failure(vec![Box::new(|app| {
        app.module("widgets", WIDGETS)
            .migrations(wrapt_fixture_widgets::migrator_spec())
            .setting(MAINTENANCE.spec().build());
    })])
    .await;
    assert!(
        problems
            .iter()
            .any(|p| p.contains("duplicate key `system.maintenance`")
                && p.contains("`platform`")
                && p.contains("`widgets`")),
        "{problems:?}"
    );
}

#[tokio::test]
async fn a_module_cannot_register_the_system_owner() {
    let problems = failure(vec![Box::new(|app| {
        app.module("widgets", WIDGETS)
            .migrations(wrapt_fixture_widgets::migrator_spec())
            .setting(SettingKey::new("system.x", || false).spec().build());
    })])
    .await;
    assert!(
        problems.iter().any(|p| p.contains("system.x")
            && p.contains("widgets")
            && p.contains("reserved owner `system`")),
        "{problems:?}"
    );
}

#[tokio::test]
async fn an_owner_mismatch_is_refused() {
    let problems = failure(vec![Box::new(|app| {
        app.module("widgets", WIDGETS)
            .migrations(wrapt_fixture_widgets::migrator_spec())
            .setting(SettingKey::new("gadgets.enabled", || true).spec().build());
    })])
    .await;
    assert!(
        problems.iter().any(|p| p.contains("gadgets.enabled")
            && p.contains("widgets")
            && p.contains("mismatched owner `gadgets`")),
        "{problems:?}"
    );
}

#[tokio::test]
async fn an_audit_unsafe_key_is_refused() {
    let problems = failure(vec![Box::new(|app| {
        app.module("widgets", WIDGETS)
            .migrations(wrapt_fixture_widgets::migrator_spec())
            .setting(
                SettingKey::new("widgets.rollout20261024", || true)
                    .spec()
                    .build(),
            );
    })])
    .await;
    assert!(
        problems
            .iter()
            .any(|p| p.contains("widgets.rollout20261024") && p.contains("audit content gate")),
        "{problems:?}"
    );
}

#[tokio::test]
async fn settings_and_other_registration_problems_share_one_report() {
    let problems = failure(vec![Box::new(|app| {
        app.module("widgets", WIDGETS)
            .setting(
                SettingKey::new("widgets.bad", || false)
                    .spec()
                    .validate(|_| {
                        Err(vec![wrapt_core::FieldError::new(
                            "/value",
                            "invalid",
                            "bad default",
                        )])
                    })
                    .build(),
            )
            .setting(SettingKey::new("system.x", || true).spec().build());
    })])
    .await;
    for expected in ["no migrator", "invalid default", "reserved owner"] {
        assert!(
            problems.iter().any(|p| p.contains(expected)),
            "{expected}: {problems:?}"
        );
    }
}

#[tokio::test]
async fn the_platform_keys_have_the_planned_defaults_and_visibility() {
    let t = app_with(vec![]).await;
    let settings = &t.app.platform.settings;
    let maintenance = settings.registry().get(MAINTENANCE.name()).unwrap();
    assert_eq!(maintenance.owner(), "system");
    assert_eq!(maintenance.kind(), SettingKind::Value);
    assert!(!maintenance.admin_only());
    assert!(!maintenance.description().is_empty());
    assert_eq!(maintenance.default_json(), &json!({"read_only": false}));
    assert_eq!(settings.get(&MAINTENANCE), Maintenance::default());
    let release = settings.registry().get(RELEASE.name()).unwrap();
    assert_eq!(release.owner(), "system");
    assert!(release.admin_only());
    assert_eq!(release.kind(), SettingKind::Value);
    assert!(!release.description().is_empty());
    assert_eq!(release.default_json(), &json!(null));
    assert_eq!(settings.get(&RELEASE), None);
}

/// OS6j D1: the mail delivery key is registered by the platform, admin-only and guarded, and its
/// default is "off" with no relay and no password reference.
#[tokio::test]
async fn the_mail_delivery_key_registers_guarded_and_admin_only() {
    let t = app_with(vec![]).await;
    let settings = &t.app.platform.settings;
    let key = settings
        .registry()
        .get(wrapt_app::settings::MAIL_DELIVERY.name())
        .unwrap();
    assert_eq!(key.key(), "system.mail_delivery");
    assert_eq!(key.owner(), "system");
    assert!(key.admin_only());
    assert!(key.guarded());
    assert!(!key.description().is_empty());
    assert_eq!(key.default_json()["transport"], "off");
    assert_eq!(key.default_json()["smtp"]["password_ref"], json!(null));
    assert_eq!(
        settings.get(&wrapt_app::settings::MAIL_DELIVERY),
        wrapt_app::mail_settings::MailDelivery::default()
    );
}

#[test]
fn platform_values_reject_unknown_members_and_validate_content() {
    let maintenance = MAINTENANCE.spec().build();
    for message in [
        "x".repeat(201),
        "line\nbreak".into(),
        "control\u{7f}".into(),
    ] {
        let errors = maintenance
            .decode(&json!({"read_only": true, "message": message}))
            .err()
            .unwrap();
        assert!(errors.iter().any(|e| e.pointer == "/value/message"));
    }
    assert!(
        maintenance
            .decode(&json!({"read_only": false, "extra": true}))
            .is_err()
    );
    assert!(
        maintenance
            .decode(&json!({"read_only": true, "message": "é".repeat(200)}))
            .is_ok()
    );
    let release = RELEASE.spec().build();
    for field in ["server_version", "min_client_version"] {
        for invalid in [
            "".into(),
            "x".repeat(101),
            "é".into(),
            "bad\nversion".into(),
        ] {
            let mut value = json!({"server_version": "2026.10.24+a", "min_client_version": "1"});
            value[field] = json!(invalid);
            let errors = release.decode(&value).err().unwrap();
            assert!(
                errors
                    .iter()
                    .any(|e| e.pointer == format!("/value/{field}"))
            );
        }
    }
    assert!(
        release
            .decode(&json!({"server_version": "1", "min_client_version": "1", "extra": true}))
            .is_err()
    );
    assert!(release.decode(&json!(null)).is_ok());
    assert!(
        release
            .decode(
                &serde_json::to_value(ReleaseAnnouncement {
                    server_version: "2026.10.24+a".into(),
                    min_client_version: "1".into(),
                })
                .unwrap()
            )
            .is_ok()
    );
}

#[tokio::test]
async fn the_module_gates_are_registered_and_the_full_registry_has_eight_keys() {
    let t = app_with(vec![]).await;
    let registry = t.app.platform.settings.registry();
    assert_eq!(
        registry
            .iter()
            .map(wrapt_settings::SettingSpec::key)
            .collect::<Vec<_>>(),
        of_this_build(&[
            "ab.aa_policy",
            "ab.consent_option",
            "ab.defaults",
            "ab.enabled",
            "ab.environments",
            "ab.flag_writers",
            "ab.reviewers",
            "ab.self_approval",
            "ab.show_chance_to_beat",
            "ai.route_overrides",
            "analytics.attribution_readouts",
            "analytics.enabled",
            "analytics.metric_certifiers",
            "boards.enabled",
            "campaigns.currency",
            "campaigns.enabled",
            "campaigns.guardrail_tolerance_pct",
            "campaigns.import_naming_rule",
            "campaigns.link_hosts",
            "campaigns.lookback_days",
            "campaigns.pacing.ahead_pct",
            "campaigns.pacing.behind_pct",
            "campaigns.product_feedback_space",
            "crm.enabled",
            "crm.person_retention_months",
            "crm.web_lead_source",
            "loops.enabled",
            "meetings.enabled",
            "meetings.recordings.max_bytes",
            "meetings.recordings.unmatched_days",
            "meetings.rules.import_hosted_by_others",
            "meetings.rules.keywords",
            "meetings.rules.opt_out_action",
            "meetings.rules.opt_out_markers",
            "notes.enabled",
            "outreach.enabled",
            "plugins.allow_local_sources",
            "plugins.auto_approve_unwidened_upgrades",
            "plugins.check_updates",
            "plugins.store_dir",
            "product.default_dashboard",
            "product.enabled",
            "product.workspaces",
            "projects.isolation",
            "revenue.archive_retention_years",
            "revenue.build_interval_business_min",
            "revenue.build_interval_other_min",
            "revenue.business_hours",
            "revenue.drift_alert_bp",
            "revenue.enabled",
            "revenue.l8_threshold_cents",
            "revenue.metrics_namespace",
            "revenue.nightly_cron",
            "revenue.recorded_window_days",
            "revenue.reporting_timezone",
            "revenue.webhook_failure_alert_min",
            "system.instance_name",
            "system.mail_delivery",
            "system.maintenance",
            "system.release",
            "system.terminal",
            "tasks.archive_after_days",
            "tasks.enabled",
            "tasks.github",
            "threads.codex_enabled",
            "threads.default_agent",
            "threads.default_runner",
            "threads.default_size",
            "threads.enabled",
            "threads.idle_suspend_minutes",
            "threads.lima_runner",
            "threads.lima_runner_status",
            "threads.local_runner",
            "threads.local_runner_status",
            "threads.loop_reserved",
            "threads.max_running",
            "threads.opencode_enabled",
            "web.buying_signal_rules",
            "web.enabled"
        ])
    );
    let gate = registry
        .get("loops.enabled")
        .expect("the adapter of Loops registers its key");
    assert_eq!(gate.owner(), "loops");
    assert_eq!(gate.kind(), SettingKind::Gate);
    assert!(!gate.admin_only());
    assert_eq!(gate.description(), "Kill switch for the Loops module");
    assert_eq!(
        gate.default_json(),
        &json!({"all": true, "groups": [], "users": [], "percentage": 0})
    );
}

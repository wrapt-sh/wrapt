//! Authorization, optimistic concurrency and transactional audit (KR11 S5).

#![allow(clippy::expect_used)]

use crate::support;

use std::time::Duration;

use rstest::rstest;
use serde_json::{Value, json};
use sqlx::postgres::PgListener;
use support::{ENABLED, FLAG, Fixture, HIDDEN, LIMIT, NOTICE, OPTIONAL, audit_count, seed};
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_core::time::Clock;
use wrapt_core::{Ctx, ErrorCode, HasErrorCode, Version};
use wrapt_settings::{SettingKind, SettingPatch, SettingsError};
use wrapt_testkit::ctx_for;

#[rstest]
#[case::member(Role::Member, PrincipalKind::Session, false)]
#[case::guest(Role::Guest, PrincipalKind::Session, false)]
#[case::agent(Role::Admin, PrincipalKind::Agent, false)]
#[case::token_without_admin_scope(Role::Admin, PrincipalKind::Pat, true)]
#[tokio::test]
async fn non_admin_principals_are_refused_on_every_service_method(
    #[case] role: Role,
    #[case] kind: PrincipalKind,
    #[case] scoped: bool,
) {
    let f = Fixture::new().await;
    let mut principal = Principal::new(UserId::new(), role, kind).with_auth_time(f.clock.now());
    if scoped {
        principal = principal.with_scopes(
            ["harness:read".parse().expect("read scope")]
                .into_iter()
                .collect(),
        );
    }
    let cx = ctx_for(principal, f.clock.clone());
    assert_eq!(
        f.settings
            .list(&cx)
            .await
            .expect_err("list forbidden")
            .error_code(),
        ErrorCode::Forbidden
    );
    assert_eq!(
        f.settings
            .view(&cx, FLAG.name())
            .await
            .expect_err("view forbidden")
            .error_code(),
        ErrorCode::Forbidden
    );
    assert_eq!(
        f.settings
            .update(&cx, FLAG.name(), SettingPatch::Merge(json!(true)), None)
            .await
            .expect_err("update forbidden")
            .error_code(),
        ErrorCode::Forbidden
    );
    assert_eq!(audit_count(&f.test).await, 0);
}

#[tokio::test]
async fn an_admin_with_old_or_missing_authentication_can_read_but_cannot_update() {
    let f = Fixture::new().await;
    for auth_time in [
        None,
        Some("2026-10-20T12:50:00Z".parse().expect("old sign-in")),
    ] {
        let mut principal = Principal::new(UserId::new(), Role::Admin, PrincipalKind::Session);
        principal.auth_time = auth_time;
        let cx = ctx_for(principal, f.clock.clone());
        assert_eq!(f.settings.list(&cx).await.expect("admin list").len(), 8);
        f.settings.view(&cx, FLAG.name()).await.expect("admin view");
        assert_eq!(
            f.settings
                .update(&cx, FLAG.name(), SettingPatch::Merge(json!(true)), None)
                .await
                .expect_err("step-up required")
                .error_code(),
            ErrorCode::StepUpRequired
        );
    }
}

#[tokio::test]
async fn a_scoped_admin_token_can_read_but_cannot_step_up() {
    let f = Fixture::new().await;
    let principal = Principal::new(UserId::new(), Role::Admin, PrincipalKind::Pat).with_scopes(
        ["harness:admin".parse().expect("admin scope")]
            .into_iter()
            .collect(),
    );
    let cx = ctx_for(principal, f.clock.clone());
    f.settings.list(&cx).await.expect("scoped admin list");
    assert_eq!(
        f.settings
            .update(&cx, FLAG.name(), SettingPatch::Merge(json!(true)), None)
            .await
            .expect_err("token cannot step up")
            .error_code(),
        ErrorCode::StepUpRequired
    );
}

#[tokio::test]
async fn the_system_principal_may_update_without_step_up() {
    let f = Fixture::new().await;
    let cx = Ctx::system("deploy", f.clock.clone());
    let view = f
        .settings
        .update(&cx, FLAG.name(), SettingPatch::Merge(json!(true)), None)
        .await
        .expect("system update");
    assert_eq!(view.version.get(), 2);
    assert_eq!(view.updated_by.as_ref(), Some(cx.actor()));
    assert!(f.settings.get(&FLAG));
    let actor: Value = sqlx::query_scalar("SELECT actor FROM audit.entry")
        .fetch_one(f.test.admin())
        .await
        .expect("system audit actor");
    assert_eq!(actor, serde_json::to_value(cx.actor()).expect("actor JSON"));
}

#[tokio::test]
async fn list_is_sorted_and_reads_exact_database_views_including_unset_keys() {
    let f = Fixture::new().await;
    seed(f.test.admin(), LIMIT.name(), Some(json!(80)), 7).await;
    seed(f.test.admin(), "retired.key", Some(json!(true)), 3).await;
    assert_eq!(f.settings.get(&LIMIT), 10);
    let list = f.settings.list(&f.cx).await.expect("list database values");
    let keys: Vec<_> = list.iter().map(|view| view.key.as_str()).collect();
    assert!(keys.windows(2).all(|pair| pair[0] < pair[1]));
    assert_eq!(keys.len(), 8);
    let limit = list
        .iter()
        .find(|view| view.key == LIMIT.name())
        .expect("limit view");
    assert_eq!(limit.version.get(), 7);
    assert_eq!(limit.value, Some(json!(80)));
    assert_eq!(limit.effective, json!(80));
    let view = f
        .settings
        .view(&f.cx, FLAG.name())
        .await
        .expect("unset key");
    assert_eq!(view.version, Version::INITIAL);
    assert_eq!(view.value, None);
    assert_eq!(view.default, json!(false));
    assert_eq!(view.effective, json!(false));
    assert_eq!(view.owner, "tasks");
    assert_eq!(view.description, "A public flag");
    assert_eq!(view.kind, SettingKind::Value);
    assert!(!view.admin_only);
    assert_eq!(view.schema["type"], "boolean");
    assert!(!view.invalid);
    assert_eq!(view.updated_at, None);
    assert_eq!(view.updated_by, None);
}

#[tokio::test]
async fn unknown_keys_are_not_found_on_view_and_update() {
    let f = Fixture::new().await;
    assert_eq!(
        f.settings
            .view(&f.cx, "tasks.missing")
            .await
            .expect_err("unknown view")
            .error_code(),
        ErrorCode::NotFound
    );
    assert_eq!(
        f.settings
            .update(&f.cx, "tasks.missing", SettingPatch::Reset, None)
            .await
            .expect_err("unknown update")
            .error_code(),
        ErrorCode::NotFound
    );
}

#[tokio::test]
async fn updates_check_initial_matching_stale_and_absent_expected_versions() {
    let f = Fixture::new().await;
    let first = f
        .settings
        .update(
            &f.cx,
            LIMIT.name(),
            SettingPatch::Merge(json!(20)),
            Some(Version::INITIAL),
        )
        .await
        .expect("conditional first update");
    assert_eq!(first.version.get(), 2);
    assert_eq!(first.updated_at, Some(f.clock.now()));
    let second = f
        .settings
        .update(
            &f.cx,
            LIMIT.name(),
            SettingPatch::Merge(json!(30)),
            Some(first.version),
        )
        .await
        .expect("matching version");
    assert_eq!(second.version.get(), 3);
    let error = f
        .settings
        .update(
            &f.cx,
            LIMIT.name(),
            SettingPatch::Merge(json!(40)),
            Some(first.version),
        )
        .await
        .expect_err("stale version");
    assert_eq!(error.error_code(), ErrorCode::VersionConflict);
    let SettingsError::VersionConflict { current } = error else {
        panic!("conflict with current view")
    };
    assert_eq!(current.version, second.version);
    assert_eq!(current.effective, json!(30));
    assert_eq!(current.updated_by.as_ref(), Some(f.cx.actor()));
    let third = f
        .settings
        .update(&f.cx, LIMIT.name(), SettingPatch::Merge(json!(40)), None)
        .await
        .expect("unconditional update");
    assert_eq!(third.version.get(), 4);
    assert_eq!(f.settings.get(&LIMIT), 40);
    assert_eq!(audit_count(&f.test).await, 3);
}

#[tokio::test]
async fn stale_initial_precondition_rolls_back_the_placeholder_row() {
    let f = Fixture::new().await;
    let expected = Version::try_from(9).expect("version");
    let error = f
        .settings
        .update(
            &f.cx,
            FLAG.name(),
            SettingPatch::Merge(json!(true)),
            Some(expected),
        )
        .await
        .expect_err("stale initial version");
    let SettingsError::VersionConflict { current } = error else {
        panic!("conflict")
    };
    assert_eq!(current.version, Version::INITIAL);
    assert_eq!(current.value, None);
    assert_eq!(audit_count(&f.test).await, 0);
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM settings.value")
        .fetch_one(f.test.admin())
        .await
        .expect("row count");
    assert_eq!(count, 0);
}

#[tokio::test]
async fn gate_merge_keeps_other_fields_normalizes_lists_and_reset_uses_default() {
    let f = Fixture::new().await;
    let one = Uuid::from_u128(1);
    let two = Uuid::from_u128(2);
    f.settings
        .update(
            &f.cx,
            ENABLED.name(),
            SettingPatch::Merge(
                json!({"all":false,"users":[two,one,two],"groups":[two,two],"percentage":5}),
            ),
            None,
        )
        .await
        .expect("targeted gate");
    let view = f
        .settings
        .update(
            &f.cx,
            ENABLED.name(),
            SettingPatch::Merge(json!({"percentage":20})),
            None,
        )
        .await
        .expect("percentage patch");
    assert_eq!(
        view.value,
        Some(json!({"all":false,"users":[one,two],"groups":[two],"percentage":20}))
    );
    let reset = f
        .settings
        .update(&f.cx, ENABLED.name(), SettingPatch::Reset, None)
        .await
        .expect("reset gate");
    assert_eq!(reset.version.get(), 4);
    assert_eq!(reset.value, None);
    assert_eq!(reset.effective, reset.default);
    assert_eq!(f.settings.get(&ENABLED), ENABLED.default_value());
    let reset_details: (String, Value) = sqlx::query_as(
        "SELECT action, details FROM audit.entry WHERE action = 'settings.value.reset'",
    )
    .fetch_one(f.test.admin())
    .await
    .expect("reset audit");
    assert_eq!(reset_details.0, "settings.value.reset");
    assert_eq!(
        reset_details.1["fields"],
        json!(["all", "groups", "percentage", "users"])
    );
    assert_eq!(
        reset_details.1["summary"],
        json!({"all":true,"percentage":0,"users":0,"groups":0})
    );
}

#[tokio::test]
async fn scalar_patches_replace_and_invalid_stored_values_merge_from_the_default() {
    let f = Fixture::new().await;
    f.settings
        .update(
            &f.cx,
            HIDDEN.name(),
            SettingPatch::Merge(json!("replacement")),
            None,
        )
        .await
        .expect("scalar replacement");
    assert_eq!(f.settings.get(&HIDDEN), "replacement");
    seed(
        f.test.admin(),
        ENABLED.name(),
        Some(json!({"percentage":101})),
        7,
    )
    .await;
    let invalid = f
        .settings
        .view(&f.cx, ENABLED.name())
        .await
        .expect("invalid database view");
    assert!(invalid.invalid);
    assert_eq!(invalid.value, Some(json!({"percentage":101})));
    assert_eq!(invalid.effective, invalid.default);
    let repaired = f
        .settings
        .update(
            &f.cx,
            ENABLED.name(),
            SettingPatch::Merge(json!({"percentage":20})),
            None,
        )
        .await
        .expect("merge into valid default");
    assert!(!repaired.invalid);
    assert_eq!(repaired.effective["all"], true);
    assert_eq!(repaired.effective["percentage"], 20);
}

#[tokio::test]
async fn validation_reports_value_pointers_and_leaves_no_row_or_audit() {
    let f = Fixture::new().await;
    let error = f
        .settings
        .update(
            &f.cx,
            ENABLED.name(),
            SettingPatch::Merge(json!({"percentage":101})),
            None,
        )
        .await
        .expect_err("invalid percentage");
    assert_eq!(error.error_code(), ErrorCode::ValidationFailed);
    let SettingsError::Validation(errors) = error else {
        panic!("field errors")
    };
    assert!(
        errors
            .iter()
            .any(|error| error.pointer == "/value/percentage")
    );
    assert_eq!(audit_count(&f.test).await, 0);
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM settings.value")
        .fetch_one(f.test.admin())
        .await
        .expect("row count");
    assert_eq!(count, 0);
}

#[tokio::test]
async fn resetting_an_unset_key_is_a_no_op_without_a_placeholder_row() {
    let f = Fixture::new().await;
    let view = f
        .settings
        .update(
            &f.cx,
            FLAG.name(),
            SettingPatch::Reset,
            Some(Version::INITIAL),
        )
        .await
        .expect("unset reset");
    assert_eq!(view.version, Version::INITIAL);
    assert_eq!(view.updated_at, None);
    assert_eq!(audit_count(&f.test).await, 0);
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM settings.value")
        .fetch_one(f.test.admin())
        .await
        .expect("row count");
    assert_eq!(count, 0);
}

#[tokio::test]
async fn a_no_op_preserves_the_row_version_timestamp_audit_and_notifications() {
    let f = Fixture::new().await;
    let changed = f
        .settings
        .update(&f.cx, FLAG.name(), SettingPatch::Merge(json!(true)), None)
        .await
        .expect("initial change");
    let before: (String, String) =
        sqlx::query_as("SELECT xmin::text, ctid::text FROM settings.value WHERE key = $1")
            .bind(FLAG.name())
            .fetch_one(f.test.admin())
            .await
            .expect("tuple identity");
    let mut listener = PgListener::connect_with(f.test.admin())
        .await
        .expect("listener");
    listener.listen("harness_settings").await.expect("listen");
    f.clock
        .set("2026-10-20T13:07:00Z".parse().expect("later time"));
    let same = f
        .settings
        .update(
            &f.cx,
            FLAG.name(),
            SettingPatch::Merge(json!(true)),
            Some(changed.version),
        )
        .await
        .expect("same value");
    assert_eq!(same.version, changed.version);
    assert_eq!(same.updated_at, changed.updated_at);
    let after: (String, String) =
        sqlx::query_as("SELECT xmin::text, ctid::text FROM settings.value WHERE key = $1")
            .bind(FLAG.name())
            .fetch_one(f.test.admin())
            .await
            .expect("tuple identity after no-op");
    assert_eq!(after, before);
    assert_eq!(audit_count(&f.test).await, 1);
    assert!(
        tokio::time::timeout(Duration::from_millis(100), listener.recv())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn audit_records_security_actor_versions_fields_and_only_content_free_summaries() {
    #[derive(sqlx::FromRow)]
    struct AuditRow {
        category: String,
        action: String,
        actor: Value,
        details: Value,
        subject_ref: Option<String>,
        subject_id: Option<Uuid>,
        request_id: Option<String>,
        correlation_id: Option<Uuid>,
    }

    let f = Fixture::new().await;
    f.settings
        .update(&f.cx, FLAG.name(), SettingPatch::Merge(json!(true)), None)
        .await
        .expect("boolean update");
    let row: AuditRow = sqlx::query_as("SELECT category, action, actor, details, subject_ref, subject_id, request_id, correlation_id FROM audit.entry")
        .fetch_one(f.test.admin()).await.expect("audit row");
    assert_eq!(row.category, "security");
    assert_eq!(row.action, "settings.value.updated");
    assert_eq!(
        row.actor,
        serde_json::to_value(f.cx.actor()).expect("actor JSON")
    );
    assert_eq!(
        row.details,
        json!({"key":"tasks.flag","version":2,"previous_version":1,"fields":["value"],"summary":true})
    );
    assert_eq!(row.subject_ref, None);
    assert_eq!(row.subject_id, None);
    assert_eq!(row.request_id, Some(f.cx.request_id().to_string()));
    assert_eq!(row.correlation_id, Some(f.cx.correlation_id().as_uuid()));
    f.settings
        .update(&f.cx, LIMIT.name(), SettingPatch::Merge(json!(25)), None)
        .await
        .expect("number update");
    let summary: Value =
        sqlx::query_scalar("SELECT details->'summary' FROM audit.entry WHERE details->>'key' = $1")
            .bind(LIMIT.name())
            .fetch_one(f.test.admin())
            .await
            .expect("number summary");
    assert_eq!(summary, json!(25));
    let message = "https://maintenance.example/info";
    f.settings
        .update(
            &f.cx,
            NOTICE.name(),
            SettingPatch::Merge(json!({"active":true,"message":message})),
            None,
        )
        .await
        .expect("content is permitted in the setting");
    f.settings
        .update(
            &f.cx,
            HIDDEN.name(),
            SettingPatch::Merge(json!(message)),
            None,
        )
        .await
        .expect("string setting");
    for key in [NOTICE.name(), HIDDEN.name()] {
        let details: Value =
            sqlx::query_scalar("SELECT details FROM audit.entry WHERE details->>'key' = $1")
                .bind(key)
                .fetch_one(f.test.admin())
                .await
                .expect("content-free audit");
        assert!(!details.to_string().contains(message));
        assert!(details.get("summary").is_none());
        wrapt_events::audit::check_details(&details).expect("safe audit details");
        if key == NOTICE.name() {
            assert_eq!(details["fields"], json!(["active", "message"]));
        }
    }
    // A JSON null decoded by Option<T> is distinct from SQL NULL (a reset).
    let optional = f
        .settings
        .update(
            &f.cx,
            OPTIONAL.name(),
            SettingPatch::Merge(Value::Null),
            None,
        )
        .await
        .expect("stored JSON null");
    assert_eq!(optional.value, Some(Value::Null));
}

#[tokio::test]
async fn notify_is_delivered_after_the_updated_row_commits() {
    let f = Fixture::new().await;
    let mut listener = PgListener::connect_with(f.test.admin())
        .await
        .expect("listener");
    listener.listen("harness_settings").await.expect("listen");
    let view = f
        .settings
        .update(&f.cx, FLAG.name(), SettingPatch::Merge(json!(true)), None)
        .await
        .expect("update and commit");
    let notification = tokio::time::timeout(Duration::from_secs(2), listener.recv())
        .await
        .expect("notification deadline")
        .expect("notification");
    assert_eq!(notification.channel(), "harness_settings");
    assert_eq!(notification.payload(), FLAG.name());
    let version: i64 = sqlx::query_scalar("SELECT version FROM settings.value WHERE key = $1")
        .bind(FLAG.name())
        .fetch_one(f.test.admin())
        .await
        .expect("committed row");
    assert_eq!(version, view.version.get());
}

#[tokio::test]
async fn a_failure_after_the_audit_insert_rolls_back_the_value_audit_and_notify() {
    let f = Fixture::new().await;
    seed(f.test.admin(), FLAG.name(), Some(json!(false)), 2).await;
    sqlx::raw_sql(r#"
        CREATE FUNCTION settings.reject_after_audit() RETURNS trigger LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog AS $$
        BEGIN
            IF EXISTS (SELECT 1 FROM audit.entry WHERE details->>'key' = NEW.key AND (details->>'version')::bigint = NEW.version) THEN
                RAISE EXCEPTION 'forced failure after audit insert' USING ERRCODE = 'P0011';
            END IF;
            RAISE EXCEPTION 'audit insert was missing' USING ERRCODE = 'P0012';
        END $$;
        CREATE CONSTRAINT TRIGGER reject_setting_commit AFTER UPDATE ON settings.value
        DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION settings.reject_after_audit();
    "#).execute(f.test.admin()).await.expect("deferred failure trigger");
    let mut listener = PgListener::connect_with(f.test.admin())
        .await
        .expect("listener");
    listener.listen("harness_settings").await.expect("listen");
    let error = f
        .settings
        .update(&f.cx, FLAG.name(), SettingPatch::Merge(json!(true)), None)
        .await
        .expect_err("commit fails after audit");
    let SettingsError::Db(db) = error else {
        panic!("commit database error")
    };
    assert_eq!(
        db.sqlstate(),
        Some("P0011"),
        "the deferred trigger observed the audit insert"
    );
    assert_eq!(audit_count(&f.test).await, 0);
    let row: (Value, i64) =
        sqlx::query_as("SELECT value, version FROM settings.value WHERE key = $1")
            .bind(FLAG.name())
            .fetch_one(f.test.admin())
            .await
            .expect("unchanged row");
    assert_eq!(row, (json!(false), 2));
    assert!(!f.settings.get(&FLAG));
    assert!(
        tokio::time::timeout(Duration::from_millis(100), listener.recv())
            .await
            .is_err()
    );
}

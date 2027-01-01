//! Settings of plugins that are programs of their own: known as data here, typed there.

#![allow(clippy::expect_used)]

use crate::support;

use serde_json::json;
use support::{Fixture, LIMIT};
use wrapt_core::id::UserId;
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_settings::{
    DescribedSetting, Gate, SettingKey, SettingKind, SettingPatch, SettingSpec, Settings,
    SettingsConfig, SettingsError, SettingsRegistry,
};

const STEP: SettingKey<u32> = SettingKey::new("counters.largest_step", || 1000);
const SHOWN: SettingKey<Gate> = SettingKey::new("counters.shown", Gate::on);

/// What the server knows of a setting after the plugin has described it.
fn described(spec: &SettingSpec) -> SettingSpec {
    SettingSpec::described(DescribedSetting {
        key: spec.key().to_owned(),
        description: spec.description().to_owned(),
        kind: spec.kind(),
        admin_only: spec.admin_only(),
        default: spec.default_json().clone(),
        schema: spec.schema().clone(),
    })
    .expect("a usable setting")
}

fn registry(specs: Vec<SettingSpec>) -> SettingsRegistry {
    let named = specs.into_iter().map(|s| (s.owner().to_owned(), s));
    SettingsRegistry::build(named.collect()).expect("a registry")
}

#[tokio::test]
async fn the_server_keeps_a_plugins_settings_while_the_plugin_is_there() {
    let f = Fixture::new().await;
    let known = f.settings.list(&f.cx).await.expect("the list").len();
    f.settings.set_plugins(registry(vec![
        described(&STEP.spec().build()),
        described(&SHOWN.spec().build()),
    ]));
    let list = f.settings.list(&f.cx).await.expect("the list");
    assert_eq!(list.len(), known + 2);
    assert!(list.windows(2).all(|w| w[0].key < w[1].key));
    let entry = f.settings.entry(STEP.name()).expect("the default");
    assert_eq!(entry.effective, json!(1000));

    // The plugin's schema decides, and a gate is checked like any other gate.
    let update = async |key: &str, value| {
        let patch = SettingPatch::Merge(value);
        f.settings.update(&f.cx, key, patch, None).await
    };
    for (key, wrong) in [
        (STEP.name(), json!("six")),
        (STEP.name(), json!(-1)),
        (SHOWN.name(), json!({"all": "sometimes"})),
    ] {
        let refused = update(key, wrong.clone()).await;
        assert!(
            matches!(refused, Err(SettingsError::Validation(_))),
            "{key} {wrong}: {refused:?}"
        );
    }
    let view = update(STEP.name(), json!(5)).await.expect("changed");
    assert_eq!(view.effective, json!(5));

    // Set again by a new version of the plugin: the value stays.
    let relaxed = STEP.spec().description("The largest step").build();
    f.settings.set_plugins(registry(vec![described(&relaxed)]));
    assert_eq!(
        f.settings.entry(STEP.name()).expect("it").effective,
        json!(5)
    );
    assert!(f.settings.entry(SHOWN.name()).is_none());

    // Gone with the plugin, and a server's own setting is not touched.
    f.settings.set_plugins(SettingsRegistry::default());
    assert!(f.settings.entry(STEP.name()).is_none());
    assert_eq!(f.settings.get(&LIMIT), 10);
    assert!(matches!(
        f.settings.view(&f.cx, STEP.name()).await,
        Err(SettingsError::NotFound)
    ));
}

#[tokio::test]
async fn stored_values_are_read_when_the_plugin_comes_back() {
    let f = Fixture::new().await;
    support::seed(f.test.admin(), STEP.name(), Some(json!(7)), 3).await;
    f.settings
        .set_plugins(registry(vec![described(&STEP.spec().build())]));
    f.settings.reload().await.expect("read");
    let entry = f.settings.entry(STEP.name()).expect("it");
    assert_eq!((entry.effective, entry.version.get()), (json!(7), 3));
}

#[test]
fn a_setting_with_an_unusable_schema_or_default_is_refused() {
    let setting = |default, schema| DescribedSetting {
        key: "counters.odd".to_owned(),
        description: String::new(),
        kind: SettingKind::Value,
        admin_only: true,
        default,
        schema,
    };
    assert!(SettingSpec::described(setting(json!(1), json!({"type": "teapot"}))).is_err());
    let spec = SettingSpec::described(setting(json!("one"), json!({"type": "integer"})))
        .expect("the schema is fine");
    assert!(SettingsRegistry::build(vec![("counters".to_owned(), spec)]).is_err());
}

/// The plugin's side: no database is asked.
async fn in_a_plugin(f: &Fixture, strict: bool) -> Settings {
    f.other_with(
        registry(vec![STEP.spec().build(), SHOWN.spec().build()]),
        SettingsConfig {
            strict,
            ..SettingsConfig::default()
        },
    )
}

#[tokio::test]
async fn a_plugin_reads_what_was_delivered() {
    let f = Fixture::new().await;
    let settings = in_a_plugin(&f, true).await;
    assert_eq!(settings.get(&STEP), 1000);
    let heard = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let hook = heard.clone();
    settings.on_change(std::sync::Arc::new(move |_, keys| {
        hook.lock().expect("the list").extend(keys.to_vec());
    }));
    let changed = settings.install(vec![
        (STEP.name().to_owned(), json!(5)),
        (SHOWN.name().to_owned(), json!({"all": "sometimes"})),
        ("counters.unknown".to_owned(), json!(1)),
    ]);
    assert_eq!(changed, [STEP.name()]);
    assert_eq!(settings.get(&STEP), 5);
    // What it cannot read changes nothing.
    let shown = settings.entry(SHOWN.name()).expect("it");
    assert_eq!(shown.effective["all"], json!(true));
    // The same again is no change, and back to the default is one.
    assert!(
        settings
            .install(vec![(STEP.name().to_owned(), json!(5))])
            .is_empty()
    );
    assert_eq!(
        settings
            .install(vec![(STEP.name().to_owned(), json!(1000))])
            .len(),
        1
    );
    assert_eq!(settings.get(&STEP), 1000);
    assert_eq!(heard.lock().expect("the list").len(), 2);
}

#[tokio::test]
#[should_panic(expected = "did not register")]
async fn a_key_the_plugin_did_not_register_is_an_error() {
    let f = Fixture::new().await;
    let _ = in_a_plugin(&f, true).await.get(&LIMIT);
}

#[tokio::test]
#[should_panic(expected = "did not register")]
async fn and_so_it_is_when_it_is_read_by_its_name() {
    let f = Fixture::new().await;
    let _ = in_a_plugin(&f, true).await.entry(LIMIT.name());
}

#[tokio::test]
async fn a_module_changes_a_setting_of_its_own_on_both_sides() {
    let f = Fixture::new().await;
    let now = async |settings: &Settings| {
        let change = settings.change_own(&f.cx, STEP.name(), json!(6));
        change.await.map(|()| settings.get(&STEP))
    };
    // In the server it writes the table.
    let server = in_a_plugin(&f, false).await;
    assert_eq!(now(&server).await.expect("changed"), 6);
    let stored: serde_json::Value =
        sqlx::query_scalar("SELECT value FROM settings.value WHERE key = $1")
            .bind(STEP.name())
            .fetch_one(f.test.admin())
            .await
            .expect("the row");
    assert_eq!(stored, json!(6));

    // In a plugin Wrapt is asked, and its answer is the new value.
    let asking = |answer: Result<serde_json::Value, ()>| {
        let change: wrapt_settings::ChangeSetting = std::sync::Arc::new(move |key, patch| {
            assert_eq!((key.as_str(), patch), (STEP.name(), json!(6)));
            let answer = answer.clone();
            Box::pin(async move { answer.map_err(|()| SettingsError::Away("off".to_owned())) })
        });
        f.other_with(
            registry(vec![STEP.spec().build()]),
            SettingsConfig {
                strict: true,
                change: Some(change),
                ..SettingsConfig::default()
            },
        )
    };
    assert_eq!(now(&asking(Ok(json!(7)))).await.expect("changed"), 7);
    let away = asking(Err(()));
    let refused = now(&away).await;
    assert!(
        matches!(refused, Err(SettingsError::Away(_))),
        "{refused:?}"
    );
    assert_eq!(away.get(&STEP), 1000);

    // Nobody but an administrator or the module itself.
    let member = Principal::new(UserId::new(), Role::Member, PrincipalKind::Session);
    let member = wrapt_testkit::ctx_for(member, f.clock.clone());
    let refused = away.change_own(&member, STEP.name(), json!(6)).await;
    assert!(
        matches!(refused, Err(SettingsError::Authz(_))),
        "{refused:?}"
    );
}

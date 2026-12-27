//! The inbox registry's refusals (plan SV8a D4) and its lookups.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use async_trait::async_trait;
use wrapt_core::Ctx;
use wrapt_shell::{RegistryError, ShellRegistry};
use wrapt_shell_api::{
    Channel, ConditionCheck, ConditionItem, EventView, InboxClass, InboxDescriber, InboxDraft,
    InboxTypeSpec, Lifecycle, Severity,
};

const fn spec(id: &'static str) -> InboxTypeSpec {
    InboxTypeSpec {
        id,
        class: InboxClass::ActionItem,
        severity: Severity::Info,
        lifecycle: Lifecycle::Event,
        group_key: None,
        default_channels: &[Channel::InApp],
        resolve_on: &[],
        rate_limit_per_hour: 20,
        done_allowed: true,
    }
}

struct Nothing;
impl InboxDescriber for Nothing {
    fn describe(&self, _ev: &EventView) -> Vec<InboxDraft> {
        Vec::new()
    }
}

struct Yes;
#[async_trait]
impl ConditionCheck for Yes {
    async fn still_true(&self, _cx: &Ctx, _item: &ConditionItem) -> bool {
        true
    }
}

fn condition(id: &'static str) -> InboxTypeSpec {
    InboxTypeSpec {
        lifecycle: Lifecycle::Condition,
        ..spec(id)
    }
}

#[test]
fn a_valid_registry_builds_and_answers_lookups() {
    let reg = ShellRegistry::builder()
        .inbox_type(spec("tasks.assigned"))
        .inbox_type(InboxTypeSpec {
            resolve_on: &["tasks.task.done"],
            ..condition("tasks.overdue")
        })
        .describer("tasks.task.assigned", Arc::new(Nothing))
        .condition("tasks.overdue", Arc::new(Yes))
        .build()
        .unwrap();
    assert_eq!(reg.spec("tasks.assigned").unwrap().id, "tasks.assigned");
    assert!(reg.spec("tasks.nope").is_none());
    assert_eq!(reg.describers_for("tasks.task.assigned").count(), 1);
    assert_eq!(reg.describers_for("tasks.task.other").count(), 0);
    assert!(reg.condition("tasks.overdue").is_some());
    assert!(reg.condition("tasks.assigned").is_none());
    let mut types = reg.event_types();
    types.sort_unstable();
    assert_eq!(types, ["tasks.task.assigned", "tasks.task.done"]);
}

#[test]
fn an_id_that_is_not_module_dot_type_is_refused() {
    for bad in [
        "assigned",
        "Tasks.assigned",
        "tasks.",
        ".assigned",
        "tasks.a.b",
        "tasks.A",
    ] {
        let err = ShellRegistry::builder()
            .inbox_type(spec(bad))
            .build()
            .unwrap_err();
        assert!(matches!(err, RegistryError::BadTypeId(_)), "{bad}: {err:?}");
    }
}

#[test]
fn a_module_outside_the_known_modules_is_refused() {
    let err = ShellRegistry::builder()
        .inbox_type(spec("widgets.thing"))
        .build()
        .unwrap_err();
    assert!(
        matches!(err, RegistryError::UnknownModule { .. }),
        "{err:?}"
    );
}

#[test]
fn a_duplicate_id_is_refused() {
    let err = ShellRegistry::builder()
        .inbox_type(spec("tasks.assigned"))
        .inbox_type(spec("tasks.assigned"))
        .build()
        .unwrap_err();
    assert!(matches!(err, RegistryError::DuplicateType(_)), "{err:?}");
}

#[test]
fn a_condition_type_needs_a_condition_check() {
    let err = ShellRegistry::builder()
        .inbox_type(condition("tasks.overdue"))
        .build()
        .unwrap_err();
    assert!(matches!(err, RegistryError::MissingCondition(_)), "{err:?}");
}

#[test]
fn a_condition_check_for_an_unknown_or_event_type_is_refused() {
    let err = ShellRegistry::builder()
        .condition("tasks.overdue", Arc::new(Yes))
        .build()
        .unwrap_err();
    assert!(matches!(err, RegistryError::OrphanCondition(_)), "{err:?}");
    let err = ShellRegistry::builder()
        .inbox_type(spec("tasks.assigned"))
        .condition("tasks.assigned", Arc::new(Yes))
        .build()
        .unwrap_err();
    assert!(matches!(err, RegistryError::OrphanCondition(_)), "{err:?}");
}

#[test]
fn a_rate_limit_of_zero_is_refused() {
    let err = ShellRegistry::builder()
        .inbox_type(InboxTypeSpec {
            rate_limit_per_hour: 0,
            ..spec("tasks.assigned")
        })
        .build()
        .unwrap_err();
    assert!(matches!(err, RegistryError::ZeroRateLimit(_)), "{err:?}");
}

#[test]
fn an_event_type_must_look_like_module_entity_verb() {
    let err = ShellRegistry::builder()
        .inbox_type(spec("tasks.assigned"))
        .describer("assigned", Arc::new(Nothing))
        .build()
        .unwrap_err();
    assert!(matches!(err, RegistryError::BadEventType(_)), "{err:?}");
    let err = ShellRegistry::builder()
        .inbox_type(InboxTypeSpec {
            resolve_on: &["Bad"],
            ..condition("tasks.overdue")
        })
        .condition("tasks.overdue", Arc::new(Yes))
        .build()
        .unwrap_err();
    assert!(matches!(err, RegistryError::BadEventType(_)), "{err:?}");
}

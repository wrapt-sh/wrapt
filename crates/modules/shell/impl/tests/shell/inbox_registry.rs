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

/// What a plugin named like `module` adds: a type with a condition, and one without.
fn parts(module: &'static str, id: &'static str, overdue: &'static str) -> Parts {
    let parts = ShellRegistry::builder()
        .inbox_type(spec(id))
        .inbox_type(condition(overdue))
        .condition(overdue, Arc::new(Yes));
    (module, parts)
}

type Parts = (&'static str, wrapt_shell::ShellRegistryBuilder);

#[test]
fn installed_plugins_bring_types_and_take_them_along() {
    let reg = ShellRegistry::builder()
        .inbox_type(spec("tasks.assigned"))
        .build()
        .unwrap();
    // The services hold clones; all of them see the change.
    let held = reg.clone();
    let problems = reg.set_plugins([
        parts("acme_desk", "acme_desk.ticket", "acme_desk.overdue"),
        parts("polls", "polls.closed", "polls.overdue"),
    ]);
    assert_eq!(problems, []);
    assert_eq!(held.specs().count(), 5);
    assert!(held.spec("acme_desk.ticket").is_some());
    assert!(held.condition("acme_desk.overdue").is_some());

    // A plugin raises items of its own types only.
    assert!(held.spec_of("polls", "polls.closed").is_some());
    assert!(held.spec_of("polls", "acme_desk.ticket").is_none());
    assert!(held.spec_of("polls", "tasks.assigned").is_none());
    assert!(held.spec_of("polls", "polls.nope").is_none());

    // A check of a plugin that is off is known and does not run.
    reg.set_kind_gate(Arc::new(|name| !name.starts_with("polls.")));
    assert!(held.condition_gated("polls.overdue"));
    assert!(held.condition("polls.overdue").is_none());
    assert!(!held.condition_gated("acme_desk.overdue"));

    assert_eq!(held.set_plugins([]), []);
    assert_eq!(reg.specs().count(), 1);
    assert!(reg.condition("acme_desk.overdue").is_none());
}

struct Refuses;

#[async_trait::async_trait]
impl wrapt_shell_api::CommentPolicy for Refuses {
    async fn may_comment(
        &self,
        _: &wrapt_core::Ctx,
        _: &wrapt_shell_api::Target,
    ) -> Result<bool, wrapt_shell_api::ShellError> {
        Ok(false)
    }
}

#[test]
fn an_installed_plugin_brings_its_comment_rule_and_takes_none_of_others() {
    let prefix = |text| wrapt_core::refs::Prefix::try_new(text).unwrap();
    let with = |text| ShellRegistry::builder().comment_policy(prefix(text), Arc::new(Refuses));
    let reg = with("T").build().unwrap();
    assert_eq!(reg.set_plugins([("polls", with("PL"))]), []);
    assert!(reg.comment_policy(prefix("PL")).is_some());
    assert!(reg.comment_policy(prefix("NO")).is_none());
    for taken in ["T", "PL"] {
        let problem = RegistryError::DuplicateCommentPolicy(taken.to_owned());
        let both = [("polls", with("PL")), ("greedy", with(taken))];
        assert_eq!(reg.set_plugins(both), [problem]);
        assert!(reg.comment_policy(prefix("PL")).is_some());
    }
    assert_eq!(reg.set_plugins([]), []);
    assert!(reg.comment_policy(prefix("PL")).is_none());
}

#[test]
fn an_installed_plugin_takes_no_type_of_others() {
    let reg = ShellRegistry::builder()
        .inbox_type(spec("tasks.assigned"))
        .build()
        .unwrap();
    let fine = || parts("polls", "polls.closed", "polls.overdue");
    let foreign = RegistryError::UnknownModule {
        id: "tasks.done".to_owned(),
        module: "tasks".to_owned(),
    };
    for (greedy, problem) in [
        // A name that is not its own, although nobody has it.
        (parts("desk", "tasks.done", "desk.overdue"), foreign),
        // The module of the server, or of another plugin.
        (
            parts("tasks", "tasks.assigned", "tasks.overdue"),
            RegistryError::DuplicateType("tasks.assigned".to_owned()),
        ),
        (
            fine(),
            RegistryError::DuplicateType("polls.closed".to_owned()),
        ),
    ] {
        assert_eq!(reg.set_plugins([fine(), greedy]), [problem]);
        // Nothing of it is there, and the others keep theirs.
        assert_eq!(reg.specs().count(), 3);
        assert!(reg.condition("polls.overdue").is_some());
        assert!(reg.spec("desk.overdue").is_none());
    }
}

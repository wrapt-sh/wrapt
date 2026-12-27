//! Workflow registration and every SV9 D13 validation rule (T1.3).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;
use std::time::Duration;

use support::workflows::{Definition, Fixture, WidgetFlow};
use wrapt_jobs::{JobSpec, Jobs, Workflow, WorkflowRegistration};
use wrapt_testkit::manual_clock;

macro_rules! definition {
    ($name:ident { $($body:tt)* }) => {
        struct $name;
        impl Definition for $name { $($body)* }
    };
}

definition!(BareKind { const KIND: &'static str = "unqualified"; });
definition!(UpperKind { const KIND: &'static str = "Widgets.flow"; });
definition!(EmptyKindPart { const KIND: &'static str = "widgets..flow"; });
definition!(HyphenKind { const KIND: &'static str = "widgets.bad-flow"; });
definition!(LongKind { const KIND: &'static str = "widgets.aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"; });
definition!(MissingStart {
    const START: &'static str = "missing_start";
    fn queue(step: &str) -> &'static str {
        match step {
            "prepare" | "finish" | "undo" => "default",
            _ => panic!("queue resolver must only see declared steps"),
        }
    }
});
definition!(MissingCompensate { const COMPENSATE: Option<&'static str> = Some("missing_compensate"); });
definition!(DuplicateStep { const STEPS: &'static [&'static str] = &["prepare", "finish", "undo", "finish"]; });
definition!(EmptyStep { const STEPS: &'static [&'static str] = &["prepare", "finish", "undo", ""]; });
definition!(UpperStep { const STEPS: &'static [&'static str] = &["prepare", "finish", "undo", "Bad"]; });
definition!(HyphenStep { const STEPS: &'static [&'static str] = &["prepare", "finish", "undo", "bad-step"]; });
definition!(DottedStep { const STEPS: &'static [&'static str] = &["prepare", "finish", "undo", "bad.step"]; });
definition!(LongStep { const STEPS: &'static [&'static str] = &["prepare", "finish", "undo", "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"]; });
definition!(UnknownQueue {
    fn queue(step: &str) -> &'static str {
        if step == "finish" { "missing_queue" } else { "default" }
    }
});
definition!(ZeroStepAttempts {
    fn max_attempts(step: &str) -> u32 { if step == "undo" { 0 } else { 3 } }
});
definition!(ZeroMin { const MIN_VERSION: u32 = 0; });
definition!(NewerMin { const MIN_VERSION: u32 = 4; });
definition!(ZeroVersion { const VERSION: u32 = 0; const MIN_VERSION: u32 = 0; });
definition!(ZeroAttempts { const MAX_ATTEMPTS: u32 = 0; });
definition!(ZeroTimeout { const TIMEOUT: Duration = Duration::ZERO; });
definition!(ShortTimeout { const TIMEOUT: Duration = Duration::from_millis(999); });
definition!(LongTimeout { const TIMEOUT: Duration = Duration::from_secs(24 * 60 * 60 + 1); });
definition!(MinTimeout { const TIMEOUT: Duration = Duration::from_secs(1); });
definition!(MaxTimeout { const TIMEOUT: Duration = Duration::from_secs(24 * 60 * 60); });
definition!(OtherKind { const KIND: &'static str = "widgets.other"; });

fn error<D: Definition>() -> String {
    Jobs::builder(manual_clock())
        .workflow(Arc::new(Fixture::<D>::new()))
        .build()
        .unwrap_err()
        .to_string()
}

fn names(error: &str, items: &[&str]) {
    for item in items {
        assert!(error.contains(item), "{error} does not name {item:?}");
    }
}

#[test]
fn valid_workflow_registers_its_job_spec_and_both_engine_kinds() {
    let jobs = Jobs::builder(manual_clock())
        .workflow(Arc::new(WidgetFlow::new()))
        .build()
        .unwrap();
    assert_eq!(
        jobs.kind(WidgetFlow::KIND),
        Some(JobSpec {
            kind: WidgetFlow::KIND,
            queue: "media",
            max_attempts: WidgetFlow::MAX_ATTEMPTS,
            timeout: WidgetFlow::TIMEOUT,
            critical: WidgetFlow::CRITICAL,
        })
    );
    for kind in ["jobs.workflow_signal", "jobs.workflow_deadline"] {
        assert_eq!(
            jobs.kind(kind),
            Some(JobSpec {
                kind,
                queue: "default",
                max_attempts: 20,
                timeout: Duration::from_secs(60),
                critical: false,
            })
        );
    }
    assert_eq!(jobs.kinds().len(), 3);
}

#[test]
fn engine_kinds_are_present_once_and_only_with_workflows() {
    let empty = Jobs::builder(manual_clock()).build().unwrap();
    assert!(empty.kind("jobs.workflow_signal").is_none());
    assert!(empty.kind("jobs.workflow_deadline").is_none());
    let jobs = Jobs::builder(manual_clock())
        .workflow(Arc::new(WidgetFlow::new()))
        .workflow(Arc::new(Fixture::<OtherKind>::new()))
        .build()
        .unwrap();
    assert_eq!(jobs.kinds().len(), 4);
}

#[test]
fn erased_registration_matches_typed_registration() {
    let typed = Jobs::builder(manual_clock())
        .workflow(Arc::new(WidgetFlow::new()))
        .build()
        .unwrap();
    let erased = Jobs::builder(manual_clock())
        .workflow_registration(WorkflowRegistration::new(Arc::new(WidgetFlow::new())))
        .build()
        .unwrap();
    assert_eq!(typed.kinds(), erased.kinds());
    assert_eq!(typed.queues(), erased.queues());
}

#[test]
fn malformed_workflow_kinds_name_the_kind() {
    for (error, kind) in [
        (error::<BareKind>(), BareKind::KIND),
        (error::<UpperKind>(), UpperKind::KIND),
        (error::<EmptyKindPart>(), EmptyKindPart::KIND),
        (error::<HyphenKind>(), HyphenKind::KIND),
        (error::<LongKind>(), LongKind::KIND),
    ] {
        names(&error, &[kind]);
    }
}

#[test]
fn collisions_with_jobs_workflows_and_engine_kinds_are_rejected() {
    for kind in [
        WidgetFlow::KIND,
        "jobs.workflow_signal",
        "jobs.workflow_deadline",
    ] {
        for workflow_first in [true, false] {
            let builder = Jobs::builder(manual_clock());
            let builder = if workflow_first {
                builder
                    .workflow(Arc::new(WidgetFlow::new()))
                    .job_kind(support::spec(kind, "default"), Arc::new(support::Noop))
            } else {
                builder
                    .job_kind(support::spec(kind, "default"), Arc::new(support::Noop))
                    .workflow(Arc::new(WidgetFlow::new()))
            };
            names(&builder.build().unwrap_err().to_string(), &[kind]);
        }
    }
    let error = Jobs::builder(manual_clock())
        .workflow(Arc::new(WidgetFlow::new()))
        .workflow_registration(WorkflowRegistration::new(Arc::new(WidgetFlow::new())))
        .build()
        .unwrap_err();
    names(&error.to_string(), &[WidgetFlow::KIND]);
}

#[test]
fn start_and_compensate_must_be_declared_steps() {
    names(
        &error::<MissingStart>(),
        &[WidgetFlow::KIND, "missing_start", "START"],
    );
    names(
        &error::<MissingCompensate>(),
        &[WidgetFlow::KIND, "missing_compensate", "COMPENSATE"],
    );
}

#[test]
fn duplicate_and_invalid_step_names_are_rejected() {
    names(&error::<DuplicateStep>(), &[WidgetFlow::KIND, "finish"]);
    for (error, step) in [
        (error::<EmptyStep>(), ""),
        (error::<UpperStep>(), "Bad"),
        (error::<HyphenStep>(), "bad-step"),
        (error::<DottedStep>(), "bad.step"),
        (error::<LongStep>(), LongStep::STEPS[3]),
    ] {
        names(&error, &[WidgetFlow::KIND, step]);
    }
}

#[test]
fn every_steps_queue_and_attempt_override_are_validated() {
    names(
        &error::<UnknownQueue>(),
        &[WidgetFlow::KIND, "finish", "missing_queue"],
    );
    names(
        &error::<ZeroStepAttempts>(),
        &[WidgetFlow::KIND, "undo", "max_attempts"],
    );
}

#[test]
fn version_range_and_global_attempts_are_validated() {
    for error in [
        error::<ZeroMin>(),
        error::<NewerMin>(),
        error::<ZeroVersion>(),
    ] {
        names(&error, &[WidgetFlow::KIND, "VERSION"]);
    }
    names(
        &error::<ZeroAttempts>(),
        &[WidgetFlow::KIND, "MAX_ATTEMPTS"],
    );
}

#[test]
fn workflow_timeout_uses_inclusive_kr6_bounds() {
    for error in [
        error::<ZeroTimeout>(),
        error::<ShortTimeout>(),
        error::<LongTimeout>(),
    ] {
        names(&error, &[WidgetFlow::KIND, "timeout"]);
    }
    Jobs::builder(manual_clock())
        .workflow(Arc::new(Fixture::<MinTimeout>::new()))
        .build()
        .unwrap();
    Jobs::builder(manual_clock())
        .workflow(Arc::new(Fixture::<MaxTimeout>::new()))
        .build()
        .unwrap();
}

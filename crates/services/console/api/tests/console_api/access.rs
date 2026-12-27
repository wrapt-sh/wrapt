#![allow(clippy::unwrap_used)]

use std::future::Future;
use std::sync::Arc;
use std::task::{Context, Poll, Waker};

use rstest::rstest;
use wrapt_console_api::access::{
    AclVisibility, ConsoleAccess, Denial, NoConsoleAccess, SandboxRef, SandboxRunState, ThreadAcl,
    ThreadRole, decide,
};
use wrapt_console_api::claims::{Mode, TicketKind};
use wrapt_core::{Ctx, id::UserId, time::SystemClock};

#[rstest]
#[case(ThreadRole::Owner, None, Mode::Interactive)]
#[case(ThreadRole::Owner, Some(Mode::Interactive), Mode::Interactive)]
#[case(ThreadRole::Owner, Some(Mode::ReadOnly), Mode::ReadOnly)]
// Product decision (F2-2): only the thread's current owner gets a writable console or SSH. The
// machine holds the owner's personal seat and harness credentials; a collaborator, or the previous owner
// after a handover (who stays a collaborator), watches read-only.
#[case(ThreadRole::Collaborator, None, Mode::ReadOnly)]
#[case(ThreadRole::Collaborator, Some(Mode::Interactive), Mode::ReadOnly)]
#[case(ThreadRole::Collaborator, Some(Mode::ReadOnly), Mode::ReadOnly)]
#[case(ThreadRole::Viewer, None, Mode::ReadOnly)]
#[case(ThreadRole::Viewer, Some(Mode::Interactive), Mode::ReadOnly)]
#[case(ThreadRole::Viewer, Some(Mode::ReadOnly), Mode::ReadOnly)]
fn mode_rule_exhaustive(
    #[case] role: ThreadRole,
    #[case] requested: Option<Mode>,
    #[case] mode: Mode,
    #[values(false, true)] frozen: bool,
    #[values(
        None,
        Some(SandboxRunState::Starting),
        Some(SandboxRunState::Ready),
        Some(SandboxRunState::Suspending),
        Some(SandboxRunState::Suspended),
        Some(SandboxRunState::Gone)
    )]
    state: Option<SandboxRunState>,
    #[values(TicketKind::Console, TicketKind::Ssh, TicketKind::Preview)] kind: TicketKind,
) {
    let sandbox = state.map(|state| SandboxRef {
        sandbox_id: "th-1".into(),
        machine_id: "machine-1".into(),
        state,
    });
    let expected = if frozen || (kind == TicketKind::Ssh && mode == Mode::ReadOnly) {
        Err(Denial::Forbidden)
    } else {
        match state {
            Some(SandboxRunState::Ready) => Ok(mode),
            Some(SandboxRunState::Suspending | SandboxRunState::Suspended) => {
                Err(Denial::ThreadSuspended)
            }
            Some(state) => Err(Denial::NotRunning(state)),
            None => Err(Denial::NotRunning(SandboxRunState::Gone)),
        }
    };
    assert_eq!(
        decide(role, requested, frozen, sandbox.as_ref(), kind),
        expected
    );
}

fn ready<T>(future: impl Future<Output = T>) -> T {
    let mut future = std::pin::pin!(future);
    match future
        .as_mut()
        .poll(&mut Context::from_waker(Waker::noop()))
    {
        Poll::Ready(value) => value,
        Poll::Pending => panic!("NoConsoleAccess must answer immediately"),
    }
}

#[test]
fn no_console_access_answers_none_and_is_object_safe() {
    let access: Arc<dyn ConsoleAccess> = Arc::new(NoConsoleAccess);
    let cx = Ctx::system("console-contract-test", Arc::new(SystemClock));
    assert!(
        ready(access.access(&cx, "TH-1", UserId::new()))
            .unwrap()
            .is_none()
    );
    assert!(ready(access.sandbox(&cx, "th-1")).unwrap().is_none());
}

#[test]
fn acl_wire_shape_matches_events_snapshot() {
    let acl = ThreadAcl {
        visibility: AclVisibility::Restricted,
        principals: vec![uuid::Uuid::nil()],
        data_class: Some("internal".into()),
        data_classes: Vec::new(),
    };
    assert_eq!(
        serde_json::to_string(&acl).unwrap(),
        r#"{"visibility":"restricted","principals":["00000000-0000-0000-0000-000000000000"],"data_class":"internal"}"#
    );
    let org = ThreadAcl {
        visibility: AclVisibility::Org,
        principals: vec![],
        data_class: None,
        data_classes: Vec::new(),
    };
    assert_eq!(
        serde_json::to_string(&org).unwrap(),
        r#"{"visibility":"org","principals":[],"data_class":null}"#
    );
}

/// Pin for OS4d prohibition 6 (ADR-0117 section 4): the host runner never serves another
/// person's thread with write access to the console because collaborators are read-only
/// (ADR-0057 "As built (credential-secrets)", product decision F2-2). Removing this rule from
/// `decide` fails here, whatever else `mode_rule_exhaustive` is changed to expect.
#[test]
fn a_collaborator_never_gets_an_interactive_console_or_ssh() {
    let ready = SandboxRef {
        sandbox_id: "th-1".into(),
        machine_id: "machine-1".into(),
        state: SandboxRunState::Ready,
    };
    for requested in [None, Some(Mode::Interactive), Some(Mode::ReadOnly)] {
        assert_eq!(
            decide(
                ThreadRole::Collaborator,
                requested,
                false,
                Some(&ready),
                TicketKind::Console
            ),
            Ok(Mode::ReadOnly),
            "{requested:?}"
        );
        // SSH needs an interactive mode, which a collaborator can never have.
        assert_eq!(
            decide(
                ThreadRole::Collaborator,
                requested,
                false,
                Some(&ready),
                TicketKind::Ssh
            ),
            Err(Denial::Forbidden),
            "{requested:?}"
        );
    }
    // The owner still can: the rule is about the role, not a blanket denial.
    assert_eq!(
        decide(
            ThreadRole::Owner,
            None,
            false,
            Some(&ready),
            TicketKind::Console
        ),
        Ok(Mode::Interactive)
    );
}

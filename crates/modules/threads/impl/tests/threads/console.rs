//! Threads' side of the console seam (AG4 `ConsoleAccess`, plan G10): who may open the console
//! of a thread, in which role, and what its sandbox looks like right now.

use serde_json::json;
use wrapt_console_api::access::{
    AclVisibility, ConsoleAccess, ConsoleAccessError, SandboxRunState, ThreadRole, decide,
};
use wrapt_console_api::claims::{Mode, TicketKind};
use wrapt_threads_api::{AddMember, MemberRole, ThreadPatch};

use crate::support::*;

fn access(fx: &Fx) -> std::sync::Arc<dyn ConsoleAccess> {
    wrapt_threads::console_access(fx.deps.clone())
}

async fn set_sandbox(fx: &Fx, state: &str, desired: &str) {
    sqlx::query("UPDATE threads.sandbox SET state = $1, desired_state = $2 WHERE id = 'th-1'")
        .bind(state)
        .bind(desired)
        .execute(fx.test.admin())
        .await
        .unwrap();
}

async fn set_machine(fx: &Fx, id: &str) {
    sqlx::query("UPDATE threads.sandbox SET machine = $1 WHERE id = 'th-1'")
        .bind(json!({"id": id, "address": "10.0.0.7"}))
        .execute(fx.test.admin())
        .await
        .unwrap();
}

#[tokio::test]
async fn an_invisible_or_missing_thread_is_none_never_an_error() {
    let fx = Fx::new().await;
    let t = fx.start("work").await;
    let cx = fx.system_cx();
    let a = access(&fx);
    // A missing thread and a malformed key.
    for key in ["TH-99", "TH-0", "T-1", "nonsense", ""] {
        assert!(
            a.access(&cx, key, user(1)).await.unwrap().is_none(),
            "{key}"
        );
    }
    // A private thread is invisible to a member who is not on it.
    fx.service
        .update(
            &fx.cx(member(1)),
            &t.summary.key,
            ThreadPatch {
                private: Some(true),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert!(a.access(&cx, "TH-1", user(2)).await.unwrap().is_none());
    assert!(a.access(&cx, "TH-1", user(1)).await.unwrap().is_some());
    // An unknown user has no access either.
    assert!(
        a.access(&cx, "TH-1", user(99)).await.unwrap().is_none(),
        "no such person"
    );
}

#[tokio::test]
async fn the_role_is_the_members_role_and_a_reader_who_is_not_a_member_is_a_viewer() {
    let fx = Fx::new().await;
    let t = fx.start("work").await;
    let ann = fx.cx(member(1));
    for (who, role) in [(2, MemberRole::Collaborator), (4, MemberRole::Viewer)] {
        fx.service
            .add_member(
                &ann,
                &t.summary.key,
                AddMember {
                    user_id: user(who),
                    role,
                },
            )
            .await
            .unwrap();
    }
    let cx = fx.system_cx();
    let a = access(&fx);
    let role = |n: u128| {
        let a = a.clone();
        let cx = cx.clone();
        async move {
            a.access(&cx, "TH-1", user(n))
                .await
                .unwrap()
                .map(|t| t.role)
        }
    };
    assert_eq!(role(1).await, Some(ThreadRole::Owner));
    assert_eq!(role(2).await, Some(ThreadRole::Collaborator));
    assert_eq!(role(4).await, Some(ThreadRole::Viewer));
    // The thread is visible to the organisation: a member outside it only watches.
    assert_eq!(role(5).await, Some(ThreadRole::Viewer));
    let found = a.access(&cx, "TH-1", user(1)).await.unwrap().unwrap();
    assert_eq!(found.thread_key, "TH-1");
    assert_eq!(found.thread_id, t.summary.id.as_uuid());
    assert!(!found.frozen);
}

#[tokio::test]
async fn a_guest_sees_only_the_threads_they_are_on() {
    let fx = Fx::new().await;
    fx.start("work").await;
    let cx = fx.system_cx();
    let a = access(&fx);
    // User 3 is the fixture's guest.
    assert!(a.access(&cx, "TH-1", user(3)).await.unwrap().is_none());
}

#[tokio::test]
async fn the_sandbox_state_follows_the_threads_lifecycle() {
    let fx = Fx::new().await;
    fx.start("work").await;
    let cx = fx.system_cx();
    let a = access(&fx);
    let look = |fx: &Fx| {
        let a = a.clone();
        let cx = cx.clone();
        let _ = fx;
        async move {
            a.access(&cx, "TH-1", user(1))
                .await
                .unwrap()
                .unwrap()
                .sandbox
        }
    };
    set_machine(&fx, "m-1").await;
    for (state, desired, expected) in [
        ("pending", "running", SandboxRunState::Starting),
        ("claiming", "running", SandboxRunState::Starting),
        ("attaching", "running", SandboxRunState::Starting),
        ("booting", "running", SandboxRunState::Starting),
        ("resuming", "running", SandboxRunState::Starting),
        ("ready", "running", SandboxRunState::Ready),
        // The thread was asked to suspend: streams must close at once.
        ("ready", "suspended", SandboxRunState::Suspending),
        ("ready", "finished", SandboxRunState::Suspending),
        ("suspending", "suspended", SandboxRunState::Suspending),
        ("suspended_hot", "suspended", SandboxRunState::Suspended),
        ("suspended_cold", "cold", SandboxRunState::Suspended),
        ("terminated", "finished", SandboxRunState::Gone),
        ("failed", "running", SandboxRunState::Gone),
    ] {
        set_sandbox(&fx, state, desired).await;
        let sandbox = look(&fx).await.unwrap_or_else(|| panic!("{state}"));
        assert_eq!(sandbox.state, expected, "{state}/{desired}");
        assert_eq!(sandbox.sandbox_id, "th-1");
    }
    // The machine changes on resume, and the lookup says so.
    set_sandbox(&fx, "ready", "running").await;
    assert_eq!(look(&fx).await.unwrap().machine_id, "m-1");
    set_machine(&fx, "m-2").await;
    assert_eq!(look(&fx).await.unwrap().machine_id, "m-2");
}

#[tokio::test]
async fn a_frozen_owner_freezes_the_console() {
    let fx = Fx::new().await;
    fx.start("work").await;
    let cx = fx.system_cx();
    let a = access(&fx);
    assert!(
        !a.access(&cx, "TH-1", user(1))
            .await
            .unwrap()
            .unwrap()
            .frozen
    );
    sqlx::query(
        "INSERT INTO threads.user_freeze (user_id, frozen_by, frozen_at, reason) VALUES ($1, $2, now(), 'test')",
    )
    .bind(user(1).as_uuid())
    .bind(user(4).as_uuid())
    .execute(fx.test.admin())
    .await
    .unwrap();
    assert!(
        a.access(&cx, "TH-1", user(1))
            .await
            .unwrap()
            .unwrap()
            .frozen
    );
    // A collaborator of the frozen owner's thread is frozen out too.
    assert!(
        a.access(&cx, "TH-1", user(2))
            .await
            .unwrap()
            .unwrap()
            .frozen
    );
}

#[tokio::test]
async fn the_background_lookup_returns_the_sandbox_with_the_threads_acl() {
    let fx = Fx::new().await;
    let t = fx.start("work").await;
    set_machine(&fx, "m-7").await;
    set_sandbox(&fx, "ready", "running").await;
    let cx = fx.system_cx();
    let a = access(&fx);
    let state = a.sandbox(&cx, "th-1").await.unwrap().unwrap();
    assert_eq!(state.thread_key, "TH-1");
    assert_eq!(state.thread_id, t.summary.id.as_uuid());
    assert_eq!(state.machine_id.as_deref(), Some("m-7"));
    assert_eq!(state.state, SandboxRunState::Ready);
    assert_eq!(state.acl.visibility, AclVisibility::Org);
    // Private: the ACL names the members.
    fx.service
        .update(
            &fx.cx(member(1)),
            "TH-1",
            ThreadPatch {
                private: Some(true),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    let state = a.sandbox(&cx, "th-1").await.unwrap().unwrap();
    assert_eq!(state.acl.visibility, AclVisibility::Restricted);
    assert_eq!(state.acl.principals, [user(1).as_uuid()]);
    // No machine, no machine id.
    sqlx::query("UPDATE threads.sandbox SET machine = NULL WHERE id = 'th-1'")
        .execute(fx.test.admin())
        .await
        .unwrap();
    assert!(
        a.sandbox(&cx, "th-1")
            .await
            .unwrap()
            .unwrap()
            .machine_id
            .is_none()
    );
    // Unknown and malformed ids are None.
    for id in ["th-99", "th-0", "x", "th-1/../x", ""] {
        assert!(a.sandbox(&cx, id).await.unwrap().is_none(), "{id}");
    }
}

#[tokio::test]
async fn a_failing_store_is_an_error_never_an_answer() {
    let fx = Fx::new().await;
    fx.start("work").await;
    let a = access(&fx);
    let cx = fx.system_cx();
    sqlx::query("ALTER TABLE threads.thread RENAME TO thread_gone")
        .execute(fx.test.admin())
        .await
        .unwrap();
    assert!(matches!(
        a.access(&cx, "TH-1", user(1)).await,
        Err(ConsoleAccessError::Unavailable(_) | ConsoleAccessError::Internal(_))
    ));
    assert!(matches!(
        a.sandbox(&cx, "th-1").await,
        Err(ConsoleAccessError::Unavailable(_) | ConsoleAccessError::Internal(_))
    ));
}

#[tokio::test]
async fn before_the_app_fills_the_late_cell_the_provider_is_unavailable() {
    let fx = Fx::new().await;
    let late = wrapt_threads::LateThreads::new();
    let a = late.console_access();
    let cx = fx.system_cx();
    assert!(matches!(
        a.access(&cx, "TH-1", user(1)).await,
        Err(ConsoleAccessError::Unavailable(_))
    ));
    assert!(matches!(
        a.sandbox(&cx, "th-1").await,
        Err(ConsoleAccessError::Unavailable(_))
    ));
    late.set(fx.deps.clone());
    fx.start("work").await;
    assert!(a.access(&cx, "TH-1", user(1)).await.unwrap().is_some());
}

/// F2-2: the machine holds the current owner's personal seat, keys and
/// agent token, so only the current owner opens a writable console or SSH. A collaborator and the
/// previous owner (who stays a collaborator after a handover) watch read-only.
#[tokio::test]
async fn only_the_current_owner_gets_an_interactive_console_even_after_a_handover() {
    let fx = Fx::new().await;
    let t = fx.start("work").await;
    let ann = fx.cx(member(1));
    fx.service
        .add_member(
            &ann,
            &t.summary.key,
            AddMember {
                user_id: user(4),
                role: MemberRole::Collaborator,
            },
        )
        .await
        .unwrap();
    set_machine(&fx, "m-1").await;
    set_sandbox(&fx, "ready", "running").await;
    let cx = fx.system_cx();
    let a = access(&fx);
    // What the gateway grants a request for the default (writable) console, and for SSH.
    let granted = |who: u128, kind: TicketKind| {
        let a = a.clone();
        let cx = cx.clone();
        async move {
            let found = a.access(&cx, "TH-1", user(who)).await.unwrap().unwrap();
            decide(found.role, None, found.frozen, found.sandbox.as_ref(), kind)
        }
    };
    assert_eq!(granted(1, TicketKind::Console).await, Ok(Mode::Interactive));
    assert_eq!(granted(1, TicketKind::Ssh).await, Ok(Mode::Interactive));
    for reader in [4, 5] {
        assert_eq!(
            granted(reader, TicketKind::Console).await,
            Ok(Mode::ReadOnly),
            "user {reader}"
        );
        assert!(granted(reader, TicketKind::Ssh).await.is_err());
    }

    // Hand TH-1 to user 2: suspend it, then request and accept.
    fx.service
        .suspend(&ann, &t.summary.key, None)
        .await
        .unwrap();
    fx.report_sandbox(&t.summary.key, "suspended_hot").await;
    fx.service
        .request_handover(
            &ann,
            &t.summary.key,
            wrapt_threads_api::RequestHandover { to: user(2) },
        )
        .await
        .unwrap();
    fx.service
        .accept_handover(&fx.cx(member(2)), &t.summary.key)
        .await
        .unwrap();
    set_machine(&fx, "m-2").await;
    set_sandbox(&fx, "ready", "running").await;
    assert_eq!(granted(2, TicketKind::Console).await, Ok(Mode::Interactive));
    assert_eq!(
        granted(1, TicketKind::Console).await,
        Ok(Mode::ReadOnly),
        "the previous owner no longer writes to the new owner's machine"
    );
    assert!(granted(1, TicketKind::Ssh).await.is_err());
}

async fn managed_local(fx: &Fx, console_account: Option<uuid::Uuid>, enabled: bool) {
    let mut setting = json!({
        "enabled": enabled,
        "profile": "managed-local",
        "service_account_id": uuid::Uuid::from_u128(0x0192_0000_0000_7000_8000_0000_0000_0a01),
        "acknowledged_by": user(1).as_uuid(),
        "acknowledged_at": "2026-11-30T10:00:00Z",
    });
    if let Some(account) = console_account {
        setting["console_account_id"] = json!(account);
    }
    fx.set("threads.local_runner", setting).await;
}

/// LC1: a thread whose sandbox is pinned to the managed local runner is `local` (its console is
/// behind the gateway beside that runner, and it has no SSH); any other thread is not.
#[tokio::test]
async fn a_thread_on_the_managed_local_runner_is_local() {
    let fx = Fx::new().await;
    fx.start("work").await;
    managed_local(&fx, None, true).await;
    sqlx::query(
        "INSERT INTO threads.runner_profile (name, kind, config, capabilities, enabled) \
         VALUES ('managed-local', 'host', '{}', '{\"console\":\"tunnel\"}', true)",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
    let cx = fx.system_cx();
    let a = access(&fx);
    assert!(!a.access(&cx, "TH-1", user(1)).await.unwrap().unwrap().local);
    sqlx::query("UPDATE threads.sandbox SET runner = 'managed-local' WHERE id = 'th-1'")
        .execute(fx.test.admin())
        .await
        .unwrap();
    assert!(a.access(&cx, "TH-1", user(1)).await.unwrap().unwrap().local);
}

/// LC1: the managed console's service account is a gateway while the local runner is on (and
/// while it stops), never another account, never once it is off.
#[tokio::test]
async fn the_managed_console_account_is_a_gateway_only_while_the_runner_is_on() {
    let fx = Fx::new().await;
    let console = uuid::Uuid::from_u128(0x0192_0000_0000_7000_8000_0000_0000_0c01);
    let other = uuid::Uuid::from_u128(0x0192_0000_0000_7000_8000_0000_0000_0c02);
    let a = access(&fx);
    assert!(!a.accepts_gateway(console));
    managed_local(&fx, Some(console), true).await;
    assert!(a.accepts_gateway(console));
    assert!(!a.accepts_gateway(other));
    managed_local(&fx, Some(console), false).await;
    assert!(!a.accepts_gateway(console));
}

/// LC1: the lock holder's supervisor gets the console account: created once (a `local-console`
/// account with `sandbox:admin`), recorded, reused; refused while the runner is off; a live
/// stranger with the same name is never adopted (a conflict until it is revoked).
#[tokio::test]
async fn the_console_account_is_created_once_recorded_and_never_adopted_by_name() {
    use wrapt_threads::runner::local::{LOCAL_RUNNER, ensure_console_account};
    let fx = Fx::new().await;
    // The settings service writes an audit row with each guarded write (as in the app).
    sqlx::raw_sql(
        "GRANT USAGE ON SCHEMA audit TO harness_settings; \
         GRANT INSERT ON audit.entry TO harness_settings",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
    assert!(ensure_console_account(&fx.deps).await.is_err(), "off");
    let system = fx.system_cx();
    let accounts = fx.deps.identity.service_accounts();
    let stranger = accounts
        .create(
            &system,
            wrapt_identity::CreateServiceAccount {
                name: "local-console".into(),
                scopes: vec!["sandbox:admin".parse().unwrap()],
                expires_in_days: None,
            },
        )
        .await
        .unwrap()
        .id;
    managed_local(&fx, None, true).await;
    assert!(matches!(
        ensure_console_account(&fx.deps).await,
        Err(wrapt_threads_api::ThreadsError::Conflict(_))
    ));
    accounts.revoke(&system, stranger).await.unwrap();
    let first = ensure_console_account(&fx.deps).await.unwrap();
    assert_ne!(first, stranger);
    fx.deps.settings.load().await.unwrap();
    assert_eq!(
        fx.deps.settings.get(&LOCAL_RUNNER).console_account_id,
        Some(first)
    );
    assert_eq!(ensure_console_account(&fx.deps).await.unwrap(), first);
    let live = accounts.list(&system).await.unwrap();
    let account = live.iter().find(|a| a.id == first).unwrap();
    assert_eq!(account.name, "local-console");
    // The recorded account is a gateway only while the runner is on.
    assert!(access(&fx).accepts_gateway(first));
}

/// PR review M2: when recording the new console account fails, the account is revoked, so the
/// next attempt (the database back) makes a new one instead of meeting a "stranger".
#[tokio::test]
async fn a_console_account_whose_recording_failed_is_revoked_and_the_retry_succeeds() {
    use wrapt_threads::runner::local::{LOCAL_RUNNER, ensure_console_account};
    let fx = Fx::new().await;
    managed_local(&fx, None, true).await;
    // Without the audit grant the settings service cannot write: the recording fails.
    assert!(matches!(
        ensure_console_account(&fx.deps).await,
        Err(wrapt_threads_api::ThreadsError::Unavailable)
    ));
    let system = fx.system_cx();
    let live = fx
        .deps
        .identity
        .service_accounts()
        .list(&system)
        .await
        .unwrap();
    assert!(
        !live.iter().any(|a| a.name == "local-console"),
        "the unrecorded account is revoked"
    );
    sqlx::raw_sql(
        "GRANT USAGE ON SCHEMA audit TO harness_settings; \
         GRANT INSERT ON audit.entry TO harness_settings",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
    let id = ensure_console_account(&fx.deps).await.unwrap();
    fx.deps.settings.load().await.unwrap();
    assert_eq!(
        fx.deps.settings.get(&LOCAL_RUNNER).console_account_id,
        Some(id)
    );
}

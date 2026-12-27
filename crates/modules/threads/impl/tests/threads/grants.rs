//! The agent grant of a thread (plan AG6a D8, G6; threads-ux-v2 D4): every installed
//! module and the owner's classes, issue on admission, the recoverable intent -> issue -> record
//! -> adopt protocol, revocation on every way a thread stops, re-issue on resume, reconcile and
//! renewal, which raises the classification before the grant carries a gained class.

use serde_json::json;
use wrapt_core::Timestamp;
use wrapt_core::principal::DataClass;
use wrapt_identity::AgentGrant;
use wrapt_threads::grants::{self, Recorded};
use wrapt_threads_api::{DataSource, FinishThread};

use super::support::*;

fn names(v: &[String]) -> Vec<&str> {
    v.iter().map(String::as_str).collect()
}

#[test]
fn access_follows_the_installed_modules_and_the_owners_classes() {
    // No module and no class: only the always-on scopes. No unconditional tasks:write (B3).
    let none = grants::access_for(&[], &[]);
    assert_eq!(
        names(&none.scopes),
        [
            "comments:write",
            "inbox:write",
            "internet:read",
            "links:read",
            "review:write",
            "search:read",
            "threads:read",
            "threads:write"
        ]
    );
    assert_eq!(
        names(&none.toolsets),
        [
            "comments",
            "core",
            "inbox",
            "internet",
            "review",
            "threads",
            "threads-write"
        ]
    );
    assert!(none.data_classes.is_empty());
    assert_eq!(
        none.policies,
        json!({
            "tasks:write": {"mode": "direct"},
            "notes:write": {"mode": "direct"},
            "boards:write": {"mode": "direct"},
            "campaigns:write": {"mode": "direct"},
            "outreach:write": {"mode": "review"},
            "threads:write": {"mode": "direct"},
            "comments:write": {"mode": "direct"},
            "*": {"mode": "review"}
        })
    );

    // A member without classes: the scopes and toolsets of every installed module.
    let installed = [
        DataSource::Tasks,
        DataSource::Notes,
        DataSource::Boards,
        DataSource::Campaigns,
        DataSource::Outreach,
    ];
    let member = grants::access_for(&installed, &[]);
    for scope in [
        "tasks:read",
        "tasks:write",
        "notes:read",
        "notes:write",
        "boards:read",
        "boards:write",
        "campaigns:read",
        "campaigns:write",
        // A goal is validated against the metric catalog as the caller (plan amendment A3).
        "product:read",
    ] {
        assert!(names(&member.scopes).contains(&scope), "{scope}");
    }
    for toolset in [
        "tasks",
        "tasks-write",
        "notes",
        "notes-write",
        "boards",
        "boards-write",
        "campaigns",
        "campaigns-partners",
        "campaigns-write",
        "outreach",
        "outreach-write",
    ] {
        assert!(names(&member.toolsets).contains(&toolset), "{toolset}");
    }
    for scope in ["outreach:read", "outreach:write"] {
        assert!(names(&member.scopes).contains(&scope), "{scope}");
    }
    // Mail is never direct: a draft is a proposal a person approves (ADR-0110 §4).
    assert_eq!(member.policies["outreach:write"], json!({"mode": "review"}));
    assert_ne!(member.policies["outreach:write"]["mode"], "direct");
    assert!(
        !names(&member.scopes).contains(&"revenue:read"),
        "not installed"
    );
    assert!(member.data_classes.is_empty());

    // Every module: scopes and toolsets, read-only where the module is.
    let all = grants::access_for(DataSource::ALL, &[]);
    for scope in [
        "tasks:write",
        "notes:write",
        "boards:write",
        "meetings:read",
        "crm:write",
        "ab:write",
        "web:write",
        "product:write",
        "revenue:read",
    ] {
        assert!(names(&all.scopes).contains(&scope), "{scope}");
    }
    assert!(!names(&all.scopes).contains(&"meetings:write"));
    assert!(!names(&all.scopes).contains(&"revenue:write"));
    for toolset in ["meetings", "product-sql", "revenue", "crm-write", "ab"] {
        assert!(names(&all.toolsets).contains(&toolset), "{toolset}");
    }
    // Sorted, no duplicates.
    let mut sorted = all.scopes.clone();
    sorted.sort();
    sorted.dedup();
    assert_eq!(sorted, all.scopes);

    // The classes are the owner's held classes, never `secrets`, in a stable order.
    let held = grants::access_for(
        &installed,
        &[
            DataClass::Secrets,
            DataClass::CrmPii,
            DataClass::Revenue,
            DataClass::Revenue,
        ],
    );
    assert_eq!(names(&held.data_classes), ["crm.pii", "revenue"]);
}

async fn live_grant(fx: &Fx, sandbox: &str) -> AgentGrant {
    fx.deps
        .identity
        .agent_grants()
        .latest_for_sandbox(&fx.system_cx(), sandbox)
        .await
        .unwrap()
}

async fn stored(fx: &Fx, grant: &AgentGrant) -> AgentGrant {
    fx.deps
        .identity
        .agent_grants()
        .get(&fx.system_cx(), grant.id)
        .await
        .unwrap()
}

async fn is_live(fx: &Fx, grant: &AgentGrant) -> bool {
    let g = stored(fx, grant).await;
    g.revoked_at.is_none() && g.expires_at > fx.now()
}

type GrantRow = (String, Option<uuid::Uuid>, Option<Timestamp>);

async fn row(fx: &Fx, key: &str) -> GrantRow {
    sqlx::query_as(
        "SELECT s.grant_state, s.grant_id, s.grant_intent_at FROM threads.sandbox s
         JOIN threads.thread t ON t.id = s.thread_id WHERE t.number = $1",
    )
    .bind(number_of(key))
    .fetch_one(fx.test.admin())
    .await
    .unwrap()
}

async fn restart_commands(fx: &Fx) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM threads.driver_command WHERE kind = 'restart_driver'")
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn admission_issues_a_grant_with_every_installed_module() {
    let fx = Fx::new().await;
    let t = fx.start("Fix the login redirect").await;
    assert_eq!(t.summary.status.as_str(), "provisioning");
    let g = live_grant(&fx, "th-1").await;
    assert!(is_live(&fx, &g).await);
    assert_eq!(g.on_behalf_of, user(1));
    assert_eq!(g.subject.to_string(), "TH-1");
    assert_eq!(g.sandbox_id.as_deref(), Some("th-1"));
    // Every installed module (the fixture installs Tasks, Notes, Revenue and CRM).
    let scopes: Vec<String> = g.scopes.iter().map(ToString::to_string).collect();
    for scope in [
        "tasks:write",
        "notes:write",
        "boards:read",
        "boards:write",
        "revenue:read",
        "crm:write",
    ] {
        assert!(scopes.contains(&scope.to_owned()), "{scope}");
    }
    for toolset in ["boards", "boards-write", "campaigns", "campaigns-write"] {
        assert!(g.toolsets.contains(&toolset.to_owned()), "{toolset}");
    }
    assert!(scopes.contains(&"campaigns:read".to_owned()));
    assert_eq!(g.policies["boards:write"], json!({"mode": "direct"}));
    assert_eq!(g.policies["campaigns:write"], json!({"mode": "direct"}));
    assert!(
        !scopes.contains(&"meetings:read".to_owned()),
        "not installed"
    );
    assert!(g.data_classes.is_empty(), "this owner holds no class");
    assert!(g.toolsets.contains(&"threads-write".to_owned()));
    // 12 hours, and limited to its own thread.
    assert_eq!(g.expires_at, plus(fx.now(), 12 * 3600));
    let limit = g.resource_limit.expect("limited to the thread");
    assert!(limit.limits("threads"));
    assert!(limit.entities().all(|e| e.reference.to_string() == "TH-1"));
    // The thread's record follows.
    let (state, id, intent) = row(&fx, "TH-1").await;
    assert_eq!(state, "live");
    assert_eq!(id, Some(g.id.as_uuid()));
    assert!(intent.is_some());
}

#[tokio::test]
async fn a_grant_issued_while_tasks_is_not_enabled_carries_no_tasks_scope_or_toolset() {
    let fx = Fx::new().await;
    fx.modules.disable("tasks");
    fx.start("Fix the login redirect").await;
    let g = live_grant(&fx, "th-1").await;
    let scopes: Vec<String> = g.scopes.iter().map(ToString::to_string).collect();
    assert!(
        scopes.iter().all(|s| !s.starts_with("tasks:")),
        "no Tasks scope: {scopes:?}"
    );
    assert!(
        g.toolsets.iter().all(|t| !t.starts_with("tasks")),
        "no Tasks toolset: {:?}",
        g.toolsets
    );
    // The other installed modules are granted as before.
    assert!(scopes.contains(&"notes:write".to_owned()), "{scopes:?}");
}

#[tokio::test]
async fn a_grant_issued_while_mail_is_not_enabled_carries_no_outreach_scope_or_toolset() {
    let fx = Fx::new().await;
    // Mail's module namespace is `outreach`, not the plugin id `mail` (PL7 Mail review M3).
    fx.modules.disable("outreach");
    fx.start("Fix the login redirect").await;
    let g = live_grant(&fx, "th-1").await;
    let scopes: Vec<String> = g.scopes.iter().map(ToString::to_string).collect();
    assert!(
        scopes.iter().all(|s| !s.starts_with("outreach:")),
        "no Mail scope: {scopes:?}"
    );
    assert!(
        g.toolsets.iter().all(|t| !t.starts_with("outreach")),
        "no Mail toolset: {:?}",
        g.toolsets
    );
    assert!(scopes.contains(&"tasks:write".to_owned()), "{scopes:?}");
}

#[tokio::test]
async fn the_owners_held_classes_are_in_the_grant_and_never_secrets() {
    let fx = Fx::new().await;
    for class in [DataClass::Revenue, DataClass::CrmPii, DataClass::Secrets] {
        fx.hold(1, class).await;
    }
    let cx = fx.cx(with_classes(
        member(1),
        &[DataClass::Revenue, DataClass::CrmPii, DataClass::Secrets],
    ));
    let t = fx
        .service
        .create(&cx, input(json!({"goal": "x"})))
        .await
        .unwrap();
    assert_eq!(t.classes, [DataClass::Revenue, DataClass::CrmPii]);
    let g = live_grant(&fx, "th-1").await;
    let mut classes: Vec<&str> = g.data_classes.iter().map(|c| c.as_str()).collect();
    classes.sort_unstable();
    assert_eq!(classes, ["crm.pii", "revenue"]);
    assert!(g.toolsets.contains(&"revenue".to_owned()));
}

#[tokio::test]
async fn a_guests_thread_runs_without_a_grant() {
    let fx = Fx::new().await;
    let cx = fx.cx(guest(3));
    let t = fx
        .service
        .create(&cx, input(json!({"goal": "look around"})))
        .await
        .unwrap();
    assert_eq!(t.summary.status.as_str(), "provisioning");
    let err = fx
        .deps
        .identity
        .agent_grants()
        .latest_for_sandbox(&fx.system_cx(), "th-1")
        .await
        .unwrap_err();
    assert!(matches!(err, wrapt_identity::IdentityError::NotFound));
    assert_eq!(row(&fx, "TH-1").await.0, "none");
}

#[tokio::test]
async fn suspend_stop_and_finish_revoke_and_resume_issues_a_new_grant() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    fx.start("one").await;
    let first = live_grant(&fx, "th-1").await;

    fx.service.suspend(&cx, "TH-1", None).await.unwrap();
    assert!(!is_live(&fx, &first).await);
    assert_eq!(row(&fx, "TH-1").await.0, "none");
    assert_eq!(
        stored(&fx, &first).await.revoked_reason.as_deref(),
        Some("thread_suspended")
    );

    fx.service.resume(&cx, "TH-1", None).await.unwrap();
    let second = live_grant(&fx, "th-1").await;
    assert_ne!(second.id, first.id);
    assert!(is_live(&fx, &second).await);
    assert_eq!(row(&fx, "TH-1").await.1, Some(second.id.as_uuid()));

    // Stop revokes at once.
    fx.service.stop(&cx, "TH-1", None).await.unwrap();
    assert!(!is_live(&fx, &second).await);
    assert_eq!(
        stored(&fx, &second).await.revoked_reason.as_deref(),
        Some("thread_stopped")
    );

    // Finish revokes too.
    fx.service.resume(&cx, "TH-1", None).await.unwrap();
    let third = live_grant(&fx, "th-1").await;
    assert!(is_live(&fx, &third).await);
    fx.service
        .finish(
            &cx,
            "TH-1",
            FinishThread {
                result: None,
                force: false,
            },
            None,
        )
        .await
        .unwrap();
    assert!(!is_live(&fx, &third).await);
    assert_eq!(
        stored(&fx, &third).await.revoked_reason.as_deref(),
        Some("thread_finished")
    );
}

/// A thread with a running sandbox and no recorded grant: the state after a crash that lost the
/// admission's grant, built by undoing what admission did.
async fn thread_without_grant(fx: &Fx) {
    fx.start("recover").await;
    let g = live_grant(fx, "th-1").await;
    fx.deps
        .identity
        .agent_grants()
        .revoke(&fx.system_cx(), g.id, "test_setup")
        .await
        .unwrap();
    fx.exec(
        "UPDATE threads.sandbox SET grant_state = 'none', grant_id = NULL, grant_intent_at = NULL WHERE thread_id = $1",
        "TH-1",
    )
    .await;
}

#[tokio::test]
async fn a_crash_between_issue_and_record_is_adopted_on_retry() {
    let fx = Fx::new().await;
    thread_without_grant(&fx).await;
    fx.advance(60);

    let intent = grants::record_intent(&fx.deps, "TH-1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row(&fx, "TH-1").await.0, "issuing");
    let issued = grants::issue(&fx.deps, &intent).await.unwrap();
    // ... crash: the grant id was never recorded.
    assert_eq!(row(&fx, "TH-1").await.1, None);

    // The retry reuses the open intent and adopts the live grant instead of failing on
    // identity's one-live-grant-per-sandbox rule.
    let again = grants::record_intent(&fx.deps, "TH-1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(again.at, intent.at, "the open intent is kept");
    let adopted = grants::issue(&fx.deps, &again).await.unwrap();
    assert_eq!(adopted, issued);
    assert_eq!(
        grants::record(&fx.deps, &again, adopted).await.unwrap(),
        Recorded::Live
    );
    let (state, id, _) = row(&fx, "TH-1").await;
    assert_eq!((state.as_str(), id), ("live", Some(issued.as_uuid())));
}

#[tokio::test]
async fn a_crash_then_stop_leaves_no_live_grant() {
    let fx = Fx::new().await;
    thread_without_grant(&fx).await;
    let intent = grants::record_intent(&fx.deps, "TH-1")
        .await
        .unwrap()
        .unwrap();
    let issued = grants::issue(&fx.deps, &intent).await.unwrap();
    // Crash before the record: live in identity, unknown to the thread row.
    let g = live_grant(&fx, "th-1").await;
    assert_eq!(g.id, issued);
    assert!(is_live(&fx, &g).await);

    fx.service
        .stop(&fx.cx(member(1)), "TH-1", None)
        .await
        .unwrap();
    // Stop revokes the sandbox's latest grant whatever id is recorded.
    assert!(!is_live(&fx, &g).await);
    assert_eq!(row(&fx, "TH-1").await.0, "none");
}

#[tokio::test]
async fn issuance_racing_stop_revokes_the_fresh_grant() {
    let fx = Fx::new().await;
    thread_without_grant(&fx).await;
    let intent = grants::record_intent(&fx.deps, "TH-1")
        .await
        .unwrap()
        .unwrap();
    // The stop lands between the intent and the issue: nothing is live yet, nothing to revoke.
    fx.service
        .stop(&fx.cx(member(1)), "TH-1", None)
        .await
        .unwrap();
    let issued = grants::issue(&fx.deps, &intent).await.unwrap();
    // The conditional record sees a newer generation and a thread without a grant-bearing state:
    // the fresh grant is revoked at once.
    assert_eq!(
        grants::record(&fx.deps, &intent, issued).await.unwrap(),
        Recorded::Revoked
    );
    let g = live_grant(&fx, "th-1").await;
    assert_eq!(g.id, issued);
    assert!(!is_live(&fx, &g).await);
    assert_eq!(row(&fx, "TH-1").await.1, None);
}

#[tokio::test]
async fn reconcile_revokes_a_grant_of_the_wrong_owner() {
    let fx = Fx::new().await;
    fx.start("owner").await;
    let g = live_grant(&fx, "th-1").await;
    // The thread changed hands without the grant following (a lost handover step).
    let other = user(2).as_uuid();
    sqlx::query("UPDATE threads.thread SET owner_id = $1")
        .bind(other)
        .execute(fx.test.admin())
        .await
        .unwrap();
    let summary = grants::reconcile(&fx.deps).await.unwrap();
    assert_eq!(summary.revoked, 1);
    assert!(!is_live(&fx, &g).await);
}

#[tokio::test]
async fn reconcile_revokes_a_grant_on_a_thread_that_may_not_hold_one() {
    let fx = Fx::new().await;
    fx.start("stale").await;
    let g = live_grant(&fx, "th-1").await;
    // The thread was suspended while the revoke was lost.
    fx.exec(
        "UPDATE threads.thread SET status = 'suspended' WHERE id = $1",
        "TH-1",
    )
    .await;
    let summary = grants::reconcile(&fx.deps).await.unwrap();
    assert_eq!(summary.revoked, 1);
    assert!(!is_live(&fx, &g).await);
    assert_eq!(row(&fx, "TH-1").await.0, "none");
}

#[tokio::test]
async fn reconcile_revokes_a_grant_created_before_the_current_intent_and_issues_anew() {
    let fx = Fx::new().await;
    fx.start("older").await;
    let old = live_grant(&fx, "th-1").await;
    fx.advance(600);
    // A newer intent exists (the thread was re-admitted) but the grant predates it.
    let at = fx.now();
    sqlx::query(
        "UPDATE threads.sandbox SET grant_state = 'issuing', grant_id = NULL, grant_intent_at = $1",
    )
    .bind(at)
    .execute(fx.test.admin())
    .await
    .unwrap();
    fx.advance(120);
    let summary = grants::reconcile(&fx.deps).await.unwrap();
    assert_eq!(summary.revoked, 1);
    assert_eq!(summary.issued, 1);
    assert!(!is_live(&fx, &old).await);
    let fresh = live_grant(&fx, "th-1").await;
    assert_ne!(fresh.id, old.id);
    assert!(is_live(&fx, &fresh).await);
    let (state, id, _) = row(&fx, "TH-1").await;
    assert_eq!((state.as_str(), id), ("live", Some(fresh.id.as_uuid())));
}

#[tokio::test]
async fn reconcile_adopts_a_matching_grant_that_was_never_recorded() {
    let fx = Fx::new().await;
    thread_without_grant(&fx).await;
    fx.advance(60);
    let intent = grants::record_intent(&fx.deps, "TH-1")
        .await
        .unwrap()
        .unwrap();
    let issued = grants::issue(&fx.deps, &intent).await.unwrap();
    // Within the grace period reconcile leaves an in-flight protocol alone.
    let summary = grants::reconcile(&fx.deps).await.unwrap();
    assert_eq!(
        (summary.adopted, summary.revoked, summary.issued),
        (0, 0, 0)
    );
    fx.advance(120);
    let summary = grants::reconcile(&fx.deps).await.unwrap();
    assert_eq!(
        (summary.adopted, summary.revoked, summary.issued),
        (1, 0, 0)
    );
    let (state, id, _) = row(&fx, "TH-1").await;
    assert_eq!((state.as_str(), id), ("live", Some(issued.as_uuid())));
    assert!(is_live(&fx, &live_grant(&fx, "th-1").await).await);
}

#[tokio::test]
async fn renewal_extends_a_live_grant_and_rotates_it_at_seven_days() {
    let fx = Fx::new().await;
    fx.start("long").await;
    let first = live_grant(&fx, "th-1").await;

    // Early: nothing to do.
    let summary = grants::renew(&fx.deps).await.unwrap();
    assert_eq!((summary.renewed, summary.rotated), (0, 0));

    // 8 hours in, 4 left: extended to 12 hours from now.
    fx.advance(8 * 3600);
    let summary = grants::renew(&fx.deps).await.unwrap();
    assert_eq!((summary.renewed, summary.rotated), (1, 0));
    let renewed = live_grant(&fx, "th-1").await;
    assert_eq!(renewed.id, first.id);
    assert_eq!(renewed.expires_at, plus(fx.now(), 12 * 3600));

    // Keep renewing until the 7-day cap; then the grant is rotated (revoke, issue).
    let mut rotated = false;
    for _ in 0..100 {
        fx.advance(2 * 3600);
        let summary = grants::renew(&fx.deps).await.unwrap();
        if summary.rotated == 1 {
            rotated = true;
            break;
        }
    }
    assert!(rotated, "a grant that reaches seven days is rotated");
    let next = live_grant(&fx, "th-1").await;
    assert_ne!(next.id, first.id);
    assert!(is_live(&fx, &next).await);
    assert!(!is_live(&fx, &first).await);
    assert_eq!(row(&fx, "TH-1").await.1, Some(next.id.as_uuid()));
}

#[tokio::test]
async fn renewal_gives_a_grant_from_before_the_upgrade_the_sources_it_lacks() {
    let fx = Fx::new().await;
    fx.start("old").await;
    let before = live_grant(&fx, "th-1").await;
    // A pre-upgrade grant: Notes switched off, and one extra scope that must survive.
    let kept: Vec<_> = before
        .scopes
        .iter()
        .filter(|s| !s.to_string().starts_with("notes:"))
        .cloned()
        .collect();
    let toolsets: Vec<String> = before
        .toolsets
        .iter()
        .filter(|t| !t.starts_with("notes"))
        .cloned()
        .collect();
    assert!(kept.len() < before.scopes.len() && toolsets.len() < before.toolsets.len());
    let cx = fx.system_cx();
    fx.deps
        .identity
        .agent_grants()
        .amend(
            &cx,
            before.id,
            wrapt_identity::AgentAmendment {
                scopes: kept,
                data_classes: before.data_classes.clone(),
                toolsets,
                policies: before.policies.clone(),
                expires_at: before.expires_at,
            },
        )
        .await
        .unwrap();
    grants::renew(&fx.deps).await.unwrap();
    let after = live_grant(&fx, "th-1").await;
    assert_eq!(after.id, before.id, "amended in place");
    assert_eq!(after.scopes, before.scopes, "the Notes scopes are back");
    assert_eq!(
        after.toolsets, before.toolsets,
        "the Notes toolsets are back"
    );
    // Nothing is ever removed: a second run changes nothing.
    grants::renew(&fx.deps).await.unwrap();
    assert_eq!(live_grant(&fx, "th-1").await.scopes, before.scopes);
}

#[tokio::test]
async fn renewal_gives_a_grant_from_before_boards_the_boards_scopes_and_toolsets() {
    let fx = Fx::new().await;
    fx.start("old").await;
    let before = live_grant(&fx, "th-1").await;
    for scope in ["boards:read", "boards:write"] {
        assert!(
            before.scopes.iter().any(|s| s.to_string() == scope),
            "{scope}"
        );
    }
    assert!(before.toolsets.contains(&"boards-write".to_owned()));
    // A grant issued before Boards existed has neither.
    let kept: Vec<_> = before
        .scopes
        .iter()
        .filter(|s| !s.to_string().starts_with("boards:"))
        .cloned()
        .collect();
    let toolsets: Vec<String> = before
        .toolsets
        .iter()
        .filter(|t| !t.starts_with("boards"))
        .cloned()
        .collect();
    assert!(kept.len() < before.scopes.len() && toolsets.len() < before.toolsets.len());
    fx.deps
        .identity
        .agent_grants()
        .amend(
            &fx.system_cx(),
            before.id,
            wrapt_identity::AgentAmendment {
                scopes: kept,
                data_classes: before.data_classes.clone(),
                toolsets,
                policies: before.policies.clone(),
                expires_at: before.expires_at,
            },
        )
        .await
        .unwrap();
    grants::renew(&fx.deps).await.unwrap();
    let after = live_grant(&fx, "th-1").await;
    assert_eq!(after.id, before.id, "amended in place");
    assert_eq!(after.scopes, before.scopes, "the Boards scopes are back");
    assert_eq!(
        after.toolsets, before.toolsets,
        "the Boards toolsets are back"
    );
}

#[tokio::test]
async fn renewal_raises_the_classification_before_it_amends_the_grant_and_never_restarts_the_driver()
 {
    let fx = Fx::new().await;
    fx.hold(1, DataClass::Revenue).await;
    let cx = fx.cx(with_classes(member(1), &[DataClass::Revenue]));
    fx.service
        .create(&cx, input(json!({"goal": "numbers"})))
        .await
        .unwrap();
    let before = live_grant(&fx, "th-1").await;
    assert_eq!(
        before
            .data_classes
            .iter()
            .map(|c| c.as_str())
            .collect::<Vec<_>>(),
        ["revenue"]
    );
    // The owner gains a class; the next renewal run raises the thread's classes first.
    fx.hold(1, DataClass::CrmPii).await;
    let summary = grants::renew(&fx.deps).await.unwrap();
    assert_eq!(summary.reclassified, 1);
    let classes: Vec<String> =
        sqlx::query_scalar("SELECT classes FROM threads.thread WHERE number = 1")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(classes, ["revenue", "crm.pii"]);
    let after = live_grant(&fx, "th-1").await;
    assert_eq!(after.id, before.id, "amended in place");
    let mut carried: Vec<&str> = after.data_classes.iter().map(|c| c.as_str()).collect();
    carried.sort_unstable();
    assert_eq!(carried, ["crm.pii", "revenue"]);
    assert_eq!(
        restart_commands(&fx).await,
        0,
        "tools do not change during a thread"
    );
    // A second run finds nothing to do; a class the owner loses stays in the grant (identity
    // intersects it with the owner's current classes per request).
    assert_eq!(grants::renew(&fx.deps).await.unwrap().reclassified, 0);
    fx.lose(1, DataClass::CrmPii).await;
    assert_eq!(grants::renew(&fx.deps).await.unwrap().reclassified, 0);
    assert_eq!(live_grant(&fx, "th-1").await.data_classes.len(), 2);
}

//! The egress directory and policy inputs of Threads (plan D12): which sandboxes are
//! listed and when, exactly what feeds `PolicyInputs`, and `policy_for_subject` for own subjects.

use std::net::IpAddr;

use serde_json::json;
use wrapt_core::principal::DataClass;
use wrapt_egress_api::internal::{Integrations, SandboxEgress};
use wrapt_egress_api::{EgressDirectory, GlobalLists, PolicyInputs, Scheme};
use wrapt_threads::egress::{self, ThreadsEgress};
use wrapt_threads::sandbox;
use wrapt_threads_api::internal::{RepoConfig, RepoConfigEntry};

use crate::support::{Fx, input, member, with_classes};

fn directory(fx: &Fx) -> ThreadsEgress {
    ThreadsEgress::new(fx.deps.clone())
}

async fn listed(fx: &Fx) -> Vec<SandboxEgress> {
    directory(fx).sandboxes(&fx.system_cx()).await.unwrap()
}

async fn put_machine(fx: &Fx, key: &str, state: &str, address: Option<&str>) {
    let sql = match address {
        Some(a) => format!(
            "UPDATE threads.sandbox SET state = '{state}', address = '{a}'::inet WHERE thread_id = $1"
        ),
        None => format!(
            "UPDATE threads.sandbox SET state = '{state}', address = NULL WHERE thread_id = $1"
        ),
    };
    fx.exec(&sql, key).await;
}

#[tokio::test]
async fn the_directory_lists_a_sandbox_from_booting_once_an_address_is_bound() {
    let fx = Fx::new().await;
    let t = fx.start("work").await;
    let key = t.summary.key.clone();
    // Admitted, but the control plane has not bound a machine yet.
    assert!(listed(&fx).await.is_empty());
    // Booting without an address: still nothing to match source addresses with.
    put_machine(&fx, &key, "booting", None).await;
    assert!(listed(&fx).await.is_empty());
    // Booting with an address: cloning and repo setup can reach the global allow-list.
    put_machine(&fx, &key, "booting", Some("10.1.2.3")).await;
    let all = listed(&fx).await;
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].sandbox, "th-1");
    assert_eq!(all[0].subject, "TH-1");
    assert_eq!(
        all[0].addresses,
        vec!["10.1.2.3".parse::<IpAddr>().unwrap()]
    );
    assert_eq!(all[0].integrations, Integrations::default());
    assert!(
        all[0].policy.connect("github.com", 443).is_allow(),
        "the global list is reachable before ready"
    );
    assert!(!all[0].policy.connect("evil.example", 443).is_allow());
    for state in ["ready", "resuming", "suspending"] {
        put_machine(&fx, &key, state, Some("10.1.2.3")).await;
        assert_eq!(listed(&fx).await.len(), 1, "{state}");
    }
    // Suspended, terminated, failed and not-yet-claimed sandboxes are not listed.
    for state in [
        "suspended_hot",
        "suspended_cold",
        "terminated",
        "failed",
        "pending",
        "claiming",
    ] {
        put_machine(&fx, &key, state, Some("10.1.2.3")).await;
        assert!(listed(&fx).await.is_empty(), "{state}");
    }
}

#[tokio::test]
async fn repo_config_egress_entries_feed_the_policy() {
    let fx = Fx::new().await;
    let project = fx.pproject("App", &[("acme/app", "main")]).await;
    let t = fx
        .service
        .create(
            &fx.cx(member(1)),
            input(json!({"goal": "work", "project": project})),
        )
        .await
        .unwrap();
    put_machine(&fx, &t.summary.key, "booting", Some("10.1.2.3")).await;
    assert!(
        !listed(&fx).await[0]
            .policy
            .connect("registry.example", 443)
            .is_allow()
    );
    sandbox::repo_config(
        &fx.deps,
        "th-1",
        &RepoConfig {
            generation: 1,
            repos: vec![RepoConfigEntry {
                repo: "acme/app".to_owned(),
                egress: vec!["registry.example".to_owned(), "*.cdn.example".to_owned()],
                harness_opt_in: Default::default(),
            }],
        },
    )
    .await
    .unwrap();
    let all = listed(&fx).await;
    assert!(all[0].policy.connect("registry.example", 443).is_allow());
    assert!(all[0].policy.connect("a.cdn.example", 443).is_allow());
    // An entry that is not a valid host pattern never widens the policy and never breaks the poll.
    sqlx::query("UPDATE threads.thread_repo SET egress_entries = ARRAY['*', 'ok.example']")
        .execute(fx.test.admin())
        .await
        .unwrap();
    let all = listed(&fx).await;
    assert!(all[0].policy.connect("ok.example", 443).is_allow());
    assert!(!all[0].policy.connect("anything.example", 443).is_allow());
}

#[test]
fn policy_inputs_are_the_repo_entries_and_an_open_web_no_class_closes() {
    let facts = egress::PolicyFacts {
        repo_entries: vec!["registry.example".into(), "not a host".into()],
        open_web: true,
    };
    let inputs: PolicyInputs = egress::policy_inputs(&facts);
    assert_eq!(
        inputs
            .repo_entries
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>(),
        ["registry.example"],
        "an entry that is not a host pattern is dropped"
    );
    // The VM is a regular dev machine: no driver hosts, no
    // exceptions feed the policy of the server-side internet tools.
    assert!(inputs.driver_entries.is_empty());
    assert!(inputs.exceptions.is_empty());
    // The thread machine has direct internet access (plan D4): no
    // restricted class closes the open web, whatever its owner holds.
    assert!(inputs.restricted.is_empty());
    assert!(inputs.open_web_requested);
    // The policy is computed by the shared function, never assembled by hand.
    let policy = wrapt_egress_api::EffectivePolicy::compute(&GlobalLists::builtin(), &inputs);
    assert!(!policy.restricted && policy.open_web && policy.search);
    assert!(policy.connect("registry.example", 443).is_allow());
    assert!(policy.connect("github.com", 443).is_allow(), "global list");
    assert!(!policy.connect("api.anthropic.com", 443).is_allow());
    assert!(
        policy
            .fetch("anything.example", Scheme::Https, 443)
            .is_allow()
    );
}

#[tokio::test]
async fn policy_for_subject_answers_for_own_threads_only() {
    let fx = Fx::new().await;
    fx.start("work").await;
    let d = directory(&fx);
    let cx = fx.system_cx();
    let policy = d.policy_for_subject(&cx, "TH-1").await.unwrap().unwrap();
    assert!(policy.connect("github.com", 443).is_allow(), "global list");
    assert!(!policy.connect("api.anthropic.com", 443).is_allow());
    assert!(!policy.restricted);
    // Not a thread, a thread that does not exist, and nonsense: not ours.
    assert!(d.policy_for_subject(&cx, "LR-1").await.unwrap().is_none());
    assert!(d.policy_for_subject(&cx, "TH-99").await.unwrap().is_none());
    assert!(d.policy_for_subject(&cx, "TH-x").await.unwrap().is_none());
    assert!(d.policy_for_subject(&cx, "").await.unwrap().is_none());
    assert!(policy.open_web && policy.search);
}

#[tokio::test]
async fn a_thread_owned_by_a_class_holder_still_has_the_open_web() {
    // Review B5: the restricted-class rule is gone from the thread directory (plan D4).
    let fx = Fx::new().await;
    fx.hold(1, DataClass::Revenue).await;
    fx.hold(1, DataClass::CrmPii).await;
    let both = fx.cx(with_classes(
        member(1),
        &[DataClass::Revenue, DataClass::CrmPii],
    ));
    let t = fx
        .service
        .create(&both, input(json!({"goal": "numbers"})))
        .await
        .unwrap();
    assert_eq!(t.classes, [DataClass::Revenue, DataClass::CrmPii]);
    let d = directory(&fx);
    let policy = d
        .policy_for_subject(&fx.system_cx(), "TH-1")
        .await
        .unwrap()
        .unwrap();
    assert!(!policy.restricted && policy.open_web && policy.search);
    assert!(
        policy
            .fetch("anything.example", Scheme::Https, 443)
            .is_allow()
    );
}

#[tokio::test]
async fn record_denials_accepts_and_ignores() {
    use wrapt_egress_api::internal::{Channel, EgressDenial};
    let fx = Fx::new().await;
    fx.start("work").await;
    let denial = |host: &str, reason: &str| EgressDenial {
        id: uuid::Uuid::now_v7().to_string(),
        sandbox: "th-1".into(),
        subject: "TH-1".into(),
        channel: Channel::Connect,
        host: host.into(),
        port: 443,
        reason: reason.into(),
        at: fx.now().as_jiff(),
    };
    // Even a forbidden-address denial neither contains the thread nor leaves a row or an event.
    directory(&fx)
        .record_denials(
            &fx.system_cx(),
            &[
                denial("10.0.0.5", "ip_literal"),
                denial("evil.example", "not_allowed"),
            ],
        )
        .await
        .unwrap();
    fx.drain_jobs().await;
    assert!(fx.events("threads.thread.contained").await.is_empty());
    let status: String = sqlx::query_scalar("SELECT status FROM threads.thread WHERE number = 1")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(status, "provisioning");
    let system_cards: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM threads.event WHERE payload->>'code' = 'egress.denied'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(system_cards, 0);
}

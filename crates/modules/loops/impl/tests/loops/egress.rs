//! Loops' egress directory (AG7 D11): the policy of a live worker-held run, narrowed per
//! operation to what its version declares, `None` for everything else, no sandbox entries and
//! denials recorded once.

use std::time::Duration;

use serde_json::json;
use wrapt_core::Ctx;
use wrapt_egress_api::internal::{Channel, EgressDenial};
use wrapt_egress_api::{Decision, DenyReason, EffectivePolicy, EgressDirectory, Scheme};
use wrapt_loops::LoopsEgress;

use super::support::Fx;
use super::support::fixture_body::Act;
use super::support::runs::{col, digest, run_now};

fn directory(f: &Fx) -> LoopsEgress {
    let d = LoopsEgress::new();
    d.bind(f.deps.db.clone(), f.clock.clone());
    d
}

fn cx(f: &Fx) -> Ctx {
    Ctx::system("test", f.clock.clone())
}

/// A run held open by a sleeping step; returns its subject (`L-1/run-1`).
async fn held(f: &Fx) -> String {
    let key = digest(f).await;
    f.script.then([Act::Sleep(Duration::from_secs(300))]);
    let run = run_now(f, &key).await;
    f.drain_now().await;
    assert_eq!(col(f, &key, run.number, "status").await, "running");
    format!("{key}/run-{}", run.number)
}

/// Rewrites the declared reads of the version every run of the fixture loops pins.
async fn declare(f: &Fx, reads: serde_json::Value) {
    sqlx::query("UPDATE loops.loop_version SET reads = $1")
        .bind(reads)
        .execute(f.test.admin())
        .await
        .unwrap();
}

fn reads(search: bool, fetch: bool) -> serde_json::Value {
    json!({"integrations": [], "internet": {"search": search, "fetch": fetch}})
}

async fn policy(d: &LoopsEgress, f: &Fx, subject: &str) -> Option<EffectivePolicy> {
    d.policy_for_subject(&cx(f), subject).await.unwrap()
}

#[tokio::test]
async fn a_live_run_gets_the_policy_its_version_declares() {
    let f = Fx::new().await;
    let d = directory(&f);
    let subject = held(&f).await;

    // Internet not declared: everything is denied.
    declare(&f, reads(false, false)).await;
    let p = policy(&d, &f, &subject).await.unwrap();
    assert_eq!(p, EffectivePolicy::deny_all());

    // Fetch and search: open web and search.
    declare(&f, reads(true, true)).await;
    let p = policy(&d, &f, &subject).await.unwrap();
    assert!(p.search().is_allow());
    assert!(
        p.fetch("anywhere.example.org", Scheme::Https, 443)
            .is_allow()
    );

    // Search only: every fetch is denied, even a documentation host; search works.
    declare(&f, reads(true, false)).await;
    let p = policy(&d, &f, &subject).await.unwrap();
    assert!(p.search().is_allow());
    for host in ["github.com", "docs.rs", "anywhere.example.org"] {
        assert_eq!(
            p.fetch(host, Scheme::Https, 443),
            Decision::Deny(DenyReason::NotAllowed),
            "{host}"
        );
    }

    // Fetch only: search is denied, fetch is open.
    declare(&f, reads(false, true)).await;
    let p = policy(&d, &f, &subject).await.unwrap();
    assert!(p.search().deny_reason().is_some());
    assert!(
        p.fetch("anywhere.example.org", Scheme::Https, 443)
            .is_allow()
    );

    // A version saved by an earlier release still carries `modules` and
    // `data_classes`; they are ignored: a loop with internet holds no class, so the open web
    // stays open (D9).
    declare(
        &f,
        json!({
            "modules": ["tasks"], "integrations": [],
            "internet": {"search": true, "fetch": true},
            "data_classes": ["crm.pii"]
        }),
    )
    .await;
    let p = policy(&d, &f, &subject).await.unwrap();
    assert!(!p.restricted);
    assert!(p.search().is_allow());
    assert!(
        p.fetch("anywhere.example.org", Scheme::Https, 443)
            .is_allow()
    );
}

#[tokio::test]
async fn other_subjects_and_finished_runs_get_none() {
    let f = Fx::new().await;
    let d = directory(&f);
    let subject = held(&f).await;
    declare(&f, reads(true, true)).await;
    assert!(policy(&d, &f, &subject).await.is_some());

    for other in [
        "TH-1",
        "L-1",
        "L-1/run-99",
        "L-99/run-1",
        "C-1",
        "L-1/run-x",
        "",
    ] {
        assert_eq!(policy(&d, &f, other).await, None, "{other}");
    }
    assert!(d.sandboxes(&cx(&f)).await.unwrap().is_empty());

    // Once the run has ended there is no policy.
    f.drain().await;
    let key = subject.split('/').next().unwrap();
    assert_eq!(
        col(
            &f,
            key,
            subject.rsplit('-').next().unwrap().parse().unwrap(),
            "status"
        )
        .await,
        "succeeded"
    );
    assert_eq!(policy(&d, &f, &subject).await, None);
}

#[tokio::test]
async fn an_unbound_directory_is_unavailable() {
    let f = Fx::new().await;
    let d = LoopsEgress::new();
    assert!(d.policy_for_subject(&cx(&f), "L-1/run-1").await.is_err());
    // A subject that is not a loop run needs no store.
    assert_eq!(d.policy_for_subject(&cx(&f), "TH-1").await.unwrap(), None);
    assert!(
        d.record_denials(&cx(&f), &[denial("d-1", "L-1/run-1")])
            .await
            .is_err()
    );
}

fn denial(id: &str, subject: &str) -> EgressDenial {
    EgressDenial {
        id: id.to_owned(),
        sandbox: "run".to_owned(),
        subject: subject.to_owned(),
        channel: Channel::Fetch,
        host: "blocked.example.org".to_owned(),
        port: 443,
        reason: "not_allowed".to_owned(),
        at: "2026-10-20T13:00:00Z".parse().unwrap(),
    }
}

async fn events(f: &Fx) -> Vec<(String, serde_json::Value)> {
    sqlx::query_as::<_, (String, serde_json::Value)>(
        "SELECT kind, payload FROM loops.run_event WHERE kind = 'egress.denied' ORDER BY seq",
    )
    .fetch_all(f.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn denials_are_recorded_once_per_id_on_the_run_log() {
    let f = Fx::new().await;
    let d = directory(&f);
    let subject = held(&f).await;

    let batch = [denial("d-1", &subject), denial("d-2", &subject)];
    d.record_denials(&cx(&f), &batch).await.unwrap();
    // At-least-once delivery: the same batch again, and one new denial.
    d.record_denials(&cx(&f), &[batch[0].clone(), denial("d-3", &subject)])
        .await
        .unwrap();
    let recorded = events(&f).await;
    let ids: Vec<&str> = recorded
        .iter()
        .map(|(_, p)| p["denial_id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["d-1", "d-2", "d-3"]);
    assert_eq!(recorded[0].1["host"], "blocked.example.org");
    assert_eq!(recorded[0].1["reason"], "not_allowed");

    // A thread's denial and an unknown run's are not ours: nothing is written, nothing fails.
    d.record_denials(
        &cx(&f),
        &[
            denial("d-4", "TH-1"),
            denial("d-5", "L-9/run-9"),
            denial("d-6", "L-1/run-99"),
        ],
    )
    .await
    .unwrap();
    assert_eq!(events(&f).await.len(), 3);

    // Two concurrent deliveries of one denial still make one event.
    let (c1, c2) = (cx(&f), cx(&f));
    let (b1, b2) = ([denial("d-7", &subject)], [denial("d-7", &subject)]);
    let (a, b) = tokio::join!(d.record_denials(&c1, &b1), d.record_denials(&c2, &b2));
    a.unwrap();
    b.unwrap();
    assert_eq!(events(&f).await.len(), 4);
}

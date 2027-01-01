//! OS4b-3 T3: `Thread.runner`, the capability facts of the profile the sandbox is pinned to.

use serde_json::json;
use wrapt_threads::runner::{NewProfile, create_profile};
use wrapt_threads_api::{AllowedFor, ThreadRunner};

use super::support::*;

fn profile(name: &str, kind: &str, capabilities: serde_json::Value) -> NewProfile {
    NewProfile {
        name: name.to_owned(),
        kind: kind.to_owned(),
        config: match kind {
            "host" => json!({"root": "/srv/wp-host"}),
            "docker" => json!({"socket": "/var/run/docker.sock"}),
            _ => json!({"namespace": name}),
        },
        secret_refs: json!({}),
        capabilities,
        backend_identity: Some(format!("{kind}:test/{name}")),
        allowed_for: AllowedFor::default(),
        enabled: true,
        by: None,
    }
}

async fn thread_on(fx: &Fx, runner: &str) -> wrapt_threads_api::Thread {
    let t = fx
        .service
        .create(
            &fx.cx(member(1)),
            input(json!({"goal": "badge", "runner": runner})),
        )
        .await
        .unwrap();
    fx.service
        .get(&fx.cx(member(1)), &t.summary.key)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_docker_profile_shows_its_capability_facts() {
    let fx = Fx::new().await;
    let caps = json!({"isolation": "container", "persistence": "volume", "snapshots": true,
        "docker_in_thread": "unprivileged", "egress": "proxy"});
    create_profile(&fx.deps, &profile("dock", "docker", caps))
        .await
        .unwrap();
    fx.live("dock").await;
    let r = thread_on(&fx, "dock").await.runner.unwrap();
    assert_eq!(
        r,
        ThreadRunner {
            name: "dock".into(),
            kind: "docker".into(),
            isolation: Some("container".into()),
            persistence: Some("volume".into()),
            snapshots: Some(true),
            docker_in_thread: Some("unprivileged".into()),
            egress: "proxy".into(),
            runs_as: None,
            state: Some(wrapt_threads_api::RunnerState::Online),
            last_seen: Some(fx.now()),
            starting_until: None,
            running: Some(1),
            max_running: None,
            console: None,
            agent_console: Some(true),
        }
    );
}

#[tokio::test]
async fn a_k8s_profile_without_an_egress_declaration_is_open() {
    let fx = Fx::new().await;
    let caps = json!({"isolation": "container", "persistence": "volume", "snapshots": false});
    create_profile(&fx.deps, &profile("kube", "k8s", caps))
        .await
        .unwrap();
    fx.live("kube").await;
    let r = thread_on(&fx, "kube").await.runner.unwrap();
    assert_eq!(r.kind, "k8s");
    assert_eq!(r.egress, "open");
    assert_eq!(r.snapshots, Some(false));
    assert_eq!(r.runs_as, None);
}

async fn host_thread(agent_user: Option<&str>) -> (Fx, wrapt_threads_api::Thread) {
    let fx = Fx::new().await;
    sqlx::query(
        "UPDATE identity.\"user\" SET status = 'suspended' WHERE id <> $1 AND NOT is_system",
    )
    .bind(user(1).as_uuid())
    .execute(fx.test.admin())
    .await
    .unwrap();
    let mut deps = fx.deps.clone();
    deps.host_runner_enabled = true;
    deps.host_agent_user = agent_user.map(str::to_owned);
    let caps =
        json!({"docker_in_thread": "none", "isolation": "process", "persistence": "directory"});
    create_profile(&deps, &profile("hostp", "host", caps))
        .await
        .unwrap();
    fx.live("hostp").await;
    let service = wrapt_threads::service(deps);
    let t = service
        .create(
            &fx.cx(member(1)),
            input(json!({"goal": "on host", "runner": "hostp"})),
        )
        .await
        .unwrap();
    let t = service
        .get(&fx.cx(member(1)), &t.summary.key)
        .await
        .unwrap();
    (fx, t)
}

#[tokio::test]
async fn a_host_profile_runs_as_the_server_user_without_an_agent_user() {
    let (_fx, t) = host_thread(None).await;
    let r = t.runner.unwrap();
    assert_eq!(r.kind, "host");
    assert_eq!(r.isolation.as_deref(), Some("process"));
    assert_eq!(r.persistence.as_deref(), Some("directory"));
    assert_eq!(r.docker_in_thread.as_deref(), Some("none"));
    assert_eq!(r.runs_as.as_deref(), Some("server-user"));
}

#[tokio::test]
async fn a_host_profile_runs_as_the_agent_user_when_one_is_configured() {
    let (_fx, t) = host_thread(Some("wp-agent")).await;
    assert_eq!(t.runner.unwrap().runs_as.as_deref(), Some("wp-agent"));
}

#[tokio::test]
async fn there_is_no_runner_before_a_sandbox_exists() {
    let fx = Fx::new().await;
    let t = thread_on(&fx, "default").await;
    assert!(t.runner.is_some());
    sqlx::query("DELETE FROM threads.sandbox")
        .execute(fx.test.admin())
        .await
        .unwrap();
    let t = fx
        .service
        .get(&fx.cx(member(1)), &t.summary.key)
        .await
        .unwrap();
    assert!(t.runner.is_none());
    let json = serde_json::to_value(&t).unwrap();
    assert!(json.get("runner").is_none());
}

#[tokio::test]
async fn an_unannounced_profile_gives_name_and_kind_only() {
    let fx = Fx::new().await;
    sqlx::query("UPDATE threads.runner_profile SET kind = 'unannounced', capabilities = '{}'")
        .execute(fx.test.admin())
        .await
        .unwrap();
    let t = thread_on(&fx, "default").await;
    let r = t.runner.unwrap();
    assert_eq!(r.name, "default");
    assert_eq!(r.kind, "unannounced");
    assert_eq!(r.isolation, None);
    assert_eq!(r.persistence, None);
    assert_eq!(r.snapshots, None);
    assert_eq!(r.docker_in_thread, None);
    assert_eq!(r.runs_as, None);
}

#[tokio::test]
async fn the_json_carries_no_config_or_secret_reference() {
    let fx = Fx::new().await;
    let mut p = profile(
        "dock",
        "docker",
        json!({"isolation": "container", "docker_in_thread": "unprivileged"}),
    );
    p.config = json!({"socket": "/run/leaky-socket.sock"});
    create_profile(&fx.deps, &p).await.unwrap();
    fx.live("dock").await;
    sqlx::query("UPDATE threads.runner_profile SET secret_refs = $1 WHERE name = 'dock'")
        .bind(json!({"host": "env:LEAKY_DOCKER_HOST"}))
        .execute(fx.test.admin())
        .await
        .unwrap();
    let t = thread_on(&fx, "dock").await;
    let runner = serde_json::to_value(t.runner.unwrap()).unwrap();
    let text = runner.to_string();
    for banned in ["config", "secret", "leaky", "LEAKY"] {
        assert!(!text.contains(banned), "{banned} in {text}");
    }
    assert!(runner.get("snapshots").is_none());
}

#[tokio::test]
async fn a_member_who_may_read_the_thread_may_read_the_runner() {
    let fx = Fx::new().await;
    let t = thread_on(&fx, "default").await;
    let seen = fx
        .service
        .get(&fx.cx(member(2)), &t.summary.key)
        .await
        .unwrap();
    assert!(seen.runner.is_some());
}

/// LC1: the managed local runner shows what its control plane announced (`tunnel` once a
/// gateway runs beside it, `none` otherwise), like every other host profile.
#[tokio::test]
async fn the_managed_local_runner_and_another_host_profile_show_what_they_announce() {
    let fx = Fx::new().await;
    let account = uuid::Uuid::from_u128(0x0192_0000_0000_7000_8000_0000_0000_0a01);
    fx.set(
        "threads.local_runner",
        json!({
            "enabled": true,
            "profile": "managed-local",
            "service_account_id": account,
            "acknowledged_by": user(1).as_uuid(),
            "acknowledged_at": "2026-11-30T10:00:00Z",
        }),
    )
    .await;
    let caps = json!({"isolation": "process", "persistence": "directory",
        "docker_in_thread": "none", "console": "tunnel"});
    create_profile(&fx.deps, &profile("managed-local", "host", caps.clone()))
        .await
        .unwrap();
    // A thread whose sandbox is pinned to the managed profile (the pick itself is covered
    // elsewhere; this reads what the thread shows).
    let t = fx.start("on the managed runner").await;
    sqlx::query("UPDATE threads.sandbox SET runner = 'managed-local' WHERE thread_id = $1")
        .bind(t.summary.id.as_uuid())
        .execute(fx.test.admin())
        .await
        .unwrap();
    let t = fx
        .service
        .get(&fx.cx(member(1)), &t.summary.key)
        .await
        .unwrap();
    let r = t.runner.unwrap();
    assert_eq!(r.kind, "host");
    assert_eq!(r.console.as_deref(), Some("tunnel"));
    // A control plane without a gateway announces `none`, and that is what shows.
    sqlx::query(
        "UPDATE threads.runner_profile SET capabilities = capabilities || '{\"console\":\"none\"}' \
         WHERE name = 'managed-local'",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
    let r = fx
        .service
        .get(&fx.cx(member(1)), &t.summary.key)
        .await
        .unwrap()
        .runner
        .unwrap();
    assert_eq!(r.console.as_deref(), Some("none"));
    // Another host profile (the configured host runner) still says what it announced.
    let mut deps = fx.deps.clone();
    deps.host_runner_enabled = true;
    create_profile(&deps, &profile("lab", "host", caps))
        .await
        .unwrap();
    sqlx::query("UPDATE threads.sandbox SET runner = 'lab' WHERE thread_id = $1")
        .bind(t.summary.id.as_uuid())
        .execute(fx.test.admin())
        .await
        .unwrap();
    let t = fx
        .service
        .get(&fx.cx(member(1)), &t.summary.key)
        .await
        .unwrap();
    assert_eq!(t.runner.unwrap().console.as_deref(), Some("tunnel"));
}

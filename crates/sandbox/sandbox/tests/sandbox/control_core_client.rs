#![allow(clippy::unwrap_used, clippy::expect_used, clippy::disallowed_methods)]
use crate::fake_core;
use crate::fixtures;
use secrecy::SecretString;
use wrapt_sandbox::control::core_client::{CoreClient, CoreError};
use wrapt_threads_api::{CommandOutcome, SandboxState, internal::*};

#[tokio::test]
async fn typed_routes_queries_fencing_and_idempotency() {
    let f = fake_core::FakeCore::start(fixtures::command()).await;
    let client = CoreClient::new(&f.url, SecretString::from("fictional-core-token")).unwrap();
    let commands = client
        .commands(Some("cursor/example"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(commands.commands.len(), 1);
    assert_eq!(client.sandbox("th-12").await.unwrap().generation, 1);
    assert_eq!(client.binding("th-12").await.unwrap().generation, 1);
    let r = StateReport {
        epoch: None,
        runner_user: None,
        generation: 1,
        transition: Transition::Claim,
        attempt: 1,
        state: SandboxState::Claiming,
        machine: None,
        workspace_ref: None,
        snapshot_ref: None,
        dirty: None,
        error: None,
        unsupported: None,
    };
    client.report_state("th-12", &r).await.unwrap();
    client.report_state("th-12", &r).await.unwrap();
    let steps = StepReport {
        epoch: None,
        generation: 1,
        steps: vec![],
    };
    client.report_steps("th-12", &steps).await.unwrap();
    client.report_steps("th-12", &steps).await.unwrap();
    client
        .repo_config(
            "th-12",
            &RepoConfig {
                generation: 1,
                repos: vec![],
            },
        )
        .await
        .unwrap();
    client.driver_commands("th-12", 1, 7).await.unwrap();
    client
        .ack_driver_command(
            "th-12",
            7,
            &DriverCommandAck {
                generation: 1,
                outcome: CommandOutcome::Ok,
                detail: None,
            },
        )
        .await
        .unwrap();
    client
        .events(
            "th-12",
            &EventBatch {
                epoch: None,
                generation: 1,
                events: vec![],
            },
        )
        .await
        .unwrap();
    let limit = LimitReport {
        generation: 1,
        lease_fence: 4,
        signal: LimitSignal::LimitHit,
        resets_at: None,
        five_hour_pct: None,
        weekly_pct: None,
    };
    assert_eq!(
        client.limits("th-12", &limit).await.unwrap_err(),
        CoreError::LeaseMoved
    );
    let mut stale = r;
    stale.generation = 2;
    assert_eq!(
        client.report_state("th-12", &stale).await.unwrap_err(),
        CoreError::StaleGeneration
    );
    assert_eq!(
        client.sandbox("th-99").await.unwrap_err(),
        CoreError::NotFound
    );
    assert_eq!(
        client
            .seat(
                "th-12",
                &SeatQuery {
                    generation: 1,
                    fence: 0
                }
            )
            .await
            .unwrap()
            .fence,
        0
    );
    assert_eq!(
        client.credentials("th-12", 1).await.unwrap().agent.grant_id,
        "fictional-grant"
    );
    let credential = uuid::Uuid::nil().to_string();
    assert!(
        client
            .write_back(
                &credential,
                &WriteBack {
                    sandbox: "th-12".into(),
                    generation: 1,
                    fence: 0,
                    content: SeatSecret::new("fictional-refreshed"),
                    login_revision: None,
                },
                "wb-fictional-id"
            )
            .await
            .unwrap()
            .stored
    );
    assert_eq!(
        client.ssh_ca().await.unwrap().as_deref(),
        Some("ssh-ed25519 fictional-ca")
    );
    for code in [
        axum::http::StatusCode::FORBIDDEN,
        axum::http::StatusCode::SERVICE_UNAVAILABLE,
    ] {
        f.data.lock().unwrap().ssh_status = Some(code);
        assert!(client.ssh_ca().await.unwrap().is_none());
    }
    let rows = f.records();
    let commands = &rows[0];
    assert!(commands.query.contains("wait=20s"));
    assert!(commands.query.contains("after=cursor%2Fexample"));
    assert_eq!(
        rows.iter()
            .find(|r| r.path.ends_with("/state"))
            .unwrap()
            .key
            .as_deref(),
        Some("th-12-g1-claim-a1-claiming")
    );
    let steps = rows
        .iter()
        .filter(|r| r.path.ends_with("/steps"))
        .collect::<Vec<_>>();
    assert_eq!(steps[0].key, steps[1].key);
    assert!(
        rows.iter()
            .filter(|r| r.method == axum::http::Method::POST)
            .all(|r| r.key.is_some())
    );
}

#[tokio::test]
async fn token_and_untrusted_error_bodies_never_reach_debug_or_logs() {
    use std::{
        io::{self, Write},
        sync::{Arc, Mutex},
    };
    #[derive(Clone)]
    struct Capture(Arc<Mutex<Vec<u8>>>);
    impl Write for Capture {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let capture = Capture(Arc::default());
    let sink = capture.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_max_level(tracing::Level::TRACE)
        .with_writer(move || sink.clone())
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    let f = fake_core::FakeCore::start(fixtures::command()).await;
    let client =
        CoreClient::new(&f.url, SecretString::from("fictional-super-secret-token")).unwrap();
    assert!(!format!("{client:?}").contains("fictional-super-secret-token"));
    client.binding("th-12").await.unwrap();
    f.fail("/binding", InternalErrorCode::ScrubPending);
    assert_eq!(
        client.binding("th-12").await.unwrap_err(),
        CoreError::ScrubPending
    );
    let logs = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
    assert!(!logs.contains("fictional-super-secret-token"));
}

#[tokio::test]
async fn completed_json_posts_have_a_typed_replay_error_only_for_success_statuses() {
    let f = fake_core::FakeCore::start(fixtures::command()).await;
    let client = CoreClient::new(&f.url, SecretString::from("fictional-core-token")).unwrap();
    for status in [200, 204, 299, 400] {
        f.respond(
            axum::http::Method::POST,
            "/steps",
            409,
            serde_json::json!({"code":"conflict","completed_status":status}),
        );
        let error = client
            .report_steps(
                "th-12",
                &StepReport {
                    epoch: None,
                    generation: 1,
                    steps: vec![],
                },
            )
            .await
            .unwrap_err();
        if status < 300 {
            assert_eq!(
                error,
                CoreError::Replayed {
                    completed_status: status
                }
            );
        } else {
            assert_eq!(error, CoreError::Http(409));
        }
    }
}

#[tokio::test]
async fn event_keys_cover_the_complete_immutable_request_body() {
    let f = fake_core::FakeCore::start(fixtures::command()).await;
    let client = CoreClient::new(&f.url, SecretString::from("fictional-core-token")).unwrap();
    let original: EventBatch = serde_json::from_value(serde_json::json!({
        "generation":1,
        "events":[{"event_id":uuid::Uuid::from_u128(1),"at":"2026-10-26T09:00:00Z","origin":"chat","kind":"message.agent","data":{"text":"fictional-original"}}]
    })).unwrap();
    client.events("th-12", &original).await.unwrap();
    client.events("th-12", &original).await.unwrap();
    let mut changed = original.clone();
    changed.events[0].data = serde_json::json!({"text":"fictional-changed"});
    let changed_result = client.events("th-12", &changed).await;
    let posts = f.records();
    assert_eq!(
        posts[0].key, posts[1].key,
        "identical retries must keep their key"
    );
    assert_ne!(
        posts[0].key, posts[2].key,
        "event contents must participate in the idempotency key"
    );
    changed_result.unwrap();
    changed.generation += 1;
    client.events("th-12", &changed).await.unwrap();
    let posts = f.records();
    assert_ne!(
        posts[2].key, posts[3].key,
        "generation must participate in the idempotency key"
    );
}

/// The core scopes `Idempotency-Key` by principal, and every sandbox reports as the control plane's
/// one service account: identical reports from two sandboxes must not share a key.
#[tokio::test]
async fn identical_reports_from_two_sandboxes_use_different_keys() {
    let f = fake_core::FakeCore::start(fixtures::command()).await;
    let mut other = fixtures::command();
    other.sandbox = "th-13".into();
    other.thread = "TH-13".into();
    f.set(other);
    let client = CoreClient::new(&f.url, SecretString::from("fictional-core-token")).unwrap();
    let steps = StepReport {
        epoch: None,
        generation: 1,
        steps: vec![],
    };
    let config = RepoConfig {
        generation: 1,
        repos: vec![],
    };
    for sandbox in ["th-12", "th-13"] {
        client.report_steps(sandbox, &steps).await.unwrap();
        client.repo_config(sandbox, &config).await.unwrap();
    }
    let keys: std::collections::BTreeSet<_> =
        f.records().into_iter().filter_map(|r| r.key).collect();
    assert_eq!(keys.len(), 4);
}

#[test]
fn body_keys_fit_the_core_idempotency_key_rule() {
    // The core accepts 1 to 64 visible ASCII characters (wrapt-http); a longer key is a 400
    // before the handler runs, which stalled every machine after boot (2026-10-26).
    let body =
        serde_json::json!({"generation": 1, "steps": [{"key": "start_vm", "state": "done"}]});
    for prefix in ["steps", "repo", "ev", "limit"] {
        let key =
            wrapt_sandbox::control::core_client::body_key(prefix, "/sandbox/th-12/steps", &body)
                .unwrap();
        assert!(
            (1..=64).contains(&key.len()),
            "{prefix}: {} characters",
            key.len()
        );
        assert!(
            key.bytes().all(|b| (0x21..=0x7e).contains(&b)),
            "{prefix}: not visible ASCII"
        );
        assert!(key.starts_with(&format!("{prefix}-")));
        assert_eq!(
            key,
            wrapt_sandbox::control::core_client::body_key(prefix, "/sandbox/th-12/steps", &body)
                .unwrap()
        );
        assert_ne!(
            key,
            wrapt_sandbox::control::core_client::body_key(prefix, "/sandbox/th-13/steps", &body)
                .unwrap(),
            "the route is part of the key"
        );
        let other = serde_json::json!({"generation": 2});
        assert_ne!(
            key,
            wrapt_sandbox::control::core_client::body_key(prefix, "/sandbox/th-12/steps", &other)
                .unwrap()
        );
    }
}

/// OS4b PR review M2: a replacement controller repeats a report (same sandbox, generation,
/// transition, attempt, state) under a new epoch; that is a new request, not a reused key. Within
/// one epoch the key stays stable, so a retry is still a replay.
#[tokio::test]
async fn a_state_report_key_includes_the_epoch() {
    let f = fake_core::FakeCore::start(fixtures::command()).await;
    let client = CoreClient::new(&f.url, SecretString::from("fictional-core-token")).unwrap();
    let report = |epoch| StateReport {
        epoch: Some(epoch),
        runner_user: None,
        generation: 1,
        transition: Transition::Claim,
        attempt: 1,
        state: SandboxState::Claiming,
        machine: None,
        workspace_ref: None,
        snapshot_ref: None,
        dirty: None,
        error: None,
        unsupported: None,
    };
    client.report_state("th-12", &report(1)).await.unwrap();
    client.report_state("th-12", &report(1)).await.unwrap();
    client.report_state("th-12", &report(2)).await.unwrap();
    let keys: Vec<_> = f
        .records()
        .iter()
        .filter(|r| r.path.ends_with("/state"))
        .map(|r| r.key.clone().unwrap())
        .collect();
    assert_eq!(keys[0], keys[1]);
    assert_ne!(keys[1], keys[2]);
}

fn secret_view(name: &str, refs: serde_json::Value) -> RunnerProfileView {
    RunnerProfileView {
        name: name.into(),
        kind: "host".into(),
        config: serde_json::json!({}),
        secret_refs: refs,
        capabilities: serde_json::json!({}),
        backend_identity: None,
        enabled: true,
        implicit: false,
        cross_thread: "shared".into(),
        acknowledgement_missing: false,
        epoch: None,
        version: 1,
    }
}

#[tokio::test]
async fn a_runner_secret_is_fetched_by_owner_and_errors_and_debug_carry_no_value() {
    use secrecy::ExposeSecret;
    let marker = "fictional-marker-secret-9f3a";
    let f = fake_core::FakeCore::start(fixtures::command()).await;
    {
        let mut d = f.data.lock().unwrap();
        d.profiles.insert(
            "lima".into(),
            secret_view("lima", serde_json::json!({"repo_token": "store:gh"})),
        );
        d.secrets.insert("lima/gh".into(), marker.into());
        d.held.insert("lima".into(), "cp-other".into());
    }
    let client = CoreClient::new(&f.url, SecretString::from("fictional-core-token")).unwrap();
    // Another live owner holds the profile: a typed error, nothing in it.
    let err = client
        .runner_secret("lima", "gh", Some("cp-mine"))
        .await
        .unwrap_err();
    assert_eq!(err, CoreError::RunnerOwned);
    // The same owner (a restart) and an unfenced read of a free profile are served.
    f.data.lock().unwrap().held.clear();
    let value = client
        .runner_secret("lima", "gh", Some("cp-mine"))
        .await
        .unwrap();
    assert_eq!(value.expose_secret(), marker);
    assert!(!format!("{value:?}").contains(marker));
    // The route takes the owner as a query and never a lease: no poll was made.
    let rows = f.records();
    let secret_rows: Vec<_> = rows
        .iter()
        .filter(|r| r.path.contains("/secrets/"))
        .collect();
    assert_eq!(secret_rows.len(), 2);
    assert!(secret_rows[0].query.contains("owner=cp-mine"));
    assert!(secret_rows[0].path.ends_with("/runners/lima/secrets/gh"));
    assert!(rows.iter().all(|r| !r.path.ends_with("/commands")));
    // An unreferenced name is 404; a refused account is 403 (status only).
    assert_eq!(
        client
            .runner_secret("lima", "other", None)
            .await
            .unwrap_err(),
        CoreError::NotFound
    );
    f.respond(
        axum::http::Method::GET,
        "/secrets/gh",
        403,
        serde_json::json!({"code": "forbidden", "detail": marker}),
    );
    let err = client.runner_secret("lima", "gh", None).await.unwrap_err();
    assert_eq!(err, CoreError::Http(403));
    for text in [format!("{err}"), format!("{err:?}"), format!("{client:?}")] {
        assert!(!text.contains(marker));
    }
}

/// OV4c D9: a `409 conflict` with a 2xx `completed_status` on the tunnel-identity
/// route means the response was lost after the core issued an identity: ask again with a **new**
/// `Idempotency-Key`, never take it for success.
#[tokio::test]
async fn a_lost_tunnel_identity_is_asked_again_with_a_new_key() {
    let f = fake_core::FakeCore::start(fixtures::command()).await;
    let ca = std::sync::Arc::new(
        wrapt_tunnel_api::TunnelCa::generate("2026-10-26T12:00:00Z".parse().unwrap()).unwrap(),
    );
    {
        let mut d = f.data.lock().unwrap();
        d.tunnel_ca = Some(ca.clone());
        d.tunnel_replays = 1;
    }
    let client = CoreClient::new(&f.url, SecretString::from("fictional-core-token")).unwrap();
    let identity = client.tunnel_identity("th-12", "machine-9").await.unwrap();
    assert_eq!(identity.ca_pem, ca.cert_pem());
    assert!(identity.key_pem.contains("PRIVATE KEY"));
    let calls = f
        .records()
        .into_iter()
        .filter(|r| r.path == paths::full(paths::TUNNEL_IDENTITIES))
        .collect::<Vec<_>>();
    assert_eq!(calls.len(), 2, "the lost answer was asked again");
    let keys = calls
        .iter()
        .map(|r| r.key.clone().expect("every attempt carries a key"))
        .collect::<Vec<_>>();
    assert_ne!(keys[0], keys[1], "a new key for the second attempt");
    // A second request for the same sandbox and machine uses yet another key.
    client.tunnel_identity("th-12", "machine-9").await.unwrap();
    let all = f
        .records()
        .into_iter()
        .filter(|r| r.path == paths::full(paths::TUNNEL_IDENTITIES))
        .map(|r| r.key.unwrap())
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(all.len(), 3);
}

/// The replays are bounded: a core that keeps answering `409` is an error, not a loop.
#[tokio::test]
async fn tunnel_identity_replays_are_bounded_and_an_unavailable_core_is_its_own_error() {
    let f = fake_core::FakeCore::start(fixtures::command()).await;
    f.data.lock().unwrap().tunnel_replays = 100;
    let client = CoreClient::new(&f.url, SecretString::from("fictional-core-token")).unwrap();
    assert_eq!(
        client
            .tunnel_identity("th-12", "machine-9")
            .await
            .unwrap_err(),
        CoreError::Replayed {
            completed_status: 200
        }
    );
    let tries = f
        .records()
        .into_iter()
        .filter(|r| r.path == paths::full(paths::TUNNEL_IDENTITIES))
        .count();
    assert!((2..=5).contains(&tries), "{tries}");

    let f = fake_core::FakeCore::start(fixtures::command()).await;
    let client = CoreClient::new(&f.url, SecretString::from("fictional-core-token")).unwrap();
    assert_eq!(
        client
            .tunnel_identity("th-12", "machine-9")
            .await
            .unwrap_err(),
        CoreError::TunnelUnavailable
    );
}

/// A client whose machine key signs with a clock `ahead_secs` seconds ahead of the real time.
fn skewed_client(url: &str, ahead_secs: u64) -> CoreClient {
    let key = std::sync::Arc::new(wrapt_runner_pairing::MachineKey::generate().unwrap());
    let clock: wrapt_runner_pairing::server::Clock = std::sync::Arc::new(move || {
        std::time::SystemTime::now() + std::time::Duration::from_secs(ahead_secs)
    });
    CoreClient::new(url, SecretString::from("fictional-core-token"))
        .unwrap()
        .with_machine_key(key)
        .with_clock(clock)
}

/// A one-shot HTTP server whose answer carries no `Date` header.
async fn answer_without_date(body: &'static str) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut buf = vec![0_u8; 8192];
        let _ = socket.read(&mut buf).await;
        let response = format!(
            "HTTP/1.1 401 Unauthorized\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
        socket.write_all(response.as_bytes()).await.unwrap();
        let _ = socket.shutdown().await;
    });
    url
}

#[tokio::test]
async fn a_refused_proof_is_a_typed_error_that_says_how_far_off_the_clock_is() {
    let f = fake_core::FakeCore::start(fixtures::command()).await;
    let proof_refused = serde_json::json!({"code": "runner_proof_invalid"});

    // The machine's clock is 400 s ahead: Wrapt's `Date` is 400 s behind the clock that signed.
    let client = skewed_client(&f.url, 400);
    f.respond(
        axum::http::Method::GET,
        "/runners/p1",
        401,
        proof_refused.clone(),
    );
    let error = client.runner("p1").await.unwrap_err();
    let CoreError::ProofRefused {
        clock_offset_secs: Some(offset),
    } = error
    else {
        panic!("{error:?}");
    };
    assert!((-402..=-398).contains(&offset), "{offset}");
    let message = error.to_string();
    assert!(
        message.contains("ahead") && message.contains("7 minutes") && message.contains("5 minutes"),
        "{message}"
    );
    assert!(!message.contains("HTTP"), "{message}");
    assert!(error.retryable());

    // Inside the window (90 s behind): refused all the same, with the general message.
    let client = skewed_client(&f.url, 0);
    let behind = {
        let key = std::sync::Arc::new(wrapt_runner_pairing::MachineKey::generate().unwrap());
        let clock: wrapt_runner_pairing::server::Clock = std::sync::Arc::new(|| {
            std::time::SystemTime::now() - std::time::Duration::from_secs(90)
        });
        client.clone().with_machine_key(key).with_clock(clock)
    };
    f.respond(
        axum::http::Method::GET,
        "/runners/p1",
        401,
        proof_refused.clone(),
    );
    let error = behind.runner("p1").await.unwrap_err();
    let CoreError::ProofRefused {
        clock_offset_secs: Some(offset),
    } = error
    else {
        panic!("{error:?}");
    };
    assert!((88..=92).contains(&offset), "{offset}");
    let message = error.to_string();
    assert!(
        message.contains("check that this machine's clock") && !message.contains("behind"),
        "{message}"
    );

    // No `Date`: no offset, and the message asks to check the clock.
    let url = answer_without_date(r#"{"code":"runner_proof_invalid"}"#).await;
    let error = skewed_client(&url, 0).runner("p1").await.unwrap_err();
    assert_eq!(
        error,
        CoreError::ProofRefused {
            clock_offset_secs: None
        }
    );
    assert!(
        error
            .to_string()
            .contains("check that this machine's clock")
    );
    assert!(error.retryable());

    // A bare 401, or another code, stays an HTTP error and is not retryable.
    for body in [
        serde_json::json!({"code": "unauthorized"}),
        serde_json::json!({}),
    ] {
        f.respond(axum::http::Method::GET, "/runners/p1", 401, body);
        assert_eq!(
            skewed_client(&f.url, 0).runner("p1").await.unwrap_err(),
            CoreError::Http(401)
        );
    }
    assert!(!CoreError::Http(401).retryable());
}

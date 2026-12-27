//! `store:` runner secrets at controller startup (OS4b-4 task 3): the controller fetches the
//! profile, prefetches its `store:` secrets with its own owner id, builds the provider, and only
//! then announces and polls. The secret route never needs the lease.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::fake_core;
use crate::fixtures;

use secrecy::{ExposeSecret, SecretString};
use serde_json::json;
use wrapt_sandbox::{
    cli::{CliError, Command, build_served_profiles, build_served_profiles_with},
    control::core_client::{CoreClient, CoreError},
    runner::{RunnerError, SecretResolver},
    testing::fake_docker::FakeDocker,
};
use wrapt_threads_api::internal::RunnerProfileView;

const MARKER: &str = "fictional-store-marker-61b7";

fn host_view(refs: serde_json::Value) -> RunnerProfileView {
    RunnerProfileView {
        name: "lima".into(),
        kind: "host".into(),
        config: json!({}),
        secret_refs: refs,
        capabilities: json!({}),
        backend_identity: None,
        enabled: true,
        implicit: false,
        cross_thread: "shared".into(),
        acknowledgement_missing: false,
        epoch: None,
        version: 1,
    }
}

fn control(f: &fake_core::FakeCore) -> Command {
    let dir = std::env::temp_dir().join(format!("wrapt-store-token-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("t"), "fictional-core-token").unwrap();
    Command::try_parse_from([
        "wrapt-sandbox",
        "control",
        "--runner",
        "lima",
        "--core-url",
        &f.url,
        "--core-token-file",
        &dir.join("t").to_string_lossy(),
    ])
    .unwrap()
}

async fn core() -> (fake_core::FakeCore, CoreClient) {
    let f = fake_core::FakeCore::start(fixtures::command()).await;
    {
        let mut d = f.data.lock().unwrap();
        d.profiles
            .insert("lima".into(), host_view(json!({"repo_token": "store:gh"})));
        d.secrets.insert("lima/gh".into(), MARKER.into());
    }
    let client = CoreClient::new(&f.url, SecretString::from("fictional-core-token")).unwrap();
    (f, client)
}

async fn build(
    f: &fake_core::FakeCore,
    client: &CoreClient,
    owner: &str,
) -> Result<wrapt_sandbox::runner::Registry, CliError> {
    build_served_profiles(
        &control(f),
        client,
        &SecretResolver::new(None),
        owner,
        |_host| async { Ok(FakeDocker::default()) },
    )
    .await
    .map(|(registry, _time)| registry)
}

#[tokio::test]
async fn secrets_are_prefetched_with_the_owner_before_any_lease_is_taken() {
    // A fresh controller: the lease is free.
    let (f, client) = core().await;
    let registry = build(&f, &client, "cp-fresh").await.unwrap();
    assert!(registry.get("lima").is_some());
    let rows = f.records();
    let at = |needle: &str| rows.iter().position(|r| r.path.contains(needle));
    let profile = rows
        .iter()
        .position(|r| r.path.ends_with("/runners/lima"))
        .unwrap();
    let secret = at("/secrets/gh").unwrap();
    assert!(
        profile < secret,
        "the profile is fetched before its secrets"
    );
    assert!(rows[secret].query.contains("owner=cp-fresh"));
    // Nothing took a lease: no poll and no announce happened while building.
    assert!(rows.iter().all(|r| !r.path.ends_with("/commands")));
    assert!(rows.iter().all(|r| !r.path.contains(":announce")));
    assert!(f.data.lock().unwrap().leases.is_empty());

    // A restarted controller reuses its owner id while its old lease is still live.
    let (f, client) = core().await;
    {
        let mut d = f.data.lock().unwrap();
        d.held.insert("lima".into(), "cp-same".into());
        d.leases.insert("lima".into(), ("cp-same".into(), 3));
    }
    build(&f, &client, "cp-same").await.unwrap();
    assert_eq!(f.data.lock().unwrap().leases["lima"], ("cp-same".into(), 3));
}

#[tokio::test]
async fn another_live_owner_gives_a_typed_error_with_no_secret_in_it() {
    let (f, client) = core().await;
    f.data
        .lock()
        .unwrap()
        .held
        .insert("lima".into(), "cp-other".into());
    // The wait is stopped at once (the process is being stopped); otherwise it would go on.
    let error = build_served_profiles_with(
        &control(&f),
        &client,
        &SecretResolver::new(None),
        "cp-mine",
        |_host| async { Ok(FakeDocker::default()) },
        |_| async { false },
    )
    .await
    .err()
    .unwrap();
    assert!(
        matches!(
            &error,
            CliError::Runner(RunnerError::SecretFetch {
                profile,
                reference,
                cause: CoreError::RunnerOwned,
            }) if profile == "lima" && reference == "store:gh"
        ),
        "{error:?}"
    );
    for text in [error.to_string(), format!("{error:?}")] {
        assert!(!text.contains(MARKER));
        assert!(text.contains("store:gh"));
    }
}

#[tokio::test]
async fn an_unreferenced_or_unset_secret_fails_the_profile_naming_the_reference() {
    let (f, client) = core().await;
    f.data.lock().unwrap().secrets.clear();
    let error = build(&f, &client, "cp-mine").await.err().unwrap();
    assert!(
        matches!(
            &error,
            CliError::Runner(RunnerError::SecretFetch {
                cause: CoreError::NotFound,
                ..
            })
        ),
        "{error:?}"
    );
}

#[tokio::test]
async fn prefetch_fetches_only_store_references_once_and_reports_failures_by_reference() {
    let (f, client) = core().await;
    let view = host_view(
        json!({"repo_token": "store:gh", "a": "store:gh", "x": "env:HOME_SET", "y": "store:absent"}),
    );
    let (resolver, failed) = wrapt_sandbox::cli::prefetch_store_secrets(
        &client,
        &view,
        Some("cp-a"),
        &SecretResolver::new(None),
    )
    .await;
    assert_eq!(
        resolver.resolve("store:gh").unwrap().expose_secret(),
        MARKER
    );
    assert!(resolver.resolve("store:absent").is_err());
    assert_eq!(failed, [("store:absent".to_owned(), CoreError::NotFound)]);
    assert!(!format!("{resolver:?} {failed:?}").contains(MARKER));
    let asked: Vec<_> = f
        .records()
        .into_iter()
        .filter(|r| r.path.contains("/secrets/"))
        .map(|r| r.path)
        .collect();
    assert_eq!(asked.len(), 2, "{asked:?}");
}

fn runner_cmd(f: &fake_core::FakeCore, verb: &str) -> Command {
    let dir = std::env::temp_dir().join(format!("wrapt-store-token-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("t"), "fictional-core-token").unwrap();
    let mut args = vec!["wrapt-sandbox".to_owned(), "runner".into(), verb.into()];
    if verb == "test" {
        args.push("lima".into());
    } else {
        args.extend(["--runner".into(), "lima".into()]);
    }
    args.extend([
        "--core-url".into(),
        f.url.clone(),
        "--core-token-file".into(),
        dir.join("t").to_string_lossy().into_owned(),
    ]);
    Command::try_parse_from(args).unwrap()
}

#[tokio::test]
async fn runner_test_and_doctor_report_a_store_secret_the_core_will_not_deliver_by_reference() {
    let (f, _client) = core().await;
    f.data
        .lock()
        .unwrap()
        .held
        .insert("lima".into(), "cp-running".into());
    // `runner test`: no owner, so a profile held by a running control plane is the reason.
    let mut out = Vec::new();
    let code = wrapt_sandbox::cli::run_runner(&runner_cmd(&f, "test"), &mut out)
        .await
        .unwrap();
    let text = String::from_utf8(out).unwrap();
    assert_eq!(code, 1, "{text}");
    assert!(
        text.contains("store:gh") && text.contains("another control plane"),
        "{text}"
    );
    assert!(!text.contains(MARKER));
    // `runner doctor` names the reference too.
    let mut out = Vec::new();
    let code = wrapt_sandbox::cli::run_runner(&runner_cmd(&f, "doctor"), &mut out)
        .await
        .unwrap();
    let text = String::from_utf8(out).unwrap();
    assert_eq!(code, 1, "{text}");
    assert!(
        text.contains("store:gh") && !text.contains(MARKER),
        "{text}"
    );
    // Never a lease, whatever the checks did.
    let rows = f.records();
    assert!(rows.iter().all(|r| !r.path.ends_with("/commands")));
    assert!(rows.iter().all(|r| !r.path.contains(":announce")));
}

/// M2: a restarted controller has a NEW owner id while the previous incarnation's lease is still
/// protected; the secret route answers `runner_owned` for a while. The start waits (bounded
/// backoff, same owner id) instead of exiting, and never takes a lease.
#[tokio::test]
async fn a_restart_with_a_new_owner_id_waits_out_the_previous_lease_instead_of_exiting() {
    let (f, client) = core().await;
    {
        let mut d = f.data.lock().unwrap();
        // The previous incarnation's lease frees after the third refusal.
        d.owned_for.insert("lima".into(), 3);
    }
    let waited = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = waited.clone();
    let owner = "cp-new-generated";
    let (registry, _) = build_served_profiles_with(
        &control(&f),
        &client,
        &SecretResolver::new(None),
        owner,
        |_host| async { Ok(FakeDocker::default()) },
        move |delay| {
            seen.lock().unwrap().push(delay);
            async { true }
        },
    )
    .await
    .unwrap();
    assert!(registry.get("lima").is_some());
    assert_eq!(waited.lock().unwrap().len(), 3, "one wait per refusal");
    assert!(
        waited
            .lock()
            .unwrap()
            .windows(2)
            .all(|w| w[0] <= w[1] && w[1] <= std::time::Duration::from_secs(60)),
        "bounded, non-decreasing backoff"
    );
    let rows = f.records();
    let asked: Vec<_> = rows
        .iter()
        .filter(|r| r.path.contains("/secrets/"))
        .collect();
    assert_eq!(asked.len(), 4, "three refusals, then the value");
    assert!(
        asked
            .iter()
            .all(|r| r.query.contains(&format!("owner={owner}")))
    );
    // Fencing preserved: no lease route is called before announce.
    assert!(rows.iter().all(|r| !r.path.ends_with("/commands")));
    assert!(rows.iter().all(|r| !r.path.contains(":announce")));
    assert!(f.data.lock().unwrap().leases.is_empty());
}

/// Only `runner_owned` is retried: a missing secret stays fatal at once, and stopping the wait
/// ends the retry with the typed refusal.
#[tokio::test]
async fn only_runner_owned_is_retried_and_a_stopped_wait_ends_with_the_typed_refusal() {
    let (f, client) = core().await;
    f.data.lock().unwrap().secrets.clear();
    let slept = std::sync::Arc::new(std::sync::Mutex::new(0_u32));
    let n = slept.clone();
    let error = build_served_profiles_with(
        &control(&f),
        &client,
        &SecretResolver::new(None),
        "cp-x",
        |_host| async { Ok(FakeDocker::default()) },
        move |_| {
            *n.lock().unwrap() += 1;
            async { true }
        },
    )
    .await
    .err()
    .unwrap();
    assert!(matches!(
        error,
        CliError::Runner(RunnerError::SecretFetch {
            cause: CoreError::NotFound,
            ..
        })
    ));
    assert_eq!(*slept.lock().unwrap(), 0);

    let (f, client) = core().await;
    f.data
        .lock()
        .unwrap()
        .held
        .insert("lima".into(), "cp-other".into());
    let error = build_served_profiles_with(
        &control(&f),
        &client,
        &SecretResolver::new(None),
        "cp-x",
        |_host| async { Ok(FakeDocker::default()) },
        |_| async { false },
    )
    .await
    .err()
    .unwrap();
    assert!(matches!(
        error,
        CliError::Runner(RunnerError::SecretFetch {
            cause: CoreError::RunnerOwned,
            ..
        })
    ));
}

fn control_for(f: &fake_core::FakeCore, runners: &str) -> Command {
    let dir = std::env::temp_dir().join(format!("wrapt-store-token-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("t"), "fictional-core-token").unwrap();
    Command::try_parse_from([
        "wrapt-sandbox",
        "control",
        "--runner",
        runners,
        "--core-url",
        &f.url,
        "--core-token-file",
        &dir.join("t").to_string_lossy(),
    ])
    .unwrap()
}

/// OV4b review M3: a controller serving `alpha` and `lima` restarts after `alpha` was adopted by
/// another machine. The core answers `runner_not_bound` for `alpha`; startup skips it and serves
/// `lima`. With nothing left it fails with the same words as the running loop.
#[tokio::test]
async fn a_restart_skips_a_profile_the_core_says_is_not_bound_and_serves_the_others() {
    let (f, client) = core().await;
    {
        let mut d = f.data.lock().unwrap();
        d.profiles.insert("alpha".into(), host_view(json!({})));
        d.unbound.insert("alpha".into());
    }
    let (registry, _) = build_served_profiles(
        &control_for(&f, "alpha,lima"),
        &client,
        &SecretResolver::new(None),
        "cp-restart",
        |_host| async { Ok(FakeDocker::default()) },
    )
    .await
    .unwrap();
    assert!(registry.get("alpha").is_none());
    assert!(registry.get("lima").is_some());

    // Every profile unbound: nothing to serve.
    f.data.lock().unwrap().unbound.insert("lima".into());
    let error = build_served_profiles(
        &control_for(&f, "alpha,lima"),
        &client,
        &SecretResolver::new(None),
        "cp-restart",
        |_host| async { Ok(FakeDocker::default()) },
    )
    .await
    .err()
    .unwrap();
    assert!(
        error
            .to_string()
            .contains("no longer bound to any runner profile"),
        "{error}"
    );
}

fn two_runners(f: &fake_core::FakeCore) -> Command {
    let dir = std::env::temp_dir().join(format!("wrapt-store-token-two-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("t"), "fictional-core-token").unwrap();
    Command::try_parse_from([
        "wrapt-sandbox",
        "control",
        "--runner",
        "retired-one",
        "--runner",
        "active-one",
        "--core-url",
        &f.url,
        "--core-token-file",
        &dir.join("t").to_string_lossy(),
    ])
    .unwrap()
}

fn named(name: &str) -> RunnerProfileView {
    let mut view = host_view(json!({}));
    view.name = name.into();
    view
}

#[tokio::test]
async fn a_retired_profile_does_not_stop_the_startup_of_the_others() {
    let f = fake_core::FakeCore::start(fixtures::command()).await;
    {
        let mut d = f.data.lock().unwrap();
        d.profiles
            .insert("retired-one".into(), named("retired-one"));
        d.profiles.insert("active-one".into(), named("active-one"));
        d.retired.insert("retired-one".into());
    }
    let client = CoreClient::new(&f.url, SecretString::from("fictional-core-token")).unwrap();
    let (registry, _) = build_served_profiles(
        &two_runners(&f),
        &client,
        &SecretResolver::new(None),
        "cp-restart",
        |_host| async { Ok(FakeDocker::default()) },
    )
    .await
    .expect("the active profile is served");
    assert!(registry.get("active-one").is_some());
    assert!(registry.get("retired-one").is_none());

    // Every profile retired: a clear error, not a hang.
    f.data.lock().unwrap().retired.insert("active-one".into());
    let error = build_served_profiles(
        &two_runners(&f),
        &client,
        &SecretResolver::new(None),
        "cp-restart",
        |_host| async { Ok(FakeDocker::default()) },
    )
    .await
    .err()
    .expect("nothing is left to serve");
    assert!(
        error.to_string().contains("no runner is left to serve"),
        "{error}"
    );
}

/// A TCP proxy in front of the fake core that closes the connection of every request naming
/// the secret route, so only the secret call fails, with a transport error.
async fn proxy_dropping_secret_calls(upstream: &str) -> String {
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::{TcpListener, TcpStream},
    };
    let upstream = upstream.trim_start_matches("http://").to_owned();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        loop {
            let Ok((mut client, _)) = listener.accept().await else {
                return;
            };
            let upstream = upstream.clone();
            tokio::spawn(async move {
                let Ok(server) = TcpStream::connect(&upstream).await else {
                    return;
                };
                let (mut server_read, mut server_write) = server.into_split();
                let (mut client_read, mut client_write) = client.split();
                let up = async {
                    let mut buf = vec![0_u8; 16 * 1024];
                    loop {
                        let n = client_read.read(&mut buf).await.unwrap_or(0);
                        if n == 0 || String::from_utf8_lossy(&buf[..n]).contains("/secrets/") {
                            return;
                        }
                        if server_write.write_all(&buf[..n]).await.is_err() {
                            return;
                        }
                    }
                };
                let down = async {
                    let mut buf = vec![0_u8; 16 * 1024];
                    loop {
                        let n = server_read.read(&mut buf).await.unwrap_or(0);
                        if n == 0 || client_write.write_all(&buf[..n]).await.is_err() {
                            return;
                        }
                    }
                };
                tokio::select! { () = up => {}, () = down => {} }
            });
        }
    });
    url
}

#[tokio::test]
async fn a_secret_fetch_that_cannot_reach_the_core_is_a_typed_secret_fetch_naming_the_reference() {
    let (f, _) = core().await;
    let url = proxy_dropping_secret_calls(&f.url).await;
    let client = CoreClient::new(&url, SecretString::from("fictional-core-token")).unwrap();
    let error = build(&f, &client, "cp-mine").await.err().unwrap();
    match &error {
        CliError::Runner(RunnerError::SecretFetch {
            cause: CoreError::Transport,
            reference,
            ..
        }) => assert_eq!(reference, "store:gh"),
        other => panic!("{other:?}"),
    }
}

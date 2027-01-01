//! Argument parsing of both binaries (plan C4).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use clap::Parser;
use wrapt_app::cli::{
    AdminCommand, DatasetArg, PrivacyCommand, SeedArgs, ServerCli, ServerCommand,
    ServiceAccountsCommand, WorkerCli, WorkerCommand,
};

fn worker(args: &[&str]) -> Result<WorkerCommand, clap::Error> {
    let mut all = vec!["wrapt-worker"];
    all.extend_from_slice(args);
    WorkerCli::try_parse_from(all).map(WorkerCli::command)
}

fn server(args: &[&str]) -> Result<ServerCommand, clap::Error> {
    let mut all = vec!["wrapt-server"];
    all.extend_from_slice(args);
    ServerCli::try_parse_from(all).map(ServerCli::command)
}

fn sample() -> SeedArgs {
    SeedArgs {
        dataset: DatasetArg::Sample,
    }
}

#[test]
fn the_worker_runs_every_queue_by_default() {
    assert_eq!(worker(&[]).unwrap(), WorkerCommand::Run { queues: vec![] });
    assert_eq!(
        worker(&["run"]).unwrap(),
        WorkerCommand::Run { queues: vec![] }
    );
}

#[test]
fn the_worker_takes_a_comma_separated_queue_list() {
    assert_eq!(
        worker(&["run", "--queues", "maintenance,default"]).unwrap(),
        WorkerCommand::Run {
            queues: vec!["maintenance".into(), "default".into()]
        }
    );
    assert_eq!(
        worker(&["run", "--queues=maintenance"]).unwrap(),
        WorkerCommand::Run {
            queues: vec!["maintenance".into()]
        }
    );
}

#[test]
fn the_worker_seeds_the_sample_dataset_by_default() {
    assert_eq!(worker(&["seed"]).unwrap(), WorkerCommand::Seed(sample()));
    assert_eq!(
        worker(&["seed", "--dataset", "sample"]).unwrap(),
        WorkerCommand::Seed(sample())
    );
    assert!(worker(&["seed", "--dataset", "e2e"]).is_err());
}

/// The release compares what it prints with the file in the repository.
#[test]
fn the_server_says_which_official_marketplace_it_was_built_with() {
    assert_eq!(
        server(&["official-marketplace"]).unwrap(),
        ServerCommand::OfficialMarketplace
    );
}

#[test]
fn the_server_serves_without_a_worker_by_default() {
    assert_eq!(
        server(&[]).unwrap(),
        ServerCommand::Serve { with_worker: false }
    );
    assert_eq!(
        server(&["serve"]).unwrap(),
        ServerCommand::Serve { with_worker: false }
    );
    assert_eq!(
        server(&["serve", "--with-worker"]).unwrap(),
        ServerCommand::Serve { with_worker: true }
    );
}

#[test]
fn the_server_migrates_with_an_optional_generation() {
    assert_eq!(
        server(&["migrate"]).unwrap(),
        ServerCommand::Migrate { generation: None }
    );
    assert_eq!(
        server(&["migrate", "--generation", "42"]).unwrap(),
        ServerCommand::Migrate {
            generation: Some(42)
        }
    );
    assert!(server(&["migrate", "--generation", "soon"]).is_err());
    assert!(server(&["migrate", "--generation", "-1"]).is_err());
}

#[test]
fn the_server_seeds_the_sample_dataset_by_default() {
    assert_eq!(server(&["seed"]).unwrap(), ServerCommand::Seed(sample()));
    assert_eq!(
        server(&["seed", "--dataset", "sample"]).unwrap(),
        ServerCommand::Seed(sample())
    );
}

#[test]
fn unknown_commands_and_flags_are_refused() {
    assert!(worker(&["serve"]).is_err());
    assert!(worker(&["run", "--with-worker"]).is_err());
    assert!(server(&["run"]).is_err());
    assert!(server(&["serve", "--queues", "a"]).is_err());
    assert!(server(&["openapi", "--check"]).is_err());
    assert!(worker(&["openapi"]).is_err());
}

#[test]
fn the_server_prints_its_openapi_document() {
    assert_eq!(server(&["openapi"]).unwrap(), ServerCommand::Openapi);
}

#[test]
fn the_server_prints_its_event_catalog() {
    assert_eq!(server(&["events"]).unwrap(), ServerCommand::Events);
    assert!(server(&["events", "--check"]).is_err());
    assert!(worker(&["events"]).is_err());
}

#[test]
fn console_ssh_ca_generate_parses_without_server_configuration() {
    assert_eq!(
        server(&["console", "ssh-ca", "generate"]).unwrap(),
        ServerCommand::Console {
            command: wrapt_app::cli::ConsoleCommand::SshCa {
                command: wrapt_app::cli::SshCaCommand::Generate
            }
        }
    );
    assert!(server(&["console", "ssh-ca"]).is_err());
    assert!(worker(&["console", "ssh-ca", "generate"]).is_err());
}

#[test]
fn the_server_announces_its_release() {
    assert_eq!(
        server(&["announce-release"]).unwrap(),
        ServerCommand::AnnounceRelease
    );
    assert!(server(&["announce-release", "--version", "other"]).is_err());
    assert!(worker(&["announce-release"]).is_err());
}

#[test]
fn the_server_queues_a_test_email_for_the_given_recipient() {
    assert_eq!(
        server(&["send-test-email", "--to", "maya@wrapt.example"]).unwrap(),
        ServerCommand::SendTestEmail {
            to: "maya@wrapt.example".to_owned(),
        }
    );
}

#[test]
fn sending_a_test_email_requires_the_to_flag() {
    let error = server(&["send-test-email"]).unwrap_err();
    assert_eq!(
        error.kind(),
        clap::error::ErrorKind::MissingRequiredArgument
    );
    assert!(error.to_string().contains("--to <TO>"));
}

#[test]
fn the_server_manages_service_accounts() {
    assert_eq!(
        server(&[
            "service-accounts",
            "create",
            "--name",
            "egress-tier",
            "--scope",
            "sandbox:admin"
        ])
        .unwrap(),
        ServerCommand::ServiceAccounts {
            command: ServiceAccountsCommand::Create {
                name: "egress-tier".into(),
                scope: vec!["sandbox:admin".into()],
                expires_in_days: None,
            }
        }
    );
    assert_eq!(
        server(&[
            "service-accounts",
            "create",
            "--name=a",
            "--scope=tasks:read",
            "--scope=sandbox:admin",
            "--expires-in-days=30"
        ])
        .unwrap(),
        ServerCommand::ServiceAccounts {
            command: ServiceAccountsCommand::Create {
                name: "a".into(),
                scope: vec!["tasks:read".into(), "sandbox:admin".into()],
                expires_in_days: Some(30),
            }
        }
    );
    assert_eq!(
        server(&["service-accounts", "list"]).unwrap(),
        ServerCommand::ServiceAccounts {
            command: ServiceAccountsCommand::List
        }
    );
    let id = uuid::Uuid::nil();
    assert_eq!(
        server(&["service-accounts", "revoke", &id.to_string()]).unwrap(),
        ServerCommand::ServiceAccounts {
            command: ServiceAccountsCommand::Revoke { id }
        }
    );
    // A name and at least one scope are required; an id must be a UUID.
    assert!(server(&["service-accounts", "create", "--scope", "sandbox:admin"]).is_err());
    assert!(server(&["service-accounts", "create", "--name", "a"]).is_err());
    assert!(server(&["service-accounts", "revoke", "not-an-id"]).is_err());
    assert!(server(&["service-accounts"]).is_err());
}

#[test]
fn the_server_prints_setup_links_and_manages_admins() {
    assert_eq!(
        server(&["setup-token"]).unwrap(),
        ServerCommand::SetupToken { rotate: false }
    );
    assert_eq!(
        server(&["setup-token", "--rotate"]).unwrap(),
        ServerCommand::SetupToken { rotate: true }
    );
    assert_eq!(
        server(&["admin", "create", "--email", "ada@wrapt.example"]).unwrap(),
        ServerCommand::Admin {
            command: AdminCommand::Create {
                email: "ada@wrapt.example".into(),
                name: None,
                force_additional: false,
                complete_setup: false,
                enable_password: false,
            }
        }
    );
    assert_eq!(
        server(&[
            "admin",
            "create",
            "--email=ada@wrapt.example",
            "--name=Ada Quill",
            "--force-additional",
            "--complete-setup",
            "--enable-password"
        ])
        .unwrap(),
        ServerCommand::Admin {
            command: AdminCommand::Create {
                email: "ada@wrapt.example".into(),
                name: Some("Ada Quill".into()),
                force_additional: true,
                complete_setup: true,
                enable_password: true,
            }
        }
    );
    assert_eq!(
        server(&["admin", "reset-password", "--email", "ada@wrapt.example"]).unwrap(),
        ServerCommand::Admin {
            command: AdminCommand::ResetPassword {
                email: "ada@wrapt.example".into(),
                enable_password: false,
            }
        }
    );
    assert_eq!(
        server(&[
            "admin",
            "reset-password",
            "--email=ada@wrapt.example",
            "--enable-password"
        ])
        .unwrap(),
        ServerCommand::Admin {
            command: AdminCommand::ResetPassword {
                email: "ada@wrapt.example".into(),
                enable_password: true,
            }
        }
    );
    // The address is required; a command is required.
    assert!(server(&["admin", "create"]).is_err());
    assert!(server(&["admin", "reset-password"]).is_err());
    assert!(server(&["admin"]).is_err());
    assert!(server(&["setup-token", "--unknown"]).is_err());
}

/// Builds the actual client executable without introducing an app-to-CLI dependency.
async fn client_binary() -> std::path::PathBuf {
    // CI archive shards set WRAPT_CLI_BIN to the prebuilt binary and build nothing (plan D8).
    if let Some(path) = std::env::var_os("WRAPT_CLI_BIN") {
        let path = std::path::PathBuf::from(path);
        assert!(
            path.is_file(),
            "WRAPT_CLI_BIN {} is not a file",
            path.display()
        );
        return path;
    }
    tokio::task::spawn_blocking(|| {
        let result = std::process::Command::new(env!("CARGO"))
            .args(["build", "-p", "wrapt-cli", "--bin", "wrapt", "--locked"])
            .env("CARGO_INCREMENTAL", "0")
            // Cargo-set package variables make `ring` rebuild (rerun-if-env-changed).
            .env_remove("CARGO_MANIFEST_DIR")
            .env_remove("CARGO_MANIFEST_PATH")
            .env_remove("CARGO_CRATE_NAME")
            .env_remove("CARGO_BIN_NAME")
            .env_remove("CARGO_PRIMARY_PACKAGE")
            .env_remove("OUT_DIR")
            .env_remove("CARGO_PKG_NAME")
            .env_remove("CARGO_PKG_VERSION")
            .env_remove("CARGO_PKG_VERSION_MAJOR")
            .env_remove("CARGO_PKG_VERSION_MINOR")
            .env_remove("CARGO_PKG_VERSION_PATCH")
            .env_remove("CARGO_PKG_VERSION_PRE")
            .env_remove("CARGO_PKG_AUTHORS")
            .env_remove("CARGO_PKG_DESCRIPTION")
            .env_remove("CARGO_PKG_HOMEPAGE")
            .env_remove("CARGO_PKG_REPOSITORY")
            .env_remove("CARGO_PKG_LICENSE")
            .env_remove("CARGO_PKG_LICENSE_FILE")
            .env_remove("CARGO_PKG_RUST_VERSION")
            .env_remove("CARGO_PKG_README")
            .env("CARGO_BUILD_JOBS", "4")
            .env("NEXTEST_TEST_THREADS", "4")
            .current_dir(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.."))
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "CLI build: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        // Both cargo test and nextest put this test executable in <profile>/deps/.
        std::env::current_exe()
            .unwrap()
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("wrapt")
    })
    .await
    .unwrap()
}

async fn client_json(
    binary: &std::path::Path,
    url: &str,
    token: &str,
    args: &[&str],
) -> serde_json::Value {
    let binary = binary.to_owned();
    let url = url.to_owned();
    let token = token.to_owned();
    let args: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
    tokio::task::spawn_blocking(move || {
        let result = std::process::Command::new(binary)
            .args(["--server", &url, "--format", "json"])
            .args(&args)
            .env("WRAPT_TOKEN", &token)
            .env_remove("WRAPT_FORMAT")
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        assert_eq!(
            result.status.code(),
            Some(0),
            "{args:?}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert!(
            result.stderr.is_empty(),
            "{args:?}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        serde_json::from_slice(&result.stdout).unwrap()
    })
    .await
    .unwrap()
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_journey_searches_reads_and_updates_tasks_edits_notes_and_lists_inbox() {
    use serde_json::json;

    let binary = client_binary().await;
    // Configure the gateway's allowed Host with the actual listener authority.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let url = format!("http://{addr}");
    let test = wrapt_testkit::TestDb::new().await.unwrap();
    support::grant_platform_roles(&test).await;
    let config = support::config(
        &test,
        &[
            ("WRAPT__HTTP__APP_ORIGIN", &url),
            ("WRAPT__IDENTITY__PUBLIC_ORIGIN", &url),
        ],
    );
    let t = support::build_on(test, config, wrapt_app::ProcessRole::Server, vec![]).await;
    support::load_fixture_people(&t).await;
    let cx = wrapt_core::Ctx::system("cli.journey", t.clock.clone());
    t.app
        .platform
        .graph
        .sync_registry(&t.app.platform.db, &cx)
        .await
        .unwrap();
    t.app
        .jobs
        .sync(&t.app.platform.db, &cx, wrapt_jobs::Generation(1))
        .await
        .unwrap();
    let token = support::mcp::pat(&t, support::MAYA).await;
    let (http, tasks) = support::http_app_with_extensions(&t);
    let stop = tokio_util::sync::CancellationToken::new();
    let runtime = tokio::spawn(wrapt_app::supervise::supervise(
        stop.clone(),
        std::time::Duration::from_secs(5),
        tasks,
    ));
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            let ready: bool =
                sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM notes.collab_leader)")
                    .fetch_one(t.test.admin())
                    .await
                    .unwrap();
            if ready {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("Notes collaboration leader starts");
    let http_stop = tokio_util::sync::CancellationToken::new();
    let http_run = tokio::spawn(wrapt_app::http::serve(listener, http, http_stop.clone()));
    let task = client_json(
        &binary,
        &url,
        &token,
        &[
            "tasks",
            "create",
            "--title",
            "Fictional launch",
            "--mode",
            "create",
        ],
    )
    .await;
    assert_eq!(task["status"], "applied");
    let task_key = task["ref"].as_str().unwrap();
    let space = client_json(
        &binary,
        &url,
        &token,
        &[
            "api",
            "POST",
            "/api/v1/notes/spaces",
            "--data",
            r#"{"name":"Fictional CLI space","kind":"workspace"}"#,
        ],
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    let markdown = dir.path().join("page.md");
    std::fs::write(&markdown, "Initial CLI text").unwrap();
    let page = client_json(
        &binary,
        &url,
        &token,
        &[
            "notes",
            "create",
            "--title",
            "Fictional CLI page",
            "--space",
            space["id"].as_str().unwrap(),
            "--markdown",
            markdown.to_str().unwrap(),
            "--attach-to",
            task_key,
        ],
    )
    .await;
    assert_eq!(page["status"], "applied");
    let note_key = page["ref"].as_str().unwrap();
    let notice_args = json!({"kind":"fyi","title":"Fictional CLI notice","subject":task_key,"idempotency_key":"cli-notice"}).to_string();
    let notice = client_json(
        &binary,
        &url,
        &token,
        &["tools", "call", "inbox.notify", "--args", &notice_args],
    )
    .await;
    assert_eq!(notice["status"], "applied");

    let found = client_json(
        &binary,
        &url,
        &token,
        &["tasks", "search", "Fictional launch"],
    )
    .await;
    assert!(
        found["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["key"] == task_key),
        "{found}"
    );
    let before = client_json(&binary, &url, &token, &["tasks", "get", task_key]).await;
    assert_eq!(before["key"], task_key);
    let updated = client_json(
        &binary,
        &url,
        &token,
        &["tasks", "update", task_key, "--status", "in_progress"],
    )
    .await;
    assert_eq!(updated["status"], "applied");
    assert_eq!(updated["ref"], task_key);
    let after = client_json(&binary, &url, &token, &["tasks", "get", task_key]).await;
    assert_eq!(after["status"], "in_progress");
    assert!(after["version"].as_i64().unwrap() > before["version"].as_i64().unwrap());

    let before = client_json(&binary, &url, &token, &["notes", "get", note_key]).await;
    assert!(
        before["body"]["text"]
            .as_str()
            .unwrap()
            .contains("Initial CLI text")
    );
    let append = dir.path().join("append.md");
    std::fs::write(&append, "\n\nAppended through the real CLI.\n").unwrap();
    let edited = client_json(
        &binary,
        &url,
        &token,
        &[
            "notes",
            "edit",
            note_key,
            "--append",
            append.to_str().unwrap(),
        ],
    )
    .await;
    assert_eq!(edited["status"], "applied");
    assert_eq!(edited["ref"], note_key);
    let min_version = edited["version"].to_string();
    let after = client_json(
        &binary,
        &url,
        &token,
        &["notes", "get", note_key, "--min-version", &min_version],
    )
    .await;
    let text = after["body"]["text"].as_str().unwrap();
    assert!(
        text.contains("Initial CLI text") && text.contains("Appended through the real CLI."),
        "{after}"
    );
    assert_eq!(after["body"]["trust"], "untrusted");

    let inbox = client_json(&binary, &url, &token, &["inbox", "ls"]).await;
    assert!(
        inbox["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["title"] == "Fictional CLI notice"
                && item["subject"]["ref"] == task_key),
        "{inbox}"
    );
    http_stop.cancel();
    http_run.await.unwrap().unwrap();
    stop.cancel();
    runtime.await.unwrap().unwrap();
}

#[test]
fn the_server_restores_tombstones_through_the_privacy_subcommand() {
    assert_eq!(
        server(&["privacy", "restore-tombstones"]).unwrap(),
        ServerCommand::Privacy {
            command: PrivacyCommand::RestoreTombstones
        }
    );
    assert!(
        server(&["privacy"]).is_err(),
        "a privacy command is required"
    );
    assert!(server(&["privacy", "restore-tombstones", "--extra"]).is_err());
}

#[test]
fn seed_accepts_the_demo_dataset() {
    let demo = SeedArgs {
        dataset: DatasetArg::Demo,
    };
    assert_eq!(
        worker(&["seed", "--dataset", "demo"]).unwrap(),
        WorkerCommand::Seed(demo.clone())
    );
    assert_eq!(
        server(&["seed", "--dataset", "demo"]).unwrap(),
        ServerCommand::Seed(demo)
    );
}

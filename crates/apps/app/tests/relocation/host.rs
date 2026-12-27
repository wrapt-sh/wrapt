//! The target host's commands (OV4f Group D, plan D11): `move discard` releases a stuck receive
//! and a later commit gets `discarded`; `move accept` commits a ready receive when the source's own
//! public answer says it moved here, and refuses when the source serves.

use std::sync::Arc;

use axum::Router;
use axum::routing::get;
use bytes::Bytes;
use wrapt_app::relocation::MoveHooks;
use wrapt_app::relocation::host_cli::{HttpSourceProbe, host_services, run_accept, run_discard};
use wrapt_app::relocation::serve::{MiniRuntime, http_app, moved_router};
use wrapt_relocation::client::{Connected, MemorySeqStore};
use wrapt_relocation::crypto::{hex_encode, sha256};
use wrapt_relocation::protocol::TargetServices;
use wrapt_relocation::target::{advance, mark_ready};
use wrapt_relocation::wire::receive_path;
use wrapt_relocation_api::protocol::{CommitRequestV1, StateResponseV1};

use crate::fenced::{fenced_config, web_dir};
use crate::tgt::Target;

async fn cli(t: &Target) -> Arc<TargetServices> {
    let web = web_dir();
    let mut cfg = fenced_config(t, web.path());
    host_services(&mut cfg, &MoveHooks::default())
        .await
        .unwrap()
        .1
}

/// What the restore pipeline (Group D2) leaves behind: a verified copy, `ready`.
async fn make_ready(t: &Target, connected: &Connected) -> String {
    let manifest = sha256(b"manifest");
    let ready = connected
        .keys
        .ready_mac("0193f1c2-0000-7000-8000-0000000000b1", &manifest);
    let clock: Arc<dyn wrapt_core::time::Clock> = t.t.clock.clone();
    let db = t.t.app.platform.db.clone();
    sqlx::query(
        "UPDATE relocation.receive SET state = 'restoring', bundle_id = '0193f1c2-0000-7000-8000-0000000000b1'",
    )
    .execute(t.t.test.admin())
    .await
    .unwrap();
    advance(
        &db,
        &clock,
        connected.receive_id,
        wrapt_relocation::state::ReceiveEvent::Restored,
    )
    .await
    .unwrap();
    mark_ready(&db, &clock, connected.receive_id, &manifest, &ready)
        .await
        .unwrap();
    hex_encode(&ready)
}

async fn point_source_at(t: &Target, origin: &str) {
    sqlx::query("UPDATE relocation.receive SET source_origin = $1")
        .bind(origin)
        .execute(t.t.test.admin())
        .await
        .unwrap();
}

/// A source that answers like a moved server, or like one that serves; returns its origin.
async fn source(t: &Target, moved_to: Option<&str>) -> String {
    let web = web_dir();
    let mut cfg = fenced_config(t, web.path());
    let runtime = MiniRuntime::open(&mut cfg).await.unwrap();
    let router = match moved_to {
        Some(to) => moved_router(runtime.db.clone(), cfg.release.clone(), Some(to.to_owned())),
        None => Router::new().route("/api/v1/bootstrap", get(|| async { "ok" })),
    };
    let app = http_app(&cfg, &runtime, router).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _keep = (web, runtime);
        let _ =
            wrapt_app::http::serve(listener, app, tokio_util::sync::CancellationToken::new()).await;
    });
    origin
}

#[tokio::test]
async fn move_discard_releases_a_stuck_receive_and_a_later_commit_gets_discarded() {
    let t = Target::new().await;
    let connected = t.connect().await;
    assert_eq!(t.mode().await, "receiving");
    let services = cli(&t).await;
    let lines = run_discard(&services).await.unwrap();
    assert!(lines[0].contains("fresh instance"), "{lines:?}");
    assert_eq!(t.mode().await, "normal");
    assert_eq!(t.receive_state().await, "released");
    let audited: i64 =
        sqlx::query_scalar("SELECT count(*) FROM audit.entry WHERE action = 'move.discarded'")
            .fetch_one(t.t.test.admin())
            .await
            .unwrap();
    assert_eq!(audited, 1);
    // The source, which never heard of it, sends its commit: MAC'd `discarded`.
    let c = t.client(&connected, &MemorySeqStore::default());
    let late = c
        .write(
            "POST",
            &receive_path(&connected.receive_id.to_string(), ":commit"),
            Target::json(&CommitRequestV1 {
                bundle_id: "0193f1c2-0000-7000-8000-0000000000b1".into(),
                ready_mac: hex_encode(&[1; 32]),
            }),
            &[],
        )
        .await
        .unwrap();
    assert_eq!(late.error_code().as_deref(), Some("discarded"));
    // Nothing is left to discard.
    let error = run_discard(&services).await.unwrap_err();
    assert!(error.contains("no move is in progress"), "{error}");
}

#[tokio::test]
async fn move_accept_commits_a_ready_receive_when_the_source_answers_410_with_this_moved_to() {
    let t = Target::new().await;
    let connected = t.connect().await;
    make_ready(&t, &connected).await;
    let services = cli(&t).await;
    let origin = source(&t, Some(&t.origin())).await;
    point_source_at(&t, &origin).await;
    run_accept(&services, &HttpSourceProbe, false)
        .await
        .unwrap();
    assert_eq!(t.receive_state().await, "committed");
    assert_eq!(t.mode().await, "normal");
    let audited: i64 =
        sqlx::query_scalar("SELECT count(*) FROM audit.entry WHERE action = 'move.committed'")
            .fetch_one(t.t.test.admin())
            .await
            .unwrap();
    assert_eq!(audited, 1);
    // A commit the source sends later is answered: committed.
    let c = t.client(&connected, &MemorySeqStore::default());
    let late = c
        .write(
            "POST",
            &receive_path(&connected.receive_id.to_string(), ":abort"),
            Bytes::new(),
            &[],
        )
        .await
        .unwrap();
    assert_eq!(late.error_code().as_deref(), Some("committed"));
    let _ = StateResponseV1 {
        state: wrapt_relocation_api::ReceiveState::Committed,
    };
}

#[tokio::test]
async fn move_accept_refuses_when_the_source_serves_or_moved_elsewhere_or_is_not_ready() {
    let t = Target::new().await;
    let connected = t.connect().await;
    let services = cli(&t).await;
    // Not ready yet.
    let error = run_accept(&services, &HttpSourceProbe, true)
        .await
        .unwrap_err();
    assert!(error.contains("not ready"), "{error}");
    make_ready(&t, &connected).await;
    // The source serves: split brain, refused.
    let serving = source(&t, None).await;
    point_source_at(&t, &serving).await;
    let error = run_accept(&services, &HttpSourceProbe, false)
        .await
        .unwrap_err();
    assert!(error.contains("still serves"), "{error}");
    let error = run_accept(&services, &HttpSourceProbe, true)
        .await
        .unwrap_err();
    assert!(
        error.contains("still serves"),
        "--source-gone does not override a serving source: {error}"
    );
    // It moved, but somewhere else.
    let elsewhere = source(&t, Some("https://third.example")).await;
    point_source_at(&t, &elsewhere).await;
    let error = run_accept(&services, &HttpSourceProbe, false)
        .await
        .unwrap_err();
    assert!(error.contains("third.example"), "{error}");
    assert_eq!(t.receive_state().await, "ready");
    assert_eq!(t.mode().await, "receiving");
}

#[tokio::test]
async fn move_accept_with_an_unreachable_source_needs_source_gone() {
    let t = Target::new().await;
    let connected = t.connect().await;
    make_ready(&t, &connected).await;
    let services = cli(&t).await;
    let gone = {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        format!("http://{}", listener.local_addr().unwrap())
    };
    point_source_at(&t, &gone).await;
    let error = run_accept(&services, &HttpSourceProbe, false)
        .await
        .unwrap_err();
    assert!(error.contains("--source-gone"), "{error}");
    assert_eq!(t.receive_state().await, "ready");
    run_accept(&services, &HttpSourceProbe, true).await.unwrap();
    assert_eq!(t.receive_state().await, "committed");
}

#[test]
fn the_move_commands_parse() {
    use clap::Parser;
    use wrapt_app::cli::{MoveCommand, ServerCli, ServerCommand};
    let cli = ServerCli::parse_from(["wrapt-server", "move", "accept", "--source-gone"]);
    assert_eq!(
        cli.command(),
        ServerCommand::Move {
            command: MoveCommand::Accept { source_gone: true }
        }
    );
    let cli = ServerCli::parse_from(["wrapt-server", "move", "discard"]);
    assert_eq!(
        cli.command(),
        ServerCommand::Move {
            command: MoveCommand::Discard
        }
    );
    for (args, expected) in [
        (
            vec!["wrapt-server", "move", "delete-fallback"],
            MoveCommand::DeleteFallback {
                without_confirmation: false,
            },
        ),
        (
            vec![
                "wrapt-server",
                "move",
                "delete-fallback",
                "--without-confirmation",
            ],
            MoveCommand::DeleteFallback {
                without_confirmation: true,
            },
        ),
        (
            vec!["wrapt-server", "move", "reopen"],
            MoveCommand::Reopen {
                target_never_served: false,
            },
        ),
        (
            vec!["wrapt-server", "move", "reopen", "--target-never-served"],
            MoveCommand::Reopen {
                target_never_served: true,
            },
        ),
    ] {
        assert_eq!(
            ServerCli::parse_from(args).command(),
            ServerCommand::Move { command: expected }
        );
    }
    let receive = "0193f1c2-0000-7000-8000-0000000000a1";
    let cli = ServerCli::parse_from([
        "wrapt-server",
        "move",
        "restore-finish",
        "--receive",
        receive,
    ]);
    assert_eq!(
        cli.command(),
        ServerCommand::Move {
            command: MoveCommand::RestoreFinish {
                receive: receive.parse().unwrap()
            }
        }
    );
}

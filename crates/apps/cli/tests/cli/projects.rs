//! PJ5 T9: the `wrapt project` verb is gone (ADR-0112 "Absorbing the Threads projects (a)",
//! THR-FR-04). Whatever follows it, the CLI prints a pointer to Admin -> Projects, makes no HTTP
//! call and exits non-zero. The server is a small in-process fake that records every request.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::{Request, State};
use axum::response::IntoResponse;
use wrapt_cli::{Env, Io, MemoryStore, run_code};

#[derive(Clone, Default)]
struct Seen(Arc<Mutex<Vec<String>>>);

async fn serve(State(seen): State<Seen>, request: Request) -> impl IntoResponse {
    seen.0
        .lock()
        .unwrap()
        .push(format!("{} {}", request.method(), request.uri().path()));
    axum::http::StatusCode::NOT_FOUND
}

async fn fake() -> (SocketAddr, Seen) {
    let seen = Seen::default();
    let app = Router::new().fallback(serve).with_state(seen.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (addr, seen)
}

async fn wrapt(addr: SocketAddr, args: &[&str]) -> (u8, String, String) {
    let (io, captured) = Io::capture();
    let env = Env::empty()
        .with_var("WRAPT_URL", &format!("http://{addr}"))
        .with_var("WRAPT_TOKEN", "hrn_pat_fictional-cli-token");
    let argv: Vec<&str> = std::iter::once("harness")
        .chain(args.iter().copied())
        .collect();
    let code = run_code(argv, env, io, &MemoryStore::new()).await;
    (code, captured.stdout(), captured.stderr())
}

#[tokio::test]
async fn the_project_verb_points_to_admin_projects_and_sends_nothing() {
    let (addr, seen) = fake().await;
    for args in [
        &["project"][..],
        &["projects", "list"],
        &["project", "list", "--archived"],
        &["project", "show", "Web"],
        &["project", "create", "Web", "--repo", "acme/app@main"],
        &["project", "update", "Web", "--name", "Site"],
        &["project", "archive", "Web"],
        &["project", "restore", "Web"],
    ] {
        let (code, _, stderr) = wrapt(addr, args).await;
        assert_ne!(code, 0, "{args:?}");
        assert_eq!(code, 2, "{args:?}: {stderr}");
        assert!(stderr.contains("/admin/projects"), "{args:?}: {stderr}");
    }
    assert!(seen.0.lock().unwrap().is_empty(), "{:?}", seen.0);
}

#[tokio::test]
async fn the_pointer_needs_no_token_and_no_server() {
    let (io, captured) = Io::capture();
    let code = run_code(
        ["harness", "project", "list"],
        Env::empty(),
        io,
        &MemoryStore::new(),
    )
    .await;
    assert_eq!(code, 2);
    assert!(captured.stderr().contains("/admin/projects"));
}

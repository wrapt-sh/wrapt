//! A source that moved stays moved across a restart (OV4f Group E, plan D8, D10): the startup
//! dispatch reads the durable mode and serves the moved router, which refuses every write and the
//! bootstrap with 410 and says where Wrapt went.

use axum::body::Body;
use axum::http::Request;
use serde_json::json;
use wrapt_app::cli::{Dispatch, Intent, dispatch};
use wrapt_app::relocation::serve::{MiniRuntime, http_app, moved_router};
use wrapt_app::relocation::startup;
use wrapt_relocation_api::Mode;

use crate::mv::pg_bin;
use crate::rig::Rig;
use crate::support::{body_json, config, send};

#[tokio::test]
async fn after_a_restart_the_source_stays_moved_and_refuses_writes() {
    let Some(bin) = pg_bin() else { return };
    let rig = Rig::new(&bin).await;
    rig.ready().await;
    rig.switch(true).await;

    // A new process over the same database: the mode is read before anything is built.
    let mut cfg = config(&rig.w.t.test, &[]);
    let state = startup::prepare(&mut cfg).await.unwrap();
    assert_eq!(state.mode, Mode::Moved);
    assert_eq!(
        state.moved_to.as_deref(),
        Some(rig.target_origin().as_str())
    );
    assert_eq!(dispatch(state.mode, Intent::Serve), Dispatch::Moved);
    // Everything else is refused by name.
    assert!(matches!(
        dispatch(state.mode, Intent::Other("wrapt-server migrate")),
        Dispatch::Refuse(_)
    ));
    // `move …` commands still run.
    assert_eq!(dispatch(state.mode, Intent::Move), Dispatch::Bare);

    let runtime = MiniRuntime::open(&mut cfg).await.unwrap();
    let router = moved_router(
        runtime.db.clone(),
        cfg.release.clone(),
        state.moved_to.clone(),
    );
    let app = http_app(&cfg, &runtime, router).unwrap();
    for (method, path, body) in [
        (
            "POST",
            "/api/v1/tasks",
            Some(json!({"title": "after the restart"})),
        ),
        ("GET", "/api/v1/bootstrap", None),
        ("GET", "/auth/options", None),
    ] {
        let mut builder = Request::builder().method(method).uri(path);
        let request = match body {
            Some(value) => {
                builder = builder.header("content-type", "application/json");
                builder.body(Body::from(value.to_string())).unwrap()
            }
            None => builder.body(Body::empty()).unwrap(),
        };
        let response = send(&app, request, None).await;
        assert_eq!(response.status(), 410, "{method} {path}");
        let body = body_json(response).await;
        assert_eq!(body["code"], "moved");
        assert_eq!(body["moved_to"], rig.target_origin());
        assert_eq!(body["commit_acked"], true);
        assert!(body["fallback_delete_at"].is_string());
    }
    // Health still answers.
    let response = send(
        &app,
        Request::builder()
            .uri("/api/health")
            .body(Body::empty())
            .unwrap(),
        None,
    )
    .await;
    assert_eq!(response.status(), 200);
}

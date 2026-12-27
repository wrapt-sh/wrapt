//! The source's side of a move through the admin routes (OV4f Group E, plan D2, D3, D10, D11,
//! D14): connect, the checks, start, export, upload, restore, verify, ready, the links, the
//! switch, and what the target and the source are afterwards.

use axum::http::StatusCode;
use serde_json::json;
use wrapt_relocation_api::ReceiveState;

use crate::mv::{pg_bin, task};
use crate::rig::Rig;
use crate::support::{body_json, send};

const CHECKS: &str = "/api/v1/admin/move/checks";

#[tokio::test]
async fn the_full_move_through_the_admin_routes() {
    let Some(bin) = pg_bin() else { return };
    let rig = Rig::new(&bin).await;
    task(&rig.w, "Plan the move").await;
    rig.tom_needs_a_link().await;

    // No attempt yet.
    let view = rig.view().await;
    assert_eq!(view["mode"], "normal");
    assert!(view["attempt"].is_null() && view["moved"].is_null());

    // Connect: a draft with the target, authenticated; the six steps, all pending.
    let view = rig.connect().await;
    let attempt = &view["attempt"];
    assert_eq!(attempt["state"], "draft");
    assert_eq!(attempt["target"]["origin"], rig.target_origin());
    let steps = attempt["steps"].as_array().unwrap();
    assert_eq!(steps.len(), 6);
    assert!(steps.iter().all(|s| s["status"] == "pending"));

    // The checks pass, Tom needs a link.
    let (status, checks) = rig.get(CHECKS).await;
    assert_eq!(status, StatusCode::OK, "{checks}");
    assert_eq!(checks["passes"], true, "{checks}");

    // Start: the freeze, the export, the upload and the restore run in the background.
    let (status, body) = rig.post("/api/v1/admin/move:start", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["attempt"]["state"], "freezing");
    assert_eq!(body["mode"], "moving");
    let ready = rig.until(&["ready", "failed"]).await;
    assert_eq!(ready["attempt"]["state"], "ready", "{ready}");
    let steps = ready["attempt"]["steps"].as_array().unwrap();
    let names: Vec<&str> = steps.iter().map(|s| s["step"].as_str().unwrap()).collect();
    assert_eq!(
        names,
        ["freeze", "export", "upload", "restore", "verify", "ready"]
    );
    assert!(steps.iter().all(|s| s["status"] == "done"), "{steps:?}");
    assert!(steps[1]["progress"]["total"].as_u64().unwrap() > 0);
    assert!(!ready["attempt"]["links_valid_until"].is_null());
    assert_eq!(ready["attempt"]["started_by"]["name"], "Maya Lind");

    // The links: Tom's, sealed at rest, never cached.
    let response = send(
        &rig.w.http,
        rig.w.maya.req("GET", "/api/v1/admin/move/links", None),
        None,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["cache-control"], "no-store");
    let links = body_json(response).await;
    assert_eq!(links["links"].as_array().unwrap().len(), 1, "{links}");
    assert_eq!(links["links"][0]["user"]["name"], "Tom Becker");
    assert!(
        links["links"][0]["url"]
            .as_str()
            .unwrap()
            .starts_with(rig.target_origin().as_str())
    );
    let sealed: Vec<u8> =
        sqlx::query_scalar("SELECT link_sealed FROM relocation.link WHERE attempt_id IS NOT NULL")
            .fetch_one(rig.w.t.test.admin())
            .await
            .unwrap();
    assert!(
        !String::from_utf8_lossy(&sealed).contains("https://"),
        "a link is never stored in clear"
    );

    // The switch.
    let (status, body) = rig
        .post(
            "/api/v1/admin/move:switch",
            Some(json!({"keep_fallback": true})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["mode"], "moved");
    assert_eq!(body["attempt"]["state"], "moved");
    assert_eq!(body["moved"]["moved_to"], rig.target_origin());
    assert_eq!(body["moved"]["commit_acked"], true, "{body}");
    assert!(
        rig.restarts
            .all()
            .contains(&wrapt_relocation::target::ReexecReason::Moved)
    );

    // The target committed: it is a normal instance with the source's data.
    assert_eq!(rig.dst.receive().await.0, ReceiveState::Committed.as_str());
    assert_eq!(rig.dst.mode().await, "normal");
    let titles: i64 =
        sqlx::query_scalar("SELECT count(*) FROM tasks.task WHERE title = 'Plan the move'")
            .fetch_one(rig.dst.t.test.admin())
            .await
            .unwrap();
    assert_eq!(titles, 1);

    // The source says it moved: every write and bootstrap answer 410 with where, until when the
    // copy is kept and that the new server confirmed.
    let (status, body) = rig
        .post("/api/v1/tasks", Some(json!({"title": "too late"})))
        .await;
    assert_eq!(status, StatusCode::GONE, "{body}");
    assert_eq!(body["code"], "moved");
    assert_eq!(body["moved_to"], rig.target_origin());
    assert_eq!(body["commit_acked"], true);
    assert!(body["fallback_delete_at"].as_str().is_some());
    let (status, body) = rig.get("/api/v1/bootstrap").await;
    assert_eq!(status, StatusCode::GONE, "{body}");
}

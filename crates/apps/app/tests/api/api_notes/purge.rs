//! The purge through the assembled app (plan D4, D24): the privacy sweep's `notes.trash` rule
//! erases a purged page's files through the adapter over the files service's privacy operations,
//! then deletes the page. Without an object store the erasure is recorded and the store work is
//! left to the files sweeper; with one, `WRAPT_TEST_S3_*` runs the same path against the bytes
//! (the files crate's own tests cover the objects).

use std::sync::Arc;

use serde_json::json;
use uuid::Uuid;
use wrapt_testkit::jobs::{DrainOptions, drain_until_idle};

use crate::api_notes::client::{Api, show};

#[tokio::test]
async fn the_registered_trash_sweep_erases_the_files_of_a_purged_page_and_removes_it() {
    let api = Api::new().await;
    let space = api.create(&api.maya, "Product", "workspace").await.body["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let page = api
        .call(
            &api.tom,
            "POST",
            "/api/v1/notes",
            "/api/v1/notes",
            &[],
            Some(json!({"space_id": space, "title": "With a file"})),
        )
        .await;
    assert_eq!(page.status, 201, "{}", show(&page));
    let (key, id) = (
        page.body["key"].as_str().unwrap().to_owned(),
        page.body["id"].as_str().unwrap().parse::<Uuid>().unwrap(),
    );
    // A ready file owned by the page (what an upload leaves behind).
    let file = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO files.object (id, bucket, key, owner_ref, owner_id, owner_prefix, purpose,
            filename, content_type, size_bytes, status, created_by, created_at, updated_at,
            ready_at)
         VALUES ($1, 'fictional-bucket', $2, $3, $4, $5, 'attachment', 'plan.png', 'image/png',
            10, 'ready', $6, now(), now(), now())",
    )
    .bind(file)
    .bind(format!("notes/note/{id}/{file}/v1"))
    .bind(&key)
    .bind(id)
    .bind(format!("notes/note/{id}/"))
    .bind(crate::support::TOM.as_uuid())
    .execute(api.t.test.admin())
    .await
    .unwrap();

    let trashed = api
        .call(
            &api.tom,
            "DELETE",
            "/api/v1/notes/{key}",
            &format!("/api/v1/notes/{key}"),
            &[],
            None,
        )
        .await;
    assert_eq!(trashed.status, 204, "{}", show(&trashed));
    api.t
        .clock
        .advance(jiff::SignedDuration::from_hours(24 * 31));

    let cx = wrapt_core::Ctx::system("notes.api_tests", api.t.clock.clone());
    api.t
        .app
        .jobs
        .sync(api.t.test.db(), &cx, wrapt_jobs::Generation(1))
        .await
        .unwrap();
    // The `notes.trash` rule is a sweeper rule (SV7 D5): the privacy sweep runs Notes' `expire`.
    api.t.app.platform.privacy.plan_sweep().await.unwrap();
    let report = drain_until_idle(
        &api.t.app.jobs,
        api.t.test.db(),
        DrainOptions::new()
            .with_guard(Arc::new(api.t.app.actor_guard()))
            .with_clock(api.t.clock.clone()),
    )
    .await
    .unwrap();
    assert_eq!(report.retried, 0, "{report:?}");

    let remaining: i64 = sqlx::query_scalar("SELECT count(*) FROM notes.note WHERE id = $1")
        .bind(id)
        .fetch_one(api.t.test.admin())
        .await
        .unwrap();
    assert_eq!(remaining, 0, "the page is purged");
    let (status, claimed): (String, bool) = sqlx::query_as(
        "SELECT status, purge_claimed_at IS NOT NULL FROM files.object WHERE id = $1",
    )
    .bind(file)
    .fetch_one(api.t.test.admin())
    .await
    .unwrap();
    assert_eq!(
        (status.as_str(), claimed),
        ("deleted", true),
        "the file was erased through the files service"
    );
}

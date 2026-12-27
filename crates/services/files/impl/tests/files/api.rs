//! The files REST API through the layered stack (plan task 8): the real handlers, a real
//! database and store, every JSON body checked against the generated document. The store is the
//! in-memory one unless the test reads bytes through Garage. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::{Value, json};
use support::http::{Api, register_body, token};
use support::service::{World, pdf, png, query_of, query_param, sha_hex, text};
use support::{ALICE, BOB, DAVE, GWEN, Mod, ROOT};
use wrapt_files::FilesLimits;

const NO_STORE: &str = "no-store";

/// Registers, PUTs and completes a single upload as `who`; returns the file's body.
async fn attach(
    api: &Api,
    w: &World,
    who: u128,
    owner_ref: &str,
    name: &str,
    ct: &str,
    data: Vec<u8>,
) -> Value {
    let body = json!({
        "filename": name, "content_type": ct, "size": data.len(), "purpose": "attachment",
        "owner_ref": owner_ref,
    });
    let r = api.register(&token(who), &[], body).await;
    assert_eq!(r.status, 201, "{}", r.body);
    let id = r.body["upload_id"].as_str().unwrap().to_owned();
    w.put(r.body["parts"][0]["url"].as_str().unwrap(), data)
        .await;
    let done = api.complete(&token(who), &id, &[], json!({})).await;
    assert_eq!(done.status, 200, "{}", done.body);
    done.body
}

// ------------------------------------------------------------------ the routes

#[tokio::test]
async fn the_single_upload_lifecycle_over_rest() {
    let w = World::memory().await;
    let api = Api::new(&w);
    let task = w.task().await;
    let data = png(150);

    let r = api
        .register(
            &token(ALICE),
            &[],
            json!({
                "filename": "logo.png", "content_type": "application/pdf", "size": 150,
                "purpose": "attachment", "owner_ref": task.reference.to_string(),
                "sha256": sha_hex(&data),
            }),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.body);
    let id = r.body["upload_id"].as_str().unwrap().to_owned();
    assert_eq!(r.header("location"), format!("/api/v1/files/uploads/{id}"));
    assert_eq!(r.header("cache-control"), NO_STORE);
    assert_eq!(r.body["mode"], "single");
    assert_eq!(r.body["parts"].as_array().unwrap().len(), 1);
    assert_eq!(r.body["parts"][0]["n"], 1);
    let url = r.body["parts"][0]["url"].as_str().unwrap().to_owned();
    assert!(url.contains(&format!("incoming/{id}")), "{url}");

    // resume: nothing uploaded yet, then the object
    let state = api.upload(&token(ALICE), &id).await;
    assert_eq!(state.status, 200, "{}", state.body);
    assert_eq!(state.header("cache-control"), NO_STORE);
    assert_eq!(state.body["status"], "pending");
    assert_eq!(state.body["file_id"], id);
    assert_eq!(state.body["uploaded_parts"], json!([]));
    w.put(&url, data.clone()).await;
    let state = api.upload(&token(ALICE), &id).await;
    assert_eq!(state.body["uploaded_parts"][0]["size"], 150);

    // fresh URLs
    let none = api.refresh(&token(ALICE), &id, &[], json!({})).await;
    assert_eq!(none.status, 200, "{}", none.body);
    assert_eq!(none.body["parts"], json!([]), "the only part is uploaded");
    let fresh = api
        .refresh(&token(ALICE), &id, &[], json!({"parts": [1]}))
        .await;
    assert_eq!(fresh.status, 200, "{}", fresh.body);
    assert_eq!(fresh.header("cache-control"), NO_STORE);
    assert_eq!(fresh.body["parts"][0]["n"], 1);

    let done = api.complete(&token(ALICE), &id, &[], json!({})).await;
    assert_eq!(done.status, 200, "{}", done.body);
    assert_eq!(done.header("cache-control"), NO_STORE);
    assert!(!done.has_header("location"));
    assert_eq!(done.body["id"], id);
    assert_eq!(done.body["content_type"], "image/png", "sniffing wins");
    assert_eq!(done.body["size_bytes"], 150);
    assert_eq!(done.body["sha256"], sha_hex(&data));
    assert_eq!(done.body["status"], "ready");
    assert_eq!(
        done.body["content_url"],
        format!("/api/v1/files/{id}/content")
    );

    let meta = api.file(&token(BOB), &id).await;
    assert_eq!(meta.status, 200, "{}", meta.body);
    assert_eq!(meta.header("cache-control"), NO_STORE);
    assert_eq!(meta.body, done.body);

    let redirect = api.content(&token(BOB), &id).await;
    assert_eq!(redirect.status, 302);
    assert_eq!(redirect.header("cache-control"), NO_STORE);
    assert_eq!(redirect.header("referrer-policy"), "no-referrer");
    let location = redirect.header("location");
    assert!(location.starts_with("memory://"), "{location}");
    assert_eq!(
        query_param(query_of(location), "X-Amz-Expires").as_deref(),
        Some("300")
    );

    let gone = api.delete(&token(ALICE), &id).await;
    assert_eq!(gone.status, 204);
    assert_eq!(gone.header("cache-control"), NO_STORE);
    assert!(gone.body.is_null());
    let after = api.file(&token(ALICE), &id).await;
    assert_eq!((after.status, after.code()), (404, "not_found"));
}

#[tokio::test]
async fn a_multipart_upload_over_rest_with_refresh_and_parts() {
    let w = World::memory().await;
    let api = Api::new(&w);
    let task = w.task().await;
    let data = pdf(250);
    let r = api
        .register(
            &token(ALICE),
            &[],
            register_body(&task, "big.pdf", "application/pdf", 250),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.body);
    assert_eq!(r.body["mode"], "multipart");
    assert_eq!(r.body["part_size"], 100);
    let id = r.body["upload_id"].as_str().unwrap().to_owned();
    let urls: Vec<String> = r.body["parts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["url"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(urls.len(), 3);
    let e1 = w.put(&urls[0], data[..100].to_vec()).await;

    let state = api.upload(&token(ALICE), &id).await;
    assert_eq!(state.body["uploaded_parts"].as_array().unwrap().len(), 1);
    assert_eq!(state.body["uploaded_parts"][0]["etag"], e1);
    assert_eq!(state.body["part_count"], 3);

    // the default is every part not yet uploaded
    let fresh = api.refresh(&token(ALICE), &id, &[], json!({})).await;
    assert_eq!(fresh.status, 200, "{}", fresh.body);
    let ns: Vec<u64> = fresh.body["parts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["n"].as_u64().unwrap())
        .collect();
    assert_eq!(ns, [2, 3]);
    let only = api
        .refresh(&token(ALICE), &id, &[], json!({"parts": [3]}))
        .await;
    assert_eq!(only.body["parts"].as_array().unwrap().len(), 1);

    // single-only fields are refused for multipart and missing parts are named
    let early = api.complete(&token(ALICE), &id, &[], json!({})).await;
    assert_eq!(early.status, 422, "{}", early.body);
    assert!(
        early.pointers().iter().any(|p| p == "/parts"),
        "{}",
        early.body
    );

    let e2 = w
        .put(
            fresh.body["parts"][0]["url"].as_str().unwrap(),
            data[100..200].to_vec(),
        )
        .await;
    let e3 = w
        .put(
            fresh.body["parts"][1]["url"].as_str().unwrap(),
            data[200..].to_vec(),
        )
        .await;
    let done = api
        .complete(
            &token(ALICE),
            &id,
            &[],
            json!({"parts": [{"n": 1, "etag": e1}, {"n": 2, "etag": e2}, {"n": 3, "etag": e3}]}),
        )
        .await;
    assert_eq!(done.status, 200, "{}", done.body);
    assert_eq!(done.body["content_type"], "application/pdf");
    assert_eq!(done.body["size_bytes"], 250);
}

#[tokio::test]
async fn the_download_redirect_points_at_the_store_with_the_disposition() {
    let Some(w) = World::garage().await else {
        return;
    };
    let api = Api::new(&w);
    let task = w.task().await;
    let support::service::Backend::Garage(garage) = &w.backend else {
        unreachable!()
    };
    let endpoint = garage.env.endpoint.clone();

    let report = attach(
        &api,
        &w,
        ALICE,
        &task.reference.to_string(),
        "report.pdf",
        "application/pdf",
        pdf(300),
    )
    .await;
    let logo = attach(
        &api,
        &w,
        ALICE,
        &task.reference.to_string(),
        "logo.png",
        "image/png",
        png(300),
    )
    .await;

    for (file, disposition, content_type, bytes) in [
        (&report, "attachment", "application/pdf", pdf(300)),
        (&logo, "inline", "image/png", png(300)),
    ] {
        let id = file["id"].as_str().unwrap();
        let r = api.content(&token(BOB), id).await;
        assert_eq!(r.status, 302);
        assert_eq!(r.header("cache-control"), NO_STORE);
        assert_eq!(r.header("referrer-policy"), "no-referrer");
        let location = r.header("location");
        assert!(location.starts_with(&endpoint), "{location}");
        let query = query_of(location);
        assert_eq!(query_param(query, "X-Amz-Expires").as_deref(), Some("300"));
        let wanted = query_param(query, "response-content-disposition").unwrap();
        assert!(wanted.starts_with(disposition), "{wanted}");
        // Garage answers the requested headers
        let (got, headers) = w.fetch(location).await;
        assert_eq!(got, bytes);
        let header = |name: &str| headers.iter().find(|(k, _)| k == name).unwrap().1.clone();
        assert!(header("content-disposition").starts_with(disposition));
        assert_eq!(header("content-type"), content_type);
    }
}

#[tokio::test]
async fn a_restricted_download_is_audited_over_rest() {
    let w = World::memory().await;
    let api = Api::new(&w);
    let secret = w.env.restricted_owner(Mod::Tasks, &[ALICE, BOB]).await;
    let open = w.task().await;
    let a = attach(
        &api,
        &w,
        ALICE,
        &secret.reference.to_string(),
        "plan.pdf",
        "application/pdf",
        pdf(40),
    )
    .await;
    let b = attach(
        &api,
        &w,
        ALICE,
        &open.reference.to_string(),
        "plan.pdf",
        "application/pdf",
        pdf(40),
    )
    .await;

    assert_eq!(
        api.content(&token(BOB), a["id"].as_str().unwrap())
            .await
            .status,
        302
    );
    let entries = w.audit("files.download").await;
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].category, "sensitive_read");
    assert_eq!(entries[0].subject_id, Some(secret.id));
    let text = entries[0].details.to_string();
    assert!(
        !text.contains("memory://") && !text.contains("plan.pdf"),
        "{text}"
    );

    assert_eq!(
        api.content(&token(BOB), b["id"].as_str().unwrap())
            .await
            .status,
        302
    );
    assert_eq!(
        w.audit("files.download").await.len(),
        1,
        "an org owner is not audited"
    );
}

// ------------------------------------------------------------------ idempotency (D11)

async fn idempotency_rows(w: &World) -> Vec<(String, i64, Value, usize)> {
    use sqlx::Row;
    sqlx::query(
        "SELECT path, status, response, cardinality(resource_ids) AS n FROM api.idempotency \
         ORDER BY created_at, path",
    )
    .fetch_all(w.pool())
    .await
    .unwrap()
    .iter()
    .map(|r| {
        (
            r.get("path"),
            r.get("status"),
            r.get("response"),
            usize::try_from(r.get::<i32, _>("n")).unwrap(),
        )
    })
    .collect()
}

fn assert_refused_replay(r: &support::http::Reply, completed: u64) {
    assert_eq!((r.status, r.code()), (409, "conflict"), "{}", r.body);
    assert_eq!(r.body["completed_status"], completed);
    assert!(!r.has_header("location"), "no Location on a refused replay");
    let text = r.body.to_string();
    assert!(
        !text.contains("upload_id") && !text.contains("memory://") && !text.contains("content_url"),
        "no stored content: {text}"
    );
}

#[tokio::test]
async fn same_key_retries_of_register_refresh_and_complete_are_conflicts_without_a_stored_body() {
    let w = World::memory().await;
    let api = Api::with_idempotency(&w);
    let task = w.task().await;
    let body = register_body(&task, "a.pdf", "application/pdf", 40);

    let first = api
        .register(&token(ALICE), &[("Idempotency-Key", "reg-1")], body.clone())
        .await;
    assert_eq!(first.status, 201, "{}", first.body);
    let id = first.body["upload_id"].as_str().unwrap().to_owned();
    assert_refused_replay(
        &api.register(&token(ALICE), &[("Idempotency-Key", "reg-1")], body)
            .await,
        201,
    );

    let fresh = api
        .refresh(
            &token(ALICE),
            &id,
            &[("Idempotency-Key", "ref-1")],
            json!({}),
        )
        .await;
    assert_eq!(fresh.status, 200, "{}", fresh.body);
    assert_refused_replay(
        &api.refresh(
            &token(ALICE),
            &id,
            &[("Idempotency-Key", "ref-1")],
            json!({}),
        )
        .await,
        200,
    );

    w.put(first.body["parts"][0]["url"].as_str().unwrap(), pdf(40))
        .await;
    let done = api
        .complete(
            &token(ALICE),
            &id,
            &[("Idempotency-Key", "com-1")],
            json!({}),
        )
        .await;
    assert_eq!(done.status, 200, "{}", done.body);
    assert_refused_replay(
        &api.complete(
            &token(ALICE),
            &id,
            &[("Idempotency-Key", "com-1")],
            json!({}),
        )
        .await,
        200,
    );

    let rows = idempotency_rows(&w).await;
    assert_eq!(rows.len(), 3);
    for (path, status, response, resources) in &rows {
        assert_eq!(response["omitted"], true, "{path}: {response}");
        assert!(response["body"].is_null(), "{path}: {response}");
        assert_eq!(*resources, 0, "{path} declares no resources");
        let text = response.to_string();
        assert!(
            !text.contains("memory://") && !text.contains("parts"),
            "{path}: {text}"
        );
        assert!(*status == 201 || *status == 200);
    }
}

#[tokio::test]
async fn a_retry_stays_a_conflict_after_the_owner_policy_alone_revoked_read() {
    let w = World::memory().await;
    let api = Api::with_idempotency(&w);
    let page = w.env.org_owner(Mod::Notes).await;
    let body = register_body(&page, "n.pdf", "application/pdf", 40);
    let reg = api
        .register(&token(ALICE), &[("Idempotency-Key", "r")], body.clone())
        .await;
    assert_eq!(reg.status, 201, "{}", reg.body);
    let id = reg.body["upload_id"].as_str().unwrap().to_owned();
    let refreshed = api
        .refresh(&token(ALICE), &id, &[("Idempotency-Key", "f")], json!({}))
        .await;
    assert_eq!(refreshed.status, 200, "{}", refreshed.body);
    w.put(reg.body["parts"][0]["url"].as_str().unwrap(), pdf(40))
        .await;
    let done = api
        .complete(&token(ALICE), &id, &[("Idempotency-Key", "c")], json!({}))
        .await;
    assert_eq!(done.status, 200, "{}", done.body);

    // no graph change, no fingerprint change: only the module's policy takes Alice's role away
    w.notes.remove(ALICE);
    assert_eq!(api.file(&token(ALICE), &id).await.status, 403);
    assert_refused_replay(
        &api.complete(&token(ALICE), &id, &[("Idempotency-Key", "c")], json!({}))
            .await,
        200,
    );
    assert_refused_replay(
        &api.register(&token(ALICE), &[("Idempotency-Key", "r")], body)
            .await,
        201,
    );
    assert_refused_replay(
        &api.refresh(&token(ALICE), &id, &[("Idempotency-Key", "f")], json!({}))
            .await,
        200,
    );
}

#[tokio::test]
async fn a_retry_stays_a_conflict_after_the_file_was_erased() {
    let w = World::memory().await;
    let api = Api::with_idempotency(&w);
    let task = w.task().await;
    let body = register_body(&task, "e.pdf", "application/pdf", 40);
    let reg = api
        .register(&token(ALICE), &[("Idempotency-Key", "r")], body.clone())
        .await;
    assert_eq!(reg.status, 201, "{}", reg.body);
    let id = reg.body["upload_id"].as_str().unwrap().to_owned();
    w.put(reg.body["parts"][0]["url"].as_str().unwrap(), pdf(40))
        .await;
    let done = api
        .complete(&token(ALICE), &id, &[("Idempotency-Key", "c")], json!({}))
        .await;
    assert_eq!(done.status, 200, "{}", done.body);

    let report = wrapt_files::FilesPrivacy::new(w.deps.clone())
        .erase_owners(&w.system_cx(), &[task.id])
        .await
        .unwrap();
    assert_eq!(report.erased, 1);
    let gone = api.file(&token(ALICE), &id).await;
    assert_eq!((gone.status, gone.code()), (404, "not_found"));

    assert_refused_replay(
        &api.complete(&token(ALICE), &id, &[("Idempotency-Key", "c")], json!({}))
            .await,
        200,
    );
    assert_refused_replay(
        &api.register(&token(ALICE), &[("Idempotency-Key", "r")], body)
            .await,
        201,
    );
}

#[tokio::test]
async fn the_documented_recovery_after_lost_responses_works() {
    let w = World::memory().await;
    let api = Api::with_idempotency(&w);
    let task = w.task().await;
    let body = register_body(&task, "a.pdf", "application/pdf", 40);

    // the register response is lost: register again with a new key
    let lost = api
        .register(&token(ALICE), &[("Idempotency-Key", "a")], body.clone())
        .await;
    assert_eq!(lost.status, 201);
    let again = api
        .register(&token(ALICE), &[("Idempotency-Key", "b")], body)
        .await;
    assert_eq!(again.status, 201, "{}", again.body);
    assert_ne!(again.body["upload_id"], lost.body["upload_id"]);
    let id = again.body["upload_id"].as_str().unwrap().to_owned();
    w.put(again.body["parts"][0]["url"].as_str().unwrap(), pdf(40))
        .await;

    // the complete response is lost: read the file (upload id == file id) ...
    let done = api
        .complete(&token(ALICE), &id, &[("Idempotency-Key", "c1")], json!({}))
        .await;
    assert_eq!(done.status, 200);
    let read = api.file(&token(ALICE), &id).await;
    assert_eq!(read.status, 200, "{}", read.body);
    assert_eq!(read.body, done.body);
    // ... or complete again with a new key, which answers the same file
    let second = api
        .complete(&token(ALICE), &id, &[("Idempotency-Key", "c2")], json!({}))
        .await;
    assert_eq!(second.status, 200, "{}", second.body);
    assert_eq!(second.body, done.body);
}

// ------------------------------------------------------------------ owner policy, access, input

#[tokio::test]
async fn the_notes_limit_holds_over_the_direct_api() {
    let w = World::memory_with(|c| c.limits = FilesLimits::default()).await;
    let api = Api::new(&w);
    let page = w.env.org_owner(Mod::Notes).await;
    let limit = support::NOTES_LIMIT;
    let ok = api
        .register(
            &token(ALICE),
            &[],
            register_body(&page, "big.bin", "application/octet-stream", limit),
        )
        .await;
    assert_eq!(ok.status, 201, "{}", ok.body);
    assert_eq!(
        ok.body["mode"], "single",
        "100 MiB is the largest single upload"
    );
    let over = api
        .register(
            &token(ALICE),
            &[],
            register_body(&page, "big.bin", "application/octet-stream", limit + 1),
        )
        .await;
    assert_eq!(
        (over.status, over.code()),
        (422, "validation_failed"),
        "{}",
        over.body
    );
    assert_eq!(over.pointers(), ["/size"]);
    // a viewer may read but not upload
    let viewer = api
        .register(
            &token(BOB),
            &[],
            register_body(&page, "x.pdf", "application/pdf", 10),
        )
        .await;
    assert_eq!((viewer.status, viewer.code()), (403, "forbidden"));
}

#[tokio::test]
async fn an_unreadable_owner_is_404_on_every_route() {
    let w = World::memory().await;
    let api = Api::new(&w);
    let secret = w.env.restricted_owner(Mod::Tasks, &[ALICE]).await;
    let owner_ref = secret.reference.to_string();
    let ready = attach(
        &api,
        &w,
        ALICE,
        &owner_ref,
        "a.pdf",
        "application/pdf",
        pdf(40),
    )
    .await;
    let pending = api
        .register(
            &token(ALICE),
            &[],
            register_body(&secret, "b.pdf", "application/pdf", 40),
        )
        .await;
    let ready_id = ready["id"].as_str().unwrap();
    let pending_id = pending.body["upload_id"].as_str().unwrap();

    let results = [
        api.register(
            &token(BOB),
            &[],
            register_body(&secret, "c.pdf", "application/pdf", 40),
        )
        .await,
        api.upload(&token(BOB), pending_id).await,
        api.refresh(&token(BOB), pending_id, &[], json!({})).await,
        api.complete(&token(BOB), pending_id, &[], json!({})).await,
        api.file(&token(BOB), ready_id).await,
        api.content(&token(BOB), ready_id).await,
        api.delete(&token(BOB), ready_id).await,
    ];
    for (i, r) in results.iter().enumerate() {
        assert_eq!(
            (r.status, r.code()),
            (404, "not_found"),
            "route {i}: {}",
            r.body
        );
    }
    // a path that is not a UUID is the same 404
    for r in [
        api.file(&token(ALICE), "nonsense").await,
        api.content(&token(ALICE), "nonsense").await,
        api.upload(&token(ALICE), "nonsense").await,
    ] {
        assert_eq!((r.status, r.code()), (404, "not_found"));
    }
    // the creator still sees everything
    assert_eq!(api.file(&token(ALICE), ready_id).await.status, 200);
}

#[tokio::test]
async fn a_guest_cannot_delete_and_a_scoped_token_follows_the_owner_module() {
    let w = World::memory().await;
    let api = Api::new(&w);
    let shared = w.env.restricted_owner(Mod::Tasks, &[ALICE, GWEN]).await;
    let file = attach(
        &api,
        &w,
        ALICE,
        &shared.reference.to_string(),
        "a.pdf",
        "application/pdf",
        pdf(40),
    )
    .await;
    let id = file["id"].as_str().unwrap();
    assert_eq!(api.file(&token(GWEN), id).await.status, 200);
    let denied = api.delete(&token(GWEN), id).await;
    assert_eq!((denied.status, denied.code()), (403, "forbidden"));
    // tasks:read reads a task's attachment but does not upload one
    assert_eq!(api.file("tok-1-tasks-read", id).await.status, 200);
    let up = api
        .register(
            "tok-1-tasks-read",
            &[],
            register_body(&shared, "b.pdf", "application/pdf", 10),
        )
        .await;
    assert_eq!((up.status, up.code()), (403, "forbidden"));
}

#[tokio::test]
async fn bad_input_is_400_or_422_with_pointers() {
    let w = World::memory().await;
    let api = Api::new(&w);
    let task = w.task().await;
    let mut body = register_body(&task, "a.pdf", "application/pdf", 40);

    body["surprise"] = json!(1);
    let r = api.register(&token(ALICE), &[], body).await;
    assert_eq!((r.status, r.code()), (400, "unknown_field"), "{}", r.body);

    let r = api
        .register(&token(ALICE), &[], json!({"filename": "", "content_type": "nonsense", "size": 5, "purpose": "attachment", "owner_ref": "???"}))
        .await;
    assert_eq!(
        (r.status, r.code()),
        (422, "validation_failed"),
        "{}",
        r.body
    );
    let pointers = r.pointers();
    for p in ["/filename", "/content_type", "/owner_ref"] {
        assert!(pointers.iter().any(|x| x == p), "{p} in {pointers:?}");
    }

    let too_big = api
        .register(
            &token(ALICE),
            &[],
            register_body(
                &task,
                "a.bin",
                "application/octet-stream",
                6 * 1024 * 1024 * 1024,
            ),
        )
        .await;
    assert_eq!((too_big.status, too_big.code()), (422, "validation_failed"));
    assert_eq!(too_big.pointers(), ["/size"]);

    let mut bad_sha = register_body(&task, "a.pdf", "application/pdf", 40);
    bad_sha["sha256"] = json!("ABC");
    let r = api.register(&token(ALICE), &[], bad_sha).await;
    assert_eq!(r.status, 422);
    assert!(r.pointers().iter().any(|p| p == "/sha256"), "{}", r.body);

    let r = api
        .register(&token(ALICE), &[], json!({"filename": "a"}))
        .await;
    assert_eq!(r.status, 400, "a missing member is malformed: {}", r.body);

    let ok = api
        .register(
            &token(ALICE),
            &[],
            register_body(&task, "a.pdf", "application/pdf", 40),
        )
        .await;
    let id = ok.body["upload_id"].as_str().unwrap();
    let r = api
        .refresh(&token(ALICE), id, &[], json!({"parts": [1], "extra": true}))
        .await;
    assert_eq!((r.status, r.code()), (400, "unknown_field"));
    let r = api
        .complete(&token(ALICE), id, &[], json!({"extra": true}))
        .await;
    assert_eq!((r.status, r.code()), (400, "unknown_field"));
    // only an admin could ever hold a file: nothing here is reachable by DAVE's other users
    let _ = (DAVE, ROOT, text(1));
}

#[tokio::test]
async fn without_a_store_every_route_is_503() {
    let w = World::unavailable().await;
    let api = Api::new(&w);
    let task = w.task().await;
    let id = uuid::Uuid::now_v7().to_string();
    let results = [
        api.register(
            &token(ALICE),
            &[],
            register_body(&task, "a.pdf", "application/pdf", 40),
        )
        .await,
        api.upload(&token(ALICE), &id).await,
        api.refresh(&token(ALICE), &id, &[], json!({})).await,
        api.complete(&token(ALICE), &id, &[], json!({})).await,
        api.file(&token(ALICE), &id).await,
        api.content(&token(ALICE), &id).await,
        api.delete(&token(ALICE), &id).await,
    ];
    for (i, r) in results.iter().enumerate() {
        assert_eq!(
            (r.status, r.code()),
            (503, "service_unavailable"),
            "route {i}: {}",
            r.body
        );
    }
}

#[tokio::test]
async fn the_document_names_every_operation_and_their_headers() {
    let w = World::memory().await;
    let api = Api::new(&w);
    let ids = api.spec.operation_ids();
    assert_eq!(
        ids,
        [
            "files_complete_upload",
            "files_create_upload",
            "files_delete",
            "files_get",
            "files_get_content",
            "files_get_upload",
            "files_refresh_upload"
        ]
    );
    assert!(api.spec.declares("POST", support::http::UPLOADS, 201));
    assert!(
        api.spec
            .response_headers("POST", support::http::UPLOADS, 201)
            .contains(&"location".to_owned())
    );
    let content = api
        .spec
        .response_headers("GET", support::http::CONTENT, 302);
    for h in ["location", "cache-control", "referrer-policy"] {
        assert!(content.contains(&h.to_owned()), "{h} in {content:?}");
    }
    assert!(api.spec.declares("DELETE", support::http::FILE, 204));
}

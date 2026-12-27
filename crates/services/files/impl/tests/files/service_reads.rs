//! Reads, downloads, deletes, legal holds, audit and events of the files service (plan task 7).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use support::service::{World, pdf, png, query_of, query_param, register};
use support::{ALICE, BOB, CAROL, DAVE, Entity, GWEN, Mod, ROOT, user};
use uuid::Uuid;
use wrapt_authz::Visibility;
use wrapt_files_api::{FileStatus, FilesError};
use wrapt_graph::Acl;

async fn ready(w: &World, owner: &Entity, name: &str, data: Vec<u8>) -> wrapt_files_api::FileMeta {
    let cx = w.cx(ALICE);
    let t = w
        .svc
        .register_upload(
            &cx,
            register(owner, name, "application/pdf", data.len() as u64),
        )
        .await
        .unwrap();
    w.put_single(&t, data).await;
    w.svc
        .complete_upload(&cx, t.upload_id, vec![])
        .await
        .unwrap()
}

// ------------------------------------------------------------------ visibility

#[tokio::test]
async fn reads_are_not_found_once_the_owner_is_restricted_to_someone_else() {
    let w = World::memory().await;
    let task = w.env.restricted_owner(Mod::Tasks, &[ALICE, BOB]).await;
    let file = ready(&w, &task, "a.pdf", pdf(20)).await;
    let cx = w.cx(BOB);
    assert_eq!(w.svc.get(&cx, file.id).await.unwrap().id, file.id);
    assert_eq!(
        w.svc
            .list_for_owner(&cx, &task.reference)
            .await
            .unwrap()
            .len(),
        1
    );
    w.svc.download_url(&cx, file.id).await.unwrap();
    w.env.restrict_to(&task, &[ALICE]).await;
    assert_eq!(
        w.svc.get(&cx, file.id).await.unwrap_err(),
        FilesError::NotFound
    );
    assert_eq!(
        w.svc
            .list_for_owner(&cx, &task.reference)
            .await
            .unwrap_err(),
        FilesError::NotFound
    );
    assert_eq!(
        w.svc.download_url(&cx, file.id).await.unwrap_err(),
        FilesError::NotFound
    );
    assert_eq!(
        w.svc.delete(&cx, file.id).await.unwrap_err(),
        FilesError::NotFound
    );
    w.svc.get(&w.cx(ALICE), file.id).await.unwrap();
}

#[tokio::test]
async fn reads_are_not_found_once_the_owner_is_deleted() {
    let w = World::memory().await;
    let task = w.task().await;
    let file = ready(&w, &task, "a.pdf", pdf(20)).await;
    w.env.delete(&task).await;
    let cx = w.cx(ALICE);
    assert_eq!(
        w.svc.get(&cx, file.id).await.unwrap_err(),
        FilesError::NotFound
    );
    assert_eq!(
        w.svc
            .list_for_owner(&cx, &task.reference)
            .await
            .unwrap_err(),
        FilesError::NotFound
    );
    assert_eq!(
        w.svc.download_url(&cx, file.id).await.unwrap_err(),
        FilesError::NotFound
    );
}

#[tokio::test]
async fn a_pending_upload_is_visible_to_its_creator_only() {
    let w = World::memory().await;
    let task = w.task().await;
    let t = w
        .svc
        .register_upload(&w.cx(ALICE), register(&task, "a.pdf", "application/pdf", 9))
        .await
        .unwrap();
    w.put_single(&t, pdf(9)).await;
    let bob = w.cx(BOB);
    assert_eq!(
        w.svc.upload(&bob, t.upload_id).await.unwrap_err(),
        FilesError::NotFound
    );
    assert_eq!(
        w.svc.get(&bob, t.upload_id).await.unwrap_err(),
        FilesError::NotFound
    );
    assert_eq!(
        w.svc
            .complete_upload(&bob, t.upload_id, vec![])
            .await
            .unwrap_err(),
        FilesError::NotFound
    );
    assert_eq!(
        w.svc.download_url(&bob, t.upload_id).await.unwrap_err(),
        FilesError::NotFound
    );
    assert!(
        w.svc
            .list_for_owner(&bob, &task.reference)
            .await
            .unwrap()
            .is_empty()
    );
    // not even the creator reads a pending file as a file
    assert_eq!(
        w.svc.get(&w.cx(ALICE), t.upload_id).await.unwrap_err(),
        FilesError::NotFound
    );
    assert_eq!(
        w.svc
            .upload(&w.cx(ALICE), t.upload_id)
            .await
            .unwrap()
            .status,
        FileStatus::Pending
    );
}

#[tokio::test]
async fn an_expired_pending_upload_cannot_be_resumed_refreshed_or_completed() {
    let w = World::memory().await;
    let task = w.task().await;
    let cx = w.cx(ALICE);
    let t = w
        .svc
        .register_upload(&cx, register(&task, "a.pdf", "application/pdf", 9))
        .await
        .unwrap();
    w.put_single(&t, pdf(9)).await;
    w.advance(86_401);
    assert_eq!(
        w.svc.upload(&cx, t.upload_id).await.unwrap_err(),
        FilesError::NotFound
    );
    assert_eq!(
        w.svc
            .refresh_upload(&cx, t.upload_id, None)
            .await
            .unwrap_err(),
        FilesError::NotFound
    );
    assert_eq!(
        w.svc
            .complete_upload(&cx, t.upload_id, vec![])
            .await
            .unwrap_err(),
        FilesError::NotFound
    );
    assert!(w.attempts().await.is_empty());
}

#[tokio::test]
async fn the_owner_policy_gates_reads_and_deletes() {
    let w = World::memory().await;
    let page = w.env.org_owner(Mod::Notes).await;
    let file = ready(&w, &page, "a.pdf", pdf(20)).await;
    // viewer reads, cannot delete; a user without a page role sees nothing
    w.svc.get(&w.cx(BOB), file.id).await.unwrap();
    assert_eq!(
        w.svc.delete(&w.cx(BOB), file.id).await.unwrap_err(),
        FilesError::Forbidden
    );
    assert_eq!(
        w.svc.get(&w.cx(support::ROOT), file.id).await.unwrap_err(),
        FilesError::Forbidden
    );
    // notes limit at register
    let big = register(
        &page,
        "huge.bin",
        "application/octet-stream",
        support::NOTES_LIMIT + 1,
    );
    match w.svc.register_upload(&w.cx(ALICE), big).await.unwrap_err() {
        FilesError::Invalid(errors) => assert_eq!(errors[0].pointer, "/size"),
        other => panic!("{other:?}"),
    }
    // viewers and commenters cannot register
    for n in [BOB, CAROL] {
        let err = w
            .svc
            .register_upload(&w.cx(n), register(&page, "a.pdf", "application/pdf", 3))
            .await
            .unwrap_err();
        assert_eq!(err, FilesError::Forbidden);
    }
    // an editor can; the verified facts reach the policy at complete
    let before = w.notes.upload_checks().len();
    let meta = ready(&w, &page, "b.png", png(33)).await;
    let checks = w.notes.upload_checks();
    assert!(
        checks.len() >= before + 3,
        "register, complete step 1 and step 3"
    );
    let last = checks.last().unwrap();
    assert!(last.verified);
    assert_eq!(last.size, 33);
    assert_eq!(last.content_type, "image/png");
    assert_eq!(meta.content_type, "image/png");
}

// ------------------------------------------------------------------ downloads

#[tokio::test]
async fn a_download_url_lasts_300_seconds_from_the_service_clock() {
    let w = World::memory().await;
    let task = w.task().await;
    let pdf_file = ready(&w, &task, "report.pdf", pdf(20)).await;
    let png_file = ready(&w, &task, "résumé.png", png(20)).await;
    w.advance(10);
    let cx = w.cx(ALICE);
    let url = w.svc.download_url(&cx, pdf_file.id).await.unwrap();
    assert_eq!(
        url.expires_at.as_jiff().as_second(),
        w.now().as_jiff().as_second() + 300
    );
    let q = query_of(&url.url);
    assert_eq!(query_param(q, "X-Amz-Expires").as_deref(), Some("300"));
    assert_eq!(
        query_param(q, "X-Amz-Date"),
        Some(w.now().as_jiff().strftime("%Y%m%dT%H%M%SZ").to_string())
    );
    assert_eq!(
        query_param(q, "response-content-type").as_deref(),
        Some("application/pdf")
    );
    assert_eq!(
        query_param(q, "response-content-disposition").as_deref(),
        Some("attachment; filename=\"report.pdf\"; filename*=UTF-8''report.pdf")
    );
    let url = w.svc.download_url(&cx, png_file.id).await.unwrap();
    let disposition = query_param(query_of(&url.url), "response-content-disposition").unwrap();
    assert!(disposition.starts_with("inline; "), "{disposition}");
    assert!(
        disposition.contains("filename*=UTF-8''r%C3%A9sum%C3%A9.png"),
        "{disposition}"
    );
}

#[tokio::test]
async fn downloads_of_restricted_or_classified_owners_are_audited_without_secrets() {
    let w = World::memory().await;
    let cx = w.cx(ALICE);
    // an org owner: no audit entry
    let org = w.task().await;
    let f0 = ready(&w, &org, "plain.pdf", pdf(20)).await;
    w.svc.download_url(&cx, f0.id).await.unwrap();
    assert!(w.audit("files.download").await.is_empty());
    // a restricted owner: one SensitiveRead entry
    let secret = w.env.restricted_owner(Mod::Tasks, &[ALICE, BOB]).await;
    let f1 = ready(&w, &secret, "secret-plan.pdf", pdf(20)).await;
    let url = w.svc.download_url(&w.cx(BOB), f1.id).await.unwrap();
    let entries = w.audit("files.download").await;
    assert_eq!(entries.len(), 1);
    let e = &entries[0];
    assert_eq!(e.category, "sensitive_read");
    assert_eq!(e.outcome, "success");
    assert_eq!(e.subject_id, Some(secret.id));
    assert_eq!(
        e.subject_ref.as_deref(),
        Some(secret.reference.to_string().as_str())
    );
    let keys: Vec<&str> = e
        .details
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    let mut keys = keys;
    keys.sort_unstable();
    assert_eq!(keys, ["data_class", "file_id", "purpose"]);
    assert_eq!(e.details["file_id"], f1.id.to_string());
    assert_eq!(e.details["purpose"], "attachment");
    assert!(e.details["data_class"].is_null());
    let text = e.details.to_string();
    assert!(
        !text.contains("secret-plan") && !text.contains("memory://") && !text.contains(&url.url)
    );
    // an org owner with a data class is audited too
    let classified = w
        .env
        .owner(
            Mod::Tasks,
            "Fictional revenue sheet",
            Acl {
                visibility: Visibility::Org,
                principals: vec![],
                data_class: Some(wrapt_core::principal::DataClass::Revenue),
            },
        )
        .await;
    let f2 = {
        let t = w
            .svc
            .register_upload(
                &w.cx_for(
                    support::session(ALICE).with_data_classes(
                        [wrapt_core::principal::DataClass::Revenue]
                            .into_iter()
                            .collect(),
                    ),
                ),
                register(&classified, "r.pdf", "application/pdf", 20),
            )
            .await
            .unwrap();
        w.put_single(&t, pdf(20)).await;
        let cx = w.cx_for(
            support::session(ALICE).with_data_classes(
                [wrapt_core::principal::DataClass::Revenue]
                    .into_iter()
                    .collect(),
            ),
        );
        w.svc
            .complete_upload(&cx, t.upload_id, vec![])
            .await
            .unwrap()
    };
    let cx = w.cx_for(
        support::session(ALICE).with_data_classes(
            [wrapt_core::principal::DataClass::Revenue]
                .into_iter()
                .collect(),
        ),
    );
    w.svc.download_url(&cx, f2.id).await.unwrap();
    let entries = w.audit("files.download").await;
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[1].details["data_class"], "revenue");
    // a failed read writes nothing
    assert_eq!(
        w.svc.download_url(&w.cx(GWEN), f1.id).await.unwrap_err(),
        FilesError::NotFound
    );
    assert_eq!(w.audit("files.download").await.len(), 2);
}

// ------------------------------------------------------------------ delete and legal hold

#[tokio::test]
async fn delete_makes_the_file_not_found_and_keeps_the_bytes() {
    let w = World::memory().await;
    let task = w.task().await;
    let file = ready(&w, &task, "a.pdf", pdf(20)).await;
    let key = w.key_of(file.id).await;
    let cx = w.cx(ALICE);
    w.svc.delete(&cx, file.id).await.unwrap();
    assert_eq!(
        w.svc.get(&cx, file.id).await.unwrap_err(),
        FilesError::NotFound
    );
    assert!(
        w.svc
            .list_for_owner(&cx, &task.reference)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        w.svc.download_url(&cx, file.id).await.unwrap_err(),
        FilesError::NotFound
    );
    assert_eq!(
        w.svc.delete(&cx, file.id).await.unwrap_err(),
        FilesError::NotFound
    );
    let (k, status) = w.row(file.id).await;
    assert_eq!((k, status.as_str()), (key.clone(), "deleted"));
    assert!(
        w.exists(&key).await,
        "the bytes stay until the privacy stub schedules them"
    );
    let deleted_at: Option<wrapt_core::Timestamp> =
        sqlx::query_scalar("SELECT deleted_at FROM files.object WHERE id = $1")
            .bind(file.id)
            .fetch_one(w.pool())
            .await
            .unwrap();
    assert_eq!(deleted_at, Some(w.now()));
}

#[tokio::test]
async fn guests_and_non_admin_agents_cannot_delete() {
    let w = World::memory().await;
    let secret = w.env.restricted_owner(Mod::Tasks, &[ALICE, GWEN]).await;
    let file = ready(&w, &secret, "a.pdf", pdf(20)).await;
    assert_eq!(
        w.svc.delete(&w.cx(GWEN), file.id).await.unwrap_err(),
        FilesError::Forbidden
    );
    let agent = support::agent(
        ALICE,
        &["tasks:write"],
        wrapt_core::principal::PolicyMode::Direct,
        &w.env.clock,
    );
    assert_eq!(
        w.svc.delete(&w.cx_for(agent), file.id).await.unwrap_err(),
        FilesError::Forbidden
    );
    w.svc.delete(&w.cx(ALICE), file.id).await.unwrap();
}

#[tokio::test]
async fn a_legal_hold_needs_an_admin_blocks_delete_and_is_audited() {
    let w = World::memory().await;
    let task = w.task().await;
    let file = ready(&w, &task, "a.pdf", pdf(20)).await;
    // not an admin
    assert_eq!(
        w.svc
            .set_legal_hold(&w.cx(ALICE), file.id, true)
            .await
            .unwrap_err(),
        FilesError::Forbidden
    );
    assert!(w.audit("files.legal_hold").await.is_empty());
    // an admin places the hold
    let admin = w.cx(ROOT);
    let held = w.svc.set_legal_hold(&admin, file.id, true).await.unwrap();
    assert!(held.legal_hold);
    assert!(w.svc.get(&w.cx(ALICE), file.id).await.unwrap().legal_hold);
    let entries = w.audit("files.legal_hold").await;
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].category, "security");
    assert_eq!(
        entries[0].details,
        serde_json::json!({"file_id": file.id.to_string(), "hold": true})
    );
    // delete under hold is a conflict
    let err = w.svc.delete(&w.cx(ALICE), file.id).await.unwrap_err();
    assert!(matches!(err, FilesError::Conflict(_)), "{err:?}");
    assert_eq!(w.row(file.id).await.1, "ready");
    // release, then delete works
    let released = w.svc.set_legal_hold(&admin, file.id, false).await.unwrap();
    assert!(!released.legal_hold);
    assert_eq!(
        w.audit("files.legal_hold").await.last().unwrap().details,
        serde_json::json!({"file_id": file.id.to_string(), "hold": false})
    );
    w.svc.delete(&w.cx(ALICE), file.id).await.unwrap();
}

#[tokio::test]
async fn a_hold_is_refused_once_a_purge_claim_committed() {
    let w = World::memory().await;
    let task = w.task().await;
    let file = ready(&w, &task, "a.pdf", pdf(20)).await;
    w.svc.delete(&w.cx(ALICE), file.id).await.unwrap();
    // a hold on a soft-deleted file is fine before the purge claims it
    let admin = w.cx(ROOT);
    w.svc.set_legal_hold(&admin, file.id, true).await.unwrap();
    w.svc.set_legal_hold(&admin, file.id, false).await.unwrap();
    sqlx::query("UPDATE files.object SET purge_claimed_at = now() WHERE id = $1")
        .bind(file.id)
        .execute(w.pool())
        .await
        .unwrap();
    let err = w
        .svc
        .set_legal_hold(&admin, file.id, true)
        .await
        .unwrap_err();
    assert!(matches!(err, FilesError::Conflict(_)), "{err:?}");
    let held: bool = sqlx::query_scalar("SELECT legal_hold FROM files.object WHERE id = $1")
        .bind(file.id)
        .fetch_one(w.pool())
        .await
        .unwrap();
    assert!(!held);
}

#[tokio::test]
async fn a_hold_on_an_unknown_file_is_not_found() {
    let w = World::memory().await;
    assert_eq!(
        w.svc
            .set_legal_hold(&w.cx(ROOT), Uuid::now_v7(), true)
            .await
            .unwrap_err(),
        FilesError::NotFound
    );
}

// ------------------------------------------------------------------ events

#[tokio::test]
async fn files_events_on_a_two_class_owner_carry_both_classes() {
    #[allow(non_upper_case_globals)]
    const CrmPii: wrapt_core::principal::DataClass = wrapt_core::principal::DataClass::CrmPii;
    #[allow(non_upper_case_globals)]
    const Revenue: wrapt_core::principal::DataClass = wrapt_core::principal::DataClass::Revenue;
    let w = World::memory().await;
    let owner = w
        .env
        .owner(
            Mod::Tasks,
            "Fictional two-class owner",
            Acl {
                visibility: Visibility::Org,
                principals: vec![],
                data_class: Some(Revenue),
            },
        )
        .await;
    // The owner's class set, as a multi-class publisher (a thread) stores it.
    sqlx::query("UPDATE graph.entity SET data_classes = ARRAY['revenue', 'crm.pii'] WHERE id = $1")
        .bind(owner.id)
        .execute(w.pool())
        .await
        .unwrap();
    let cx = w
        .cx_for(support::session(ALICE).with_data_classes([Revenue, CrmPii].into_iter().collect()));
    let t = w
        .svc
        .register_upload(&cx, register(&owner, "n.pdf", "application/pdf", 20))
        .await
        .unwrap();
    w.put_single(&t, pdf(20)).await;
    let file = w
        .svc
        .complete_upload(&cx, t.upload_id, vec![])
        .await
        .unwrap();
    w.svc.delete(&cx, file.id).await.unwrap();
    for kind in ["files.file.uploaded", "files.file.removed"] {
        let rows = w.outbox(kind).await;
        assert_eq!(rows.len(), 1, "{kind}");
        assert_eq!(rows[0].acl["data_class"], "revenue", "{kind}");
        assert_eq!(
            rows[0].acl["data_classes"],
            serde_json::json!(["revenue", "crm.pii"]),
            "{kind}"
        );
    }
}

#[tokio::test]
async fn upload_and_removal_are_events_of_the_owner_with_its_acl() {
    let w = World::memory().await;
    let secret = w.env.restricted_owner(Mod::Tasks, &[ALICE, BOB]).await;
    let file = ready(&w, &secret, "report.pdf", pdf(20)).await;
    let rows = w.outbox("files.file.uploaded").await;
    assert_eq!(rows.len(), 1);
    let e = &rows[0];
    assert_eq!(e.subject_ref, secret.reference.to_string());
    assert_eq!(e.subject_id, secret.id);
    assert_eq!(e.subject_version, None);
    assert_eq!(e.payload["file_id"], file.id.to_string());
    assert_eq!(e.payload["owner_ref"], secret.reference.to_string());
    assert_eq!(e.payload["purpose"], "attachment");
    assert_eq!(e.payload["filename"], "report.pdf");
    assert_eq!(e.payload["content_type"], "application/pdf");
    assert_eq!(e.payload["size_bytes"], 20);
    assert_eq!(e.facets, Some(serde_json::json!({"purpose": "attachment"})));
    assert_eq!(e.acl["visibility"], "restricted");
    let mut principals: Vec<String> = e.acl["principals"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_owned())
        .collect();
    principals.sort();
    let mut want = vec![
        user(ALICE).as_uuid().to_string(),
        user(BOB).as_uuid().to_string(),
    ];
    want.sort();
    assert_eq!(principals, want);

    w.svc.delete(&w.cx(ALICE), file.id).await.unwrap();
    let rows = w.outbox("files.file.removed").await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].subject_id, secret.id);
    assert_eq!(rows[0].payload["file_id"], file.id.to_string());
    assert_eq!(rows[0].payload["filename"], "report.pdf");
    assert_eq!(rows[0].payload["owner_ref"], secret.reference.to_string());
    assert_eq!(rows[0].acl["visibility"], "restricted");

    // the activity timeline of the owner
    w.drain().await;
    assert_eq!(
        w.activity(secret.id).await,
        vec![
            "attached `report.pdf`".to_owned(),
            "removed attachment `report.pdf`".to_owned()
        ]
    );
}

#[tokio::test]
async fn failed_and_repeated_completions_emit_nothing_extra() {
    let w = World::memory().await;
    let task = w.task().await;
    let cx = w.cx(ALICE);
    let t = w
        .svc
        .register_upload(&cx, register(&task, "a.pdf", "application/pdf", 20))
        .await
        .unwrap();
    assert!(
        w.svc
            .complete_upload(&cx, t.upload_id, vec![])
            .await
            .is_err()
    );
    w.put_single(&t, pdf(20)).await;
    w.svc
        .complete_upload(&cx, t.upload_id, vec![])
        .await
        .unwrap();
    w.svc
        .complete_upload(&cx, t.upload_id, vec![])
        .await
        .unwrap();
    assert_eq!(w.outbox("files.file.uploaded").await.len(), 1);
    assert!(w.outbox("files.file.removed").await.is_empty());
    let _ = DAVE;
}

#[tokio::test]
async fn content_streams_a_ready_file_to_system_callers_only() {
    use futures_util::StreamExt;
    let w = World::memory().await;
    let owner = w.task().await;
    let data = pdf(40);
    let file = ready(&w, &owner, "a.pdf", data.clone()).await;

    let got = w.svc.content(&w.system_cx(), file.id).await.unwrap();
    assert_eq!(got.meta, file);
    let mut bytes = Vec::new();
    let mut body = got.body;
    while let Some(chunk) = body.next().await {
        bytes.extend_from_slice(&chunk.unwrap());
    }
    assert_eq!(bytes, data);

    for who in [ALICE, ROOT] {
        assert_eq!(
            w.svc.content(&w.cx(who), file.id).await.unwrap_err(),
            FilesError::Forbidden
        );
    }
    assert_eq!(
        w.svc
            .content(&w.system_cx(), Uuid::now_v7())
            .await
            .unwrap_err(),
        FilesError::NotFound
    );
    w.svc.delete(&w.cx(ALICE), file.id).await.unwrap();
    assert_eq!(
        w.svc.content(&w.system_cx(), file.id).await.unwrap_err(),
        FilesError::NotFound
    );
}

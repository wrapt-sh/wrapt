//! Wire shapes, error mapping and constants of the files contract (ADR-0014, plan D1, D3, D6, D10).

use serde_json::json;
use uuid::Uuid;
use wrapt_core::{ErrorCode, HasErrorCode};
use wrapt_files_api::{
    ATTACHMENT_LIMIT_BYTES, AttachmentAction, BaseRules, CompleteUpload, CompletedPart,
    DOWNLOAD_TTL_S, DownloadUrl, FileMeta, FileRemovedV1, FileStatus, FileUploadedV1, FilesError,
    LARGE_PART_SIZE_BYTES, LARGE_UPLOAD_THRESHOLD_BYTES, PART_SIZE_BYTES, PolicyDenial, Purpose,
    RefreshUpload, RegisterUpload, SINGLE_UPLOAD_LIMIT_BYTES, UPLOAD_URL_TTL_S, UploadFacts,
    UploadMode, UploadState, UploadTicket, UploadedPart,
};

const MIB: u64 = 1024 * 1024;
const GIB: u64 = 1024 * MIB;

#[test]
fn constants_equal_adr_0014() {
    assert_eq!(SINGLE_UPLOAD_LIMIT_BYTES, 104_857_600);
    assert_eq!(SINGLE_UPLOAD_LIMIT_BYTES, 100 * MIB);
    assert_eq!(PART_SIZE_BYTES, 16_777_216);
    assert_eq!(PART_SIZE_BYTES, 16 * MIB);
    assert_eq!(LARGE_PART_SIZE_BYTES, 64 * MIB);
    assert_eq!(LARGE_UPLOAD_THRESHOLD_BYTES, 10 * GIB);
    assert_eq!(ATTACHMENT_LIMIT_BYTES, 5_368_709_120);
    assert_eq!(ATTACHMENT_LIMIT_BYTES, 5 * GIB);
    assert_eq!(DOWNLOAD_TTL_S, 300);
    assert_eq!(UPLOAD_URL_TTL_S, 3600);
}

#[test]
fn enums_use_snake_case_wire_names() {
    assert_eq!(
        serde_json::to_value(Purpose::Attachment).unwrap(),
        json!("attachment")
    );
    assert_eq!(
        serde_json::to_value(Purpose::Image).unwrap(),
        json!("image")
    );
    assert_eq!(
        serde_json::to_value(UploadMode::Single).unwrap(),
        json!("single")
    );
    assert_eq!(
        serde_json::to_value(UploadMode::Multipart).unwrap(),
        json!("multipart")
    );
    for (s, wire) in [
        (FileStatus::Pending, "pending"),
        (FileStatus::Ready, "ready"),
        (FileStatus::Quarantined, "quarantined"),
        (FileStatus::Deleted, "deleted"),
    ] {
        assert_eq!(serde_json::to_value(s).unwrap(), json!(wire));
        assert_eq!(s.as_str(), wire);
        assert_eq!(FileStatus::parse(wire), Some(s));
    }
    assert_eq!(Purpose::Image.as_str(), "image");
    assert_eq!(Purpose::parse("attachment"), Some(Purpose::Attachment));
    assert_eq!(Purpose::parse("export"), None);
    assert_eq!(UploadMode::Multipart.as_str(), "multipart");
    assert_eq!(UploadMode::parse("single"), Some(UploadMode::Single));
}

#[test]
fn register_upload_round_trips_and_refuses_unknown_fields() {
    let body = json!({
        "filename": "report.pdf", "content_type": "application/pdf", "size": 1234,
        "sha256": "ab".repeat(32), "purpose": "attachment", "owner_ref": "T-1"
    });
    let req: RegisterUpload = serde_json::from_value(body.clone()).unwrap();
    assert_eq!(req.size, 1234);
    assert_eq!(req.purpose, Purpose::Attachment);
    assert_eq!(req.owner_ref, "T-1");
    assert_eq!(serde_json::to_value(&req).unwrap(), body);

    let no_sha = json!({"filename": "a", "content_type": "text/plain", "size": 1,
        "purpose": "image", "owner_ref": "T-1"});
    let req: RegisterUpload = serde_json::from_value(no_sha).unwrap();
    assert_eq!(req.sha256, None);

    let mut extra = body;
    extra["surprise"] = json!(1);
    assert!(serde_json::from_value::<RegisterUpload>(extra).is_err());
}

#[test]
fn ticket_state_and_urls_have_documented_members() {
    let id = Uuid::now_v7();
    let ticket = UploadTicket {
        upload_id: id,
        mode: UploadMode::Single,
        part_size: 5,
        parts: vec![wrapt_files_api::PartUrl {
            n: 1,
            url: "https://s3.example/x".into(),
        }],
        expires_at: "2026-10-24T12:00:00Z".parse().unwrap(),
    };
    let v = serde_json::to_value(&ticket).unwrap();
    assert_eq!(v["upload_id"], json!(id.to_string()));
    assert_eq!(v["mode"], json!("single"));
    assert_eq!(
        v["parts"][0],
        json!({"n": 1, "url": "https://s3.example/x"})
    );
    assert_eq!(v["expires_at"], json!("2026-10-24T12:00:00Z"));
    assert_eq!(serde_json::from_value::<UploadTicket>(v).unwrap(), ticket);

    let state = UploadState {
        upload_id: id,
        file_id: id,
        mode: UploadMode::Multipart,
        status: FileStatus::Pending,
        part_size: 16 * MIB,
        part_count: 7,
        uploaded_parts: vec![UploadedPart {
            n: 1,
            etag: "\"e1\"".into(),
            size: 16 * MIB,
        }],
        expires_at: "2026-10-25T00:00:00Z".parse().unwrap(),
    };
    let v = serde_json::to_value(&state).unwrap();
    assert_eq!(v["file_id"], v["upload_id"]);
    assert_eq!(v["status"], json!("pending"));
    assert_eq!(v["uploaded_parts"][0]["etag"], json!("\"e1\""));
    assert_eq!(serde_json::from_value::<UploadState>(v).unwrap(), state);
}

#[test]
fn refresh_and_complete_bodies() {
    let r: RefreshUpload = serde_json::from_value(json!({})).unwrap();
    assert_eq!(r.parts, None);
    let r: RefreshUpload = serde_json::from_value(json!({"parts": [3, 4]})).unwrap();
    assert_eq!(r.parts, Some(vec![3, 4]));
    assert!(serde_json::from_value::<RefreshUpload>(json!({"parts": [1], "x": 1})).is_err());

    let c: CompleteUpload = serde_json::from_value(json!({})).unwrap();
    assert_eq!(c.parts, None);
    let c: CompleteUpload =
        serde_json::from_value(json!({"parts": [{"n": 1, "etag": "\"a\""}]})).unwrap();
    assert_eq!(
        c.parts,
        Some(vec![CompletedPart {
            n: 1,
            etag: "\"a\"".into()
        }])
    );
}

#[test]
fn file_meta_wire_names() {
    let id = Uuid::now_v7();
    let by = Uuid::now_v7();
    let meta = FileMeta {
        id,
        owner_ref: "T-1".into(),
        purpose: Purpose::Attachment,
        filename: "report.pdf".into(),
        content_type: "application/pdf".into(),
        size_bytes: 10,
        sha256: Some("00".repeat(32)),
        status: FileStatus::Ready,
        legal_hold: false,
        created_at: "2026-10-24T12:00:00Z".parse().unwrap(),
        created_by: by,
        agent_ref: None,
        content_url: format!("/api/v1/files/{id}/content"),
    };
    let v = serde_json::to_value(&meta).unwrap();
    for key in [
        "id",
        "owner_ref",
        "purpose",
        "filename",
        "content_type",
        "size_bytes",
        "sha256",
        "status",
        "legal_hold",
        "created_at",
        "created_by",
        "agent_ref",
        "content_url",
    ] {
        assert!(v.get(key).is_some(), "missing {key}");
    }
    assert_eq!(v["agent_ref"], json!(null));
    assert_eq!(serde_json::from_value::<FileMeta>(v).unwrap(), meta);

    let dl = DownloadUrl {
        url: "https://s3.example/g".into(),
        expires_at: "2026-10-24T12:05:00Z".parse().unwrap(),
    };
    assert_eq!(
        serde_json::to_value(&dl).unwrap()["url"],
        json!("https://s3.example/g")
    );
}

#[test]
fn event_payloads_round_trip_and_have_schemas() {
    let id = Uuid::now_v7();
    let up = FileUploadedV1 {
        file_id: id,
        owner_ref: "T-1".into(),
        purpose: Purpose::Image,
        filename: "a.png".into(),
        content_type: "image/png".into(),
        size_bytes: 3,
    };
    let v = serde_json::to_value(&up).unwrap();
    assert_eq!(v["file_id"], json!(id.to_string()));
    assert_eq!(v["purpose"], json!("image"));
    assert_eq!(serde_json::from_value::<FileUploadedV1>(v).unwrap(), up);

    let rm = FileRemovedV1 {
        file_id: id,
        owner_ref: "T-1".into(),
        filename: "a.png".into(),
    };
    assert_eq!(
        serde_json::from_value::<FileRemovedV1>(serde_json::to_value(&rm).unwrap()).unwrap(),
        rm
    );

    let schema = schemars::schema_for!(FileUploadedV1);
    let s = serde_json::to_value(&schema).unwrap();
    assert_eq!(s["properties"]["file_id"]["type"], json!("string"));
    let _ = schemars::schema_for!(FileRemovedV1);
}

#[test]
fn files_error_maps_to_existing_codes() {
    assert_eq!(FilesError::NotFound.error_code(), ErrorCode::NotFound);
    assert_eq!(FilesError::Forbidden.error_code(), ErrorCode::Forbidden);
    assert_eq!(
        FilesError::Conflict("legal hold".into()).error_code(),
        ErrorCode::Conflict
    );
    assert_eq!(
        FilesError::Invalid(vec![]).error_code(),
        ErrorCode::ValidationFailed
    );
    assert_eq!(
        FilesError::Unavailable.error_code(),
        ErrorCode::ServiceUnavailable
    );
    assert_eq!(FilesError::Unavailable.error_code().status(), 503);
    assert_eq!(FilesError::Internal.error_code(), ErrorCode::Internal);
    assert_eq!(FilesError::Internal.error_code().status(), 500);
    assert!(
        FilesError::Conflict("legal hold".into())
            .to_string()
            .contains("legal hold")
    );
}

#[test]
fn policy_denial_maps_to_404_403_422() {
    assert_eq!(PolicyDenial::NotFound.error_code().status(), 404);
    assert_eq!(PolicyDenial::Forbidden.error_code().status(), 403);
    let invalid = PolicyDenial::Invalid {
        pointer: "/size".into(),
        message: "too big".into(),
    };
    assert_eq!(invalid.error_code().status(), 422);
    assert_eq!(invalid.error_code(), ErrorCode::ValidationFailed);

    assert_eq!(
        FilesError::from(PolicyDenial::NotFound),
        FilesError::NotFound
    );
    assert_eq!(
        FilesError::from(PolicyDenial::Forbidden),
        FilesError::Forbidden
    );
    match FilesError::from(invalid) {
        FilesError::Invalid(errors) => {
            assert_eq!(errors.len(), 1);
            assert_eq!(errors[0].pointer, "/size");
            assert_eq!(errors[0].message, "too big");
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn base_rules_accepts_everything() {
    use wrapt_files_api::{AttachmentPolicy, Owner};
    let owner = Owner {
        id: Uuid::now_v7(),
        reference: "T-1".parse().unwrap(),
        module: "tasks".into(),
        visibility: wrapt_authz::Visibility::Org,
        acl_principals: vec![],
        data_class: None,
    };
    let cx = wrapt_core::Ctx::system(
        "files-test",
        std::sync::Arc::new(wrapt_core::time::SystemClock),
    );
    let facts = UploadFacts {
        purpose: Purpose::Attachment,
        size: 1,
        content_type: "text/plain".into(),
        filename: "a.txt".into(),
        verified: false,
    };
    for action in [
        AttachmentAction::Read,
        AttachmentAction::Upload(facts),
        AttachmentAction::Delete,
    ] {
        assert_eq!(block_on(BaseRules.authorize(&cx, &owner, action)), Ok(()));
    }
}

/// Polls a future to completion on the current thread (the contract crate has no runtime).
fn block_on<F: std::future::Future>(fut: F) -> F::Output {
    use std::task::{Context, Poll, Waker};
    let mut cx = Context::from_waker(Waker::noop());
    let mut fut = std::pin::pin!(fut);
    loop {
        if let Poll::Ready(v) = fut.as_mut().poll(&mut cx) {
            return v;
        }
    }
}

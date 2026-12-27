//! The export download (plan D12): rows the downloading admin cannot read are withheld
//! and counted, never named.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::json;
use support::{ADMIN2, World, builder};
use uuid::Uuid;
use wrapt_core::principal::DataClass;
use wrapt_privacy::PrivacyAdminError;
use wrapt_privacy_api::{ExportRow, Phase, RequestType, RowAcl, RowVisibility};

fn row(marker: &str, acl: Option<RowAcl>) -> ExportRow {
    ExportRow {
        acl,
        data: json!({"marker": marker}),
    }
}

fn org(classes: &[DataClass]) -> RowAcl {
    RowAcl {
        visibility: RowVisibility::Org,
        principals: Vec::new(),
        data_classes: classes.to_vec(),
        entity_id: None,
    }
}

fn restricted(to: &[Uuid], classes: &[DataClass]) -> RowAcl {
    RowAcl {
        visibility: RowVisibility::Restricted,
        principals: to.to_vec(),
        data_classes: classes.to_vec(),
        entity_id: None,
    }
}

/// An assembled access export with five rows of different strictness.
async fn exported() -> (World, Uuid) {
    let (b, alpha) = builder().module("alpha", Phase::Source);
    let (b, beta) = b.module("beta", Phase::Source);
    let w = b.build().await;
    alpha.exports(vec![
        row("personal-plain", None),
        row("org-plain", Some(org(&[]))),
        row(
            "restricted-secret",
            Some(restricted(&[ADMIN2.as_uuid()], &[])),
        ),
        row("revenue-secret", Some(org(&[DataClass::Revenue]))),
        row(
            "restricted-revenue-secret",
            Some(restricted(&[ADMIN2.as_uuid()], &[DataClass::Revenue])),
        ),
    ]);
    beta.exports(vec![row(
        "beta-revenue-secret",
        Some(org(&[DataClass::Revenue])),
    )]);
    let request = w.verified(RequestType::Access).await;
    w.drain().await;
    assert_eq!(w.status(request.id).await, "completed");
    (w, request.id)
}

fn markers(d: &wrapt_privacy_api::ExportDownload, module: &str) -> Vec<String> {
    d.modules
        .iter()
        .filter(|m| m.module == module)
        .flat_map(|m| m.sections.iter())
        .flat_map(|s| s.rows.iter())
        .map(|r| r.data["marker"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn an_admin_outside_the_acl_and_without_the_class_gets_those_rows_withheld() {
    let (w, id) = exported().await;
    let d = w.privacy.export(&w.admin(), id).await.unwrap();
    assert_eq!(markers(&d, "alpha"), ["personal-plain", "org-plain"]);
    assert!(markers(&d, "beta").is_empty());
    let withheld: Vec<(String, String, String, u64)> = d
        .withheld
        .iter()
        .map(|x| {
            (
                x.module.clone(),
                x.store.clone(),
                x.requirement.clone(),
                x.count,
            )
        })
        .collect();
    assert_eq!(
        withheld,
        vec![
            (
                "alpha".to_owned(),
                "alpha.items".to_owned(),
                "acl".to_owned(),
                2
            ),
            (
                "alpha".to_owned(),
                "alpha.items".to_owned(),
                "dc:revenue".to_owned(),
                1
            ),
            (
                "beta".to_owned(),
                "beta.items".to_owned(),
                "dc:revenue".to_owned(),
                1
            ),
        ]
    );
    // Withheld rows are never named: no ref, no content, no marker in the response.
    let text = serde_json::to_string(&d).unwrap();
    assert!(!text.contains("secret"), "{text}");
    assert_eq!(d.request_id, id);
}

#[tokio::test]
async fn an_admin_who_is_listed_and_holds_the_class_gets_every_row() {
    let (w, id) = exported().await;
    let cx = w.admin_with(ADMIN2, &[DataClass::Revenue]);
    let d = w.privacy.export(&cx, id).await.unwrap();
    assert_eq!(markers(&d, "alpha").len(), 5);
    assert_eq!(markers(&d, "beta"), ["beta-revenue-secret"]);
    assert!(d.withheld.is_empty());
}

#[tokio::test]
async fn a_listed_admin_without_the_class_loses_only_the_class_rows() {
    let (w, id) = exported().await;
    let d = w
        .privacy
        .export(&w.admin_with(ADMIN2, &[]), id)
        .await
        .unwrap();
    assert_eq!(
        markers(&d, "alpha"),
        ["personal-plain", "org-plain", "restricted-secret"]
    );
    let reqs: Vec<(&str, u64)> = d
        .withheld
        .iter()
        .map(|x| (x.requirement.as_str(), x.count))
        .collect();
    assert_eq!(reqs, [("dc:revenue", 2), ("dc:revenue", 1)]);
}

#[tokio::test]
async fn a_member_an_agent_and_a_stale_session_cannot_download() {
    let (w, id) = exported().await;
    for cx in [w.member(), w.guest(), w.agent()] {
        assert_eq!(
            w.privacy.export(&cx, id).await.unwrap_err(),
            PrivacyAdminError::Forbidden
        );
    }
    assert_eq!(
        w.privacy.export(&w.admin_stale(), id).await.unwrap_err(),
        PrivacyAdminError::StepUpRequired
    );
    assert_eq!(
        w.privacy.export(&w.pat(), id).await.unwrap_err(),
        PrivacyAdminError::StepUpRequired
    );
}

#[tokio::test]
async fn a_download_is_audited_as_a_sensitive_read_with_counts_only() {
    let (w, id) = exported().await;
    w.privacy.export(&w.admin(), id).await.unwrap();
    assert_eq!(
        w.audit_actions("privacy.export.download").await,
        vec![(
            "sensitive_read".to_owned(),
            "privacy.export.download".to_owned()
        )]
    );
    let details: serde_json::Value = sqlx::query_scalar(
        "SELECT details FROM audit.entry WHERE action = 'privacy.export.download'",
    )
    .fetch_one(w.test.admin())
    .await
    .unwrap();
    assert_eq!(details["rows"], 2);
    assert_eq!(details["withheld"], 4);
    assert!(!details.to_string().contains("secret"));
}

#[tokio::test]
async fn the_export_is_not_ready_before_assembly_and_gone_after_seven_days() {
    let (b, alpha) = builder().module("alpha", Phase::Source);
    let w = b.build().await;
    alpha.exports_plain(1);
    let request = w.verified(RequestType::Access).await;
    assert_eq!(
        w.privacy.export(&w.admin(), request.id).await.unwrap_err(),
        PrivacyAdminError::ExportNotReady
    );
    w.drain().await;
    assert!(w.privacy.export(&w.admin(), request.id).await.is_ok());
    w.advance_days(7);
    assert_eq!(
        w.privacy.export(&w.admin(), request.id).await.unwrap_err(),
        PrivacyAdminError::ExportExpired
    );
    assert_eq!(
        w.privacy
            .export(&w.admin(), Uuid::now_v7())
            .await
            .unwrap_err(),
        PrivacyAdminError::NotFound
    );
}

/// An access export with one row that needs two data classes (a multi-class entity, ADR-0009).
async fn two_class_export() -> (World, Uuid) {
    let (b, alpha) = builder().module("alpha", Phase::Source);
    let w = b.build().await;
    alpha.exports(vec![
        row("plain", Some(org(&[]))),
        row(
            "two-class",
            Some(org(&[DataClass::Revenue, DataClass::CrmPii])),
        ),
    ]);
    let request = w.verified(RequestType::Access).await;
    w.drain().await;
    (w, request.id)
}

#[tokio::test]
async fn a_row_with_two_classes_is_withheld_from_an_admin_who_holds_only_one() {
    let (w, id) = two_class_export().await;
    for (held, missing) in [
        (DataClass::Revenue, "dc:crm.pii"),
        (DataClass::CrmPii, "dc:revenue"),
    ] {
        let d = w
            .privacy
            .export(&w.admin_with(ADMIN2, &[held]), id)
            .await
            .unwrap();
        assert_eq!(markers(&d, "alpha"), ["plain"], "holding {held}");
        let reqs: Vec<(&str, u64)> = d
            .withheld
            .iter()
            .map(|x| (x.requirement.as_str(), x.count))
            .collect();
        assert_eq!(reqs, [(missing, 1)], "holding {held}");
    }
}

#[tokio::test]
async fn a_row_with_two_classes_is_readable_by_an_admin_who_holds_both() {
    let (w, id) = two_class_export().await;
    let cx = w.admin_with(ADMIN2, &[DataClass::Revenue, DataClass::CrmPii]);
    let d = w.privacy.export(&cx, id).await.unwrap();
    assert_eq!(markers(&d, "alpha"), ["plain", "two-class"]);
    assert!(d.withheld.is_empty());
}

/// An access export whose one row comes from a real graph entity that is org-visible and
/// classless when the export is assembled; also a row with no entity.
async fn entity_export() -> (World, Uuid, Uuid) {
    let (b, alpha) = builder().module("alpha", Phase::Source);
    let w = b.build().await;
    let (entity, _) = w.entity().await;
    let mut acl = org(&[]);
    acl.entity_id = Some(entity);
    alpha.exports(vec![
        row("from-entity", Some(acl)),
        row("no-entity", Some(org(&[]))),
    ]);
    let request = w.verified(RequestType::Access).await;
    w.drain().await;
    assert_eq!(w.status(request.id).await, "completed");
    (w, request.id, entity)
}

fn withheld(d: &wrapt_privacy_api::ExportDownload) -> Vec<(String, u64)> {
    d.withheld
        .iter()
        .map(|x| (x.requirement.clone(), x.count))
        .collect()
}

#[tokio::test]
async fn an_unchanged_entity_is_still_exported() {
    let (w, id, _) = entity_export().await;
    let d = w.privacy.export(&w.admin(), id).await.unwrap();
    assert_eq!(markers(&d, "alpha"), ["from-entity", "no-entity"]);
    assert!(d.withheld.is_empty());
}

#[tokio::test]
async fn an_entity_restricted_after_assembly_is_withheld_at_download() {
    let (w, id, entity) = entity_export().await;
    sqlx::query(
        "UPDATE graph.entity SET visibility = 'restricted', acl_principals = '{}' WHERE id = $1",
    )
    .bind(entity)
    .execute(w.test.admin())
    .await
    .unwrap();
    let d = w.privacy.export(&w.admin(), id).await.unwrap();
    assert_eq!(markers(&d, "alpha"), ["no-entity"]);
    assert_eq!(withheld(&d), [("acl".to_owned(), 1)]);
}

#[tokio::test]
async fn an_entity_that_gains_a_class_the_admin_lacks_is_withheld_with_that_class() {
    let (w, id, entity) = entity_export().await;
    sqlx::query("UPDATE graph.entity SET data_classes = ARRAY['revenue'] WHERE id = $1")
        .bind(entity)
        .execute(w.test.admin())
        .await
        .unwrap();
    let d = w.privacy.export(&w.admin(), id).await.unwrap();
    assert_eq!(markers(&d, "alpha"), ["no-entity"]);
    assert_eq!(withheld(&d), [("dc:revenue".to_owned(), 1)]);
    // An admin holding the class still reads it.
    let cx = w.admin_with(ADMIN2, &[DataClass::Revenue]);
    let d = w.privacy.export(&cx, id).await.unwrap();
    assert_eq!(markers(&d, "alpha"), ["from-entity", "no-entity"]);
}

#[tokio::test]
async fn a_deleted_entity_is_withheld_at_download() {
    let (w, id, entity) = entity_export().await;
    let cx = wrapt_core::Ctx::system("test", w.clock.clone());
    let mut tx = wrapt_db::Tx::begin(&w.db, wrapt_db::Schema::new("fx_widgets"), &cx)
        .await
        .unwrap();
    w.graph.delete(&mut tx, entity).await.unwrap();
    tx.commit().await.unwrap();
    let d = w.privacy.export(&w.admin(), id).await.unwrap();
    assert_eq!(markers(&d, "alpha"), ["no-entity"]);
    assert_eq!(withheld(&d), [("acl".to_owned(), 1)]);
}

#[tokio::test]
async fn an_entity_removed_from_the_graph_is_withheld_at_download() {
    let (w, id, entity) = entity_export().await;
    sqlx::query("UPDATE graph.entity SET state = 'purged' WHERE id = $1")
        .bind(entity)
        .execute(w.test.admin())
        .await
        .unwrap();
    let d = w.privacy.export(&w.admin(), id).await.unwrap();
    assert_eq!(markers(&d, "alpha"), ["no-entity"]);
    assert_eq!(withheld(&d), [("acl".to_owned(), 1)]);
}

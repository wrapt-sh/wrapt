//! Reports, holds and consent types.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use serde_json::json;
use uuid::Uuid;
use wrapt_core::principal::DataClass;
use wrapt_privacy_api::{
    ConsentPurpose, ConsentState, Cutoffs, EraseAction, EraseReport, ExpireReport, ExportRow,
    LegalHolds, PrivacyCtx, RowAcl, RowVisibility,
};

#[test]
fn erase_report_sums_and_merges() {
    let mut a = EraseReport::new();
    a.add("tasks.task", EraseAction::Redacted, 2);
    a.add("tasks.task", EraseAction::Redacted, 3);
    a.add("tasks.sub", EraseAction::Deleted, 0);
    a.add(
        "audit.entry",
        EraseAction::Retained {
            reason: "legitimate interest".into(),
        },
        4,
    );
    a.add_pending("files.file", 1, None);
    assert_eq!(a.entries.len(), 2);
    assert_eq!(a.total_changed(), 5);
    assert_eq!(a.total_retained(), 4);
    assert!(a.has_pending());

    let mut b = EraseReport::new();
    b.add("tasks.task", EraseAction::Redacted, 1);
    b.add("notes.page", EraseAction::Deleted, 7);
    a.merge(b);
    assert_eq!(a.total_changed(), 13);
    assert!(!a.has_pending(), "the later run supersedes pending");
}

#[test]
fn expire_report_sums_per_rule_and_store() {
    let mut r = ExpireReport::new();
    r.add("shell.inbox_done", "shell.inbox_item", 2);
    r.add("shell.inbox_done", "shell.inbox_item", 3);
    r.add("shell.delivery", "shell.delivery", 0);
    assert_eq!(r.entries.len(), 2);
    assert_eq!(r.total_deleted(), 5);
}

#[test]
fn reports_round_trip_as_json() {
    let mut e = EraseReport::new();
    e.add(
        "a.b",
        EraseAction::Retained {
            reason: "legal hold".into(),
        },
        1,
    );
    e.add_pending(
        "files.file",
        2,
        Some("2026-10-27T00:00:00Z".parse().unwrap()),
    );
    let v = serde_json::to_value(&e).unwrap();
    assert_eq!(
        v["entries"][0]["action"],
        json!({"kind": "retained", "reason": "legal hold"})
    );
    assert_eq!(serde_json::from_value::<EraseReport>(v).unwrap(), e);

    let c = Cutoffs {
        now: "2026-10-27T00:00:00Z".parse().unwrap(),
        before: [(
            "tasks.trash".to_owned(),
            "2026-09-27T00:00:00Z".parse().unwrap(),
        )]
        .into(),
        holds: LegalHolds::new([Uuid::from_u128(1)]),
    };
    assert_eq!(
        c.cutoff("tasks.trash"),
        Some("2026-09-27T00:00:00Z".parse().unwrap())
    );
    assert_eq!(c.cutoff("x"), None);
    let v = serde_json::to_value(&c).unwrap();
    assert_eq!(serde_json::from_value::<Cutoffs>(v).unwrap(), c);

    let row = ExportRow {
        acl: Some(RowAcl {
            visibility: RowVisibility::Restricted,
            principals: vec![Uuid::from_u128(2)],
            data_classes: vec![DataClass::CrmPii],
            entity_id: Some(Uuid::from_u128(3)),
        }),
        data: json!({"k": 1}),
    };
    let v = serde_json::to_value(&row).unwrap();
    assert_eq!(v["acl"]["data_classes"], json!(["crm.pii"]));
    assert_eq!(serde_json::from_value::<ExportRow>(v).unwrap(), row);
}

#[test]
fn legal_holds_snapshot() {
    let (a, b, c) = (Uuid::from_u128(1), Uuid::from_u128(2), Uuid::from_u128(3));
    let h = LegalHolds::new([a, c]);
    assert!(h.is_held(a));
    assert!(!h.is_held(b));
    assert_eq!(h.held_among(&[c, b, a]), vec![c, a]);
    assert!(LegalHolds::empty().is_empty());
    assert_eq!(h.len(), 2);
}

#[test]
fn privacy_ctx_is_a_named_system_context() {
    let clock: std::sync::Arc<dyn wrapt_core::time::Clock> =
        std::sync::Arc::new(wrapt_core::time::SystemClock);
    let cx = PrivacyCtx::system("tasks", clock, LegalHolds::empty(), None);
    assert!(cx.ctx.principal().is_system());
    assert!(format!("{:?}", cx.ctx.actor()).contains("privacy.tasks"));
}

#[test]
fn consent_enums_round_trip() {
    for p in [
        ConsentPurpose::MeetingRecording,
        ConsentPurpose::Marketing,
        ConsentPurpose::Enrichment,
        ConsentPurpose::MailSend,
    ] {
        assert_eq!(ConsentPurpose::parse(p.as_str()), Some(p));
    }
    for s in [
        ConsentState::NoticeGiven,
        ConsentState::Granted,
        ConsentState::Denied,
        ConsentState::Withdrawn,
        ConsentState::Objected,
    ] {
        assert_eq!(ConsentState::parse(s.as_str()), Some(s));
        assert_eq!(serde_json::to_value(s).unwrap(), json!(s.as_str()));
    }
}

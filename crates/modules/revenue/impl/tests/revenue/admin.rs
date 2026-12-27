//! The configuration services (plan DT7c D17, D12a, task I2): seat settings, price and MRR
//! overrides, exclusions, segments and the methodology. The MRR override tests need
//! `WRAPT_TEST_CLICKHOUSE_*` (the subscription must exist in `revenue_raw`).

use serde_json::json;
use uuid::Uuid;
use wrapt_core::Timestamp;
#[allow(non_upper_case_globals)]
const Revenue: wrapt_core::principal::DataClass = wrapt_core::principal::DataClass::Revenue;
use wrapt_revenue::raw::Table;
use wrapt_revenue_api::{
    ConfigQuery, CreateExclusion, CreateMrrOverride, CreatePriceOverride, CreateSegment,
    ExclusionPatch, MrrOverridePatch, PriceOverridePatch, RecordMethodologyChange, RevenueConfig,
    RevenueError, SeatSettingsPatch, SegmentFilter, SegmentPatch,
};

use crate::mapping::put;
use crate::support::{World, admin, agent, guest, member};

fn at(text: &str) -> Timestamp {
    text.parse::<Timestamp>().unwrap()
}

async fn world() -> World {
    let w = World::new().await;
    w.gate(true).await;
    w
}

async fn dirty(w: &World) -> bool {
    sqlx::query_scalar::<_, bool>("SELECT dirty_since IS NOT NULL FROM revenue.build_state")
        .fetch_one(w.test.admin())
        .await
        .unwrap()
}

async fn clean(w: &World) {
    sqlx::query("UPDATE revenue.build_state SET dirty_since = NULL")
        .execute(w.test.admin())
        .await
        .unwrap();
}

async fn pushes(w: &World, table: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM jobs.job WHERE kind = 'revenue.dict_push' AND unique_key = $1",
    )
    .bind(format!("dict_push:{table}"))
    .fetch_one(w.test.admin())
    .await
    .unwrap()
}

async fn audits(w: &World, action: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM audit.entry WHERE action = $1")
        .bind(action)
        .fetch_one(w.test.admin())
        .await
        .unwrap()
}

fn price(source: &str, id: &str) -> CreatePriceOverride {
    CreatePriceOverride {
        source: source.to_owned(),
        price_id: id.to_owned(),
        override_category: Some("team".to_owned()),
        override_kind: None,
        override_unlimited: None,
    }
}

#[tokio::test]
async fn seat_settings_merge_patch_needs_if_match_and_pushes_the_dictionary() {
    let w = world().await;
    w.bare_source("toucan").await;
    sqlx::query("INSERT INTO revenue.seat_setting (source_id, seat_metadata_key) SELECT id, 'product_name' FROM revenue.source WHERE key = 'toucan'")
        .execute(w.test.admin())
        .await
        .unwrap();
    let svc = wrapt_revenue::service(w.deps.clone());
    let maya = w.cx(admin(&[Revenue]));
    let before = svc.seat_settings(&maya, "toucan").await.unwrap();
    assert_eq!(before.seat_metadata_key, "product_name");
    assert_eq!(before.unlimited_free_threshold, 10_000);
    assert_eq!(before.version, 1);
    clean(&w).await;
    let patch = SeatSettingsPatch {
        unlimited_free_threshold: Some(500),
        ..SeatSettingsPatch::default()
    };
    // No If-Match: 428. A stale one: 412 (and nothing changed).
    assert_eq!(
        svc.patch_seat_settings(&maya, "toucan", patch.clone(), None)
            .await
            .unwrap_err(),
        RevenueError::PreconditionRequired
    );
    assert_eq!(
        svc.patch_seat_settings(&maya, "toucan", patch.clone(), Some(7))
            .await
            .unwrap_err(),
        RevenueError::VersionConflict
    );
    assert!(!dirty(&w).await);
    // The merge keeps the members the patch leaves out.
    let after = svc
        .patch_seat_settings(&maya, "toucan", patch, Some(1))
        .await
        .unwrap();
    assert_eq!(after.version, 2);
    assert_eq!(after.unlimited_free_threshold, 500);
    assert_eq!(after.seat_metadata_key, "product_name");
    assert!(dirty(&w).await);
    assert_eq!(pushes(&w, "seat_settings").await, 1);
    assert_eq!(audits(&w, "revenue.seat_settings.updated").await, 1);
    // Bad values and unknown sources.
    for bad in [
        SeatSettingsPatch {
            seat_metadata_key: Some(String::new()),
            ..SeatSettingsPatch::default()
        },
        SeatSettingsPatch {
            unlimited_free_threshold: Some(-1),
            ..SeatSettingsPatch::default()
        },
    ] {
        assert!(matches!(
            svc.patch_seat_settings(&maya, "toucan", bad, Some(2))
                .await
                .unwrap_err(),
            RevenueError::Invalid(_)
        ));
    }
    assert_eq!(
        svc.seat_settings(&maya, "nobody").await.unwrap_err(),
        RevenueError::NotFound
    );
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn price_overrides_are_unique_per_price_soft_deleted_and_raise_events() {
    let w = world().await;
    w.bare_source("toucan").await;
    let svc = wrapt_revenue::service(w.deps.clone());
    let maya = w.cx(admin(&[Revenue]));
    clean(&w).await;
    let created = svc
        .create_price_override(&maya, price("toucan", "price_DT7cA"))
        .await
        .unwrap();
    assert_eq!(created.source, "toucan");
    assert_eq!(created.override_category, "team");
    assert_eq!(created.version, 1);
    assert!(dirty(&w).await);
    assert_eq!(pushes(&w, "price_overrides").await, 1);
    assert_eq!(audits(&w, "revenue.price_override.created").await, 1);
    let events = w.events_of("revenue.override.created").await;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["kind"], "price");
    assert_eq!(events[0]["price_id"], "price_DT7cA");

    // A second live override of the price is a conflict.
    assert_eq!(
        svc.create_price_override(&maya, price("toucan", "price_DT7cA"))
            .await
            .unwrap_err(),
        RevenueError::OverlappingOverride
    );
    assert!(matches!(
        svc.create_price_override(&maya, price("toucan", ""))
            .await
            .unwrap_err(),
        RevenueError::Invalid(_)
    ));
    assert_eq!(
        svc.create_price_override(&maya, price("nobody", "price_DT7cA"))
            .await
            .unwrap_err(),
        RevenueError::NotFound
    );

    // Merge patch: `null` clears, absent keeps.
    let patched = svc
        .patch_price_override(
            &maya,
            created.id,
            PriceOverridePatch {
                override_kind: Some(Some("paid_seat".to_owned())),
                override_category: Some(None),
                ..PriceOverridePatch::default()
            },
            Some(1),
        )
        .await
        .unwrap();
    assert_eq!(patched.version, 2);
    assert_eq!(patched.override_category, "");
    assert_eq!(patched.override_kind, "paid_seat");
    let changed = w.events_of("revenue.override.changed").await;
    assert_eq!(changed.len(), 1);
    assert_eq!(changed[0]["changes"]["override_kind"]["to"], "paid_seat");
    assert_eq!(
        svc.patch_price_override(&maya, created.id, PriceOverridePatch::default(), Some(1))
            .await
            .unwrap_err(),
        RevenueError::VersionConflict
    );

    // Soft delete: gone from the lists, the row stays, a new one may be created.
    svc.delete_price_override(&maya, created.id, None)
        .await
        .unwrap();
    assert_eq!(w.events_of("revenue.override.deleted").await.len(), 1);
    assert_eq!(
        svc.price_override(&maya, created.id).await.unwrap_err(),
        RevenueError::NotFound
    );
    assert!(
        svc.list_price_overrides(&maya, &ConfigQuery::default())
            .await
            .unwrap()
            .items
            .is_empty()
    );
    let kept: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM revenue.price_override WHERE deleted_at IS NOT NULL",
    )
    .fetch_one(w.test.admin())
    .await
    .unwrap();
    assert_eq!(kept, 1);
    svc.create_price_override(&maya, price("toucan", "price_DT7cA"))
        .await
        .unwrap();
    let listed = svc
        .list_price_overrides(
            &maya,
            &ConfigQuery {
                source: Some("toucan".to_owned()),
                subscription: None,
                project: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(listed.items.len(), 1);
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn exclusions_are_unique_per_pattern_and_push() {
    let w = world().await;
    w.bare_source("toucan").await;
    let svc = wrapt_revenue::service(w.deps.clone());
    let maya = w.cx(admin(&[Revenue]));
    clean(&w).await;
    let new = |pattern: &str| CreateExclusion {
        source: "toucan".to_owned(),
        pattern: pattern.to_owned(),
        note: Some("internal".to_owned()),
    };
    let first = svc
        .create_exclusion(&maya, new("%@internal.example"))
        .await
        .unwrap();
    assert!(dirty(&w).await);
    assert_eq!(pushes(&w, "exclusions").await, 1);
    assert_eq!(audits(&w, "revenue.exclusion.created").await, 1);
    assert_eq!(
        svc.create_exclusion(&maya, new("%@internal.example"))
            .await
            .unwrap_err(),
        RevenueError::AlreadyExists
    );
    let second = svc.create_exclusion(&maya, new("%+test@%")).await.unwrap();
    // Renaming onto a live pattern is the same conflict.
    assert_eq!(
        svc.patch_exclusion(
            &maya,
            second.id,
            ExclusionPatch {
                pattern: Some("%@internal.example".to_owned()),
                ..ExclusionPatch::default()
            },
            None
        )
        .await
        .unwrap_err(),
        RevenueError::AlreadyExists
    );
    let patched = svc
        .patch_exclusion(
            &maya,
            first.id,
            ExclusionPatch {
                note: Some(None),
                ..ExclusionPatch::default()
            },
            Some(1),
        )
        .await
        .unwrap();
    assert_eq!(patched.note, None);
    assert_eq!(patched.pattern, "%@internal.example");
    svc.delete_exclusion(&maya, first.id, Some(2))
        .await
        .unwrap();
    assert_eq!(
        svc.list_exclusions(&maya, &ConfigQuery::default())
            .await
            .unwrap()
            .items
            .len(),
        1
    );
    // The pattern is free again.
    svc.create_exclusion(&maya, new("%@internal.example"))
        .await
        .unwrap();
    assert!(matches!(
        svc.create_exclusion(&maya, new("")).await.unwrap_err(),
        RevenueError::Invalid(_)
    ));
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn writes_need_the_scope_the_class_and_for_mrr_overrides_a_person() {
    let w = world().await;
    w.bare_source("toucan").await;
    let svc = wrapt_revenue::service(w.deps.clone());
    let create = || price("toucan", "price_DT7cB");
    // A guest, a member without the class, a read-only token.
    assert_eq!(
        svc.create_price_override(&w.cx(guest(&[Revenue])), create())
            .await
            .unwrap_err(),
        RevenueError::NotFound
    );
    assert_eq!(
        svc.create_price_override(&w.cx(admin(&[])), create())
            .await
            .unwrap_err(),
        RevenueError::DataClassRequired
    );
    assert_eq!(
        svc.create_price_override(
            &w.cx(agent(&[Revenue], &["revenue:read", "dc:revenue"])),
            create()
        )
        .await
        .unwrap_err(),
        RevenueError::Forbidden
    );
    // An agent with write may configure neither prices nor MRR: it proposes instead.
    let writer = w.cx(agent(&[Revenue], &["revenue:write", "dc:revenue"]));
    assert_eq!(
        svc.create_price_override(&writer, create())
            .await
            .unwrap_err(),
        RevenueError::Forbidden
    );
    assert_eq!(
        svc.create_mrr_override(
            &writer,
            CreateMrrOverride {
                source: "toucan".to_owned(),
                stripe_subscription_id: "sub_DT7cX".to_owned(),
                mrr_cents: 100,
                currency: None,
                effective_from: at("2026-11-01T00:00:00Z"),
                effective_to: None,
                reason: "agent".to_owned(),
                evidence: None,
            }
        )
        .await
        .unwrap_err(),
        RevenueError::Forbidden
    );
    // Methodology changes and the source list are admin only.
    assert_eq!(
        svc.list_sources(&w.cx(member(&[Revenue])), None)
            .await
            .unwrap_err(),
        RevenueError::Forbidden
    );
    assert_eq!(
        svc.record_methodology_change(
            &w.cx(member(&[Revenue])),
            RecordMethodologyChange {
                summary: "x".to_owned(),
                details: None
            }
        )
        .await
        .unwrap_err(),
        RevenueError::Forbidden
    );
    // The gate off: 503 before anything.
    w.gate(false).await;
    assert_eq!(
        svc.list_segments(&w.cx(member(&[Revenue])))
            .await
            .unwrap_err(),
        RevenueError::Disabled
    );
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn segments_belong_to_their_creator_and_validate_their_filters() {
    let w = world().await;
    let svc = wrapt_revenue::service(w.deps.clone());
    let maya = w.cx(member(&[Revenue]));
    let filter = SegmentFilter {
        plan: Some("Business".to_owned()),
        mrr_min: Some(10_000),
        mapped: Some(false),
        ..SegmentFilter::default()
    };
    let made = svc
        .create_segment(
            &maya,
            CreateSegment {
                name: "Unmapped business".to_owned(),
                filter: filter.clone(),
            },
        )
        .await
        .unwrap();
    assert!(made.mine);
    assert_eq!(made.filter, filter);
    assert_eq!(audits(&w, "revenue.segment.created").await, 1);
    for bad in [
        CreateSegment {
            name: String::new(),
            filter: SegmentFilter::default(),
        },
        CreateSegment {
            name: "x".to_owned(),
            filter: SegmentFilter {
                interval: Some("fortnight".to_owned()),
                ..SegmentFilter::default()
            },
        },
        CreateSegment {
            name: "x".to_owned(),
            filter: SegmentFilter {
                cohort: Some("March".to_owned()),
                ..SegmentFilter::default()
            },
        },
        CreateSegment {
            name: "x".to_owned(),
            filter: SegmentFilter {
                mrr_min: Some(5),
                mrr_max: Some(1),
                ..SegmentFilter::default()
            },
        },
    ] {
        assert!(matches!(
            svc.create_segment(&maya, bad).await.unwrap_err(),
            RevenueError::Invalid(_)
        ));
    }
    // Someone else reads it (not mine), cannot change it; an admin can.
    let tom = {
        use wrapt_core::principal::{PrincipalKind, Role};
        let p = wrapt_core::principal::Principal::new(
            wrapt_core::id::UserId::from_uuid(Uuid::from_u128(
                0x0192_0000_0000_7000_8000_0000_0000_0002,
            )),
            Role::Member,
            PrincipalKind::Session,
        )
        .with_data_classes(crate::support::classes(&[Revenue]));
        w.cx(p)
    };
    let seen = svc.list_segments(&tom).await.unwrap();
    assert_eq!(seen.items.len(), 1);
    assert!(!seen.items[0].mine);
    assert_eq!(
        svc.patch_segment(
            &tom,
            made.id,
            SegmentPatch {
                name: Some("Mine now".to_owned()),
                ..SegmentPatch::default()
            },
            None
        )
        .await
        .unwrap_err(),
        RevenueError::Forbidden
    );
    let renamed = svc
        .patch_segment(
            &w.cx(admin(&[Revenue])),
            made.id,
            SegmentPatch {
                name: Some("Unmapped".to_owned()),
                ..SegmentPatch::default()
            },
            Some(1),
        )
        .await
        .unwrap();
    assert_eq!((renamed.name.as_str(), renamed.version), ("Unmapped", 2));
    assert_eq!(renamed.filter, filter);
    svc.delete_segment(&maya, made.id, None).await.unwrap();
    assert!(svc.list_segments(&maya).await.unwrap().items.is_empty());
    assert_eq!(
        svc.delete_segment(&maya, made.id, None).await.unwrap_err(),
        RevenueError::NotFound
    );
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn the_methodology_lists_vars_critical_tests_and_changes_newest_first() {
    let w = world().await;
    let svc = wrapt_revenue::service(w.deps.clone());
    let maya = w.cx(admin(&[Revenue]));
    let m = svc.methodology(&maya).await.unwrap();
    let var = |name: &str| {
        m.vars
            .iter()
            .find(|v| v.name == name)
            .unwrap_or_else(|| panic!("no var {name}"))
            .value
            .clone()
    };
    assert_eq!(var("mrr_amount_source"), json!("plan_rate"));
    assert_eq!(var("unlimited_free_threshold"), json!(10000));
    assert_eq!(var("use_inferred_churn"), json!(true));
    assert_eq!(var("decompose_cycle_prorations"), json!(true));
    assert_eq!(var("enable_pair_fire_cycles"), json!(false));
    assert_eq!(
        var("excluded_email_patterns"),
        json!(["%@internal.example", "%+demo@%", "%+test@%"])
    );
    assert_eq!(m.critical_tests.len(), 18);
    assert_eq!(m.vars_hash.len(), 64);
    assert!(m.changes.is_empty());

    let first = svc
        .record_methodology_change(
            &maya,
            RecordMethodologyChange {
                summary: "MRR overrides apply in subscription_mrr_events".to_owned(),
                details: Some(json!({"adr": "0073"})),
            },
        )
        .await
        .unwrap();
    assert_eq!(first.dbt_vars_hash.as_deref(), Some(m.vars_hash.as_str()));
    w.clock.advance(jiff::SignedDuration::from_secs(60));
    svc.record_methodology_change(
        &maya,
        RecordMethodologyChange {
            summary: "Second".to_owned(),
            details: None,
        },
    )
    .await
    .unwrap();
    let again = svc.methodology(&maya).await.unwrap();
    let summaries: Vec<&str> = again.changes.iter().map(|c| c.summary.as_str()).collect();
    assert_eq!(
        summaries,
        ["Second", "MRR overrides apply in subscription_mrr_events"]
    );
    let events = w.events_of("revenue.methodology.changed").await;
    assert_eq!(events.len(), 2);
    assert_eq!(
        events[0]["summary"],
        "MRR overrides apply in subscription_mrr_events"
    );
    assert_eq!(audits(&w, "revenue.methodology.changed").await, 2);
    for bad in ["", &"x".repeat(301)] {
        assert!(matches!(
            svc.record_methodology_change(
                &maya,
                RecordMethodologyChange {
                    summary: bad.to_owned(),
                    details: None
                }
            )
            .await
            .unwrap_err(),
            RevenueError::Invalid(_)
        ));
    }
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn the_source_list_carries_the_status_fields() {
    let w = world().await;
    w.bare_source("toucan").await;
    w.bare_source("demo").await;
    let svc = wrapt_revenue::service(w.deps.clone());
    let list = svc
        .list_sources(&w.cx(admin(&[Revenue])), None)
        .await
        .unwrap();
    let keys: Vec<&str> = list.items.iter().map(|s| s.key.as_str()).collect();
    assert_eq!(keys, ["demo", "toucan"]);
    assert_eq!(list.items[0].currency, "usd");
    w.test.close().await.unwrap();
}

// MRR overrides (D12a). They need the subscription in `revenue_raw`.

pub(crate) const SUB: &str = "sub_DT7cOvr01";
pub(crate) const CUS: &str = "cus_DT7cOvr01";

pub(crate) async fn mrr_world(name: &str) -> Option<(World, wrapt_revenue::raw::SourceRef)> {
    let w = World::with_clickhouse(name).await?;
    w.gate(true).await;
    let source = w.bare_source("toucan").await;
    put(
        &w,
        &source,
        Table::Subscriptions,
        &json!({"id": SUB, "object": "subscription", "customer": CUS, "status": "active",
                "created": 1_790_000_000, "current_period_start": 1_790_000_000,
                "current_period_end": 1_792_600_000}),
    )
    .await;
    Some((w, source))
}

pub(crate) fn mrr(from: &str, to: Option<&str>, cents: i64) -> CreateMrrOverride {
    CreateMrrOverride {
        source: "toucan".to_owned(),
        stripe_subscription_id: SUB.to_owned(),
        mrr_cents: cents,
        currency: None,
        effective_from: at(from),
        effective_to: to.map(at),
        reason: "Invoiced by hand".to_owned(),
        evidence: Some("note in the CRM".to_owned()),
    }
}

#[tokio::test]
async fn an_mrr_override_takes_the_customer_from_the_subscription_and_pushes() {
    let Some((w, _)) = mrr_world("admin_mrr_a").await else {
        return;
    };
    let svc = wrapt_revenue::service(w.deps.clone());
    let maya = w.cx(admin(&[Revenue]));
    clean(&w).await;
    let made = svc
        .create_mrr_override(
            &maya,
            mrr("2026-11-01T00:00:00Z", Some("2026-12-01T00:00:00Z"), 4_200),
        )
        .await
        .unwrap();
    assert_eq!(made.stripe_customer_id, CUS);
    assert_eq!(made.currency, "usd");
    assert_eq!(made.created_via, "api");
    assert_eq!(made.mrr_cents, 4_200);
    assert!(dirty(&w).await);
    assert_eq!(pushes(&w, "subscription_mrr_overrides").await, 1);
    assert_eq!(audits(&w, "revenue.mrr_override.created").await, 1);
    let events = w.events_of("revenue.override.created").await;
    assert_eq!(events[0]["kind"], "mrr");
    assert_eq!(events[0]["stripe_subscription_id"], SUB);
    assert_eq!(events[0]["mrr_cents"], 4_200);
    // Unknown subscription: 422 (Invalid) naming the field. Bad range and money likewise.
    let mut unknown = mrr("2026-11-01T00:00:00Z", None, 1);
    unknown.stripe_subscription_id = "sub_DT7cNone".to_owned();
    match svc.create_mrr_override(&maya, unknown).await.unwrap_err() {
        RevenueError::Invalid(errors) => {
            assert_eq!(errors[0].pointer, "/stripe_subscription_id");
            assert_eq!(errors[0].code, "unknown_subscription");
        }
        other => panic!("{other:?}"),
    }
    for bad in [
        mrr("2026-12-01T00:00:00Z", Some("2026-12-01T00:00:00Z"), 1),
        mrr("2027-01-01T00:00:00Z", None, -1),
    ] {
        assert!(matches!(
            svc.create_mrr_override(&maya, bad).await.unwrap_err(),
            RevenueError::Invalid(_)
        ));
    }
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn live_ranges_of_one_subscription_must_not_overlap_but_touching_ranges_do() {
    let Some((w, _)) = mrr_world("admin_mrr_b").await else {
        return;
    };
    let svc = wrapt_revenue::service(w.deps.clone());
    let maya = w.cx(admin(&[Revenue]));
    let a = svc
        .create_mrr_override(
            &maya,
            mrr("2026-11-01T00:00:00Z", Some("2026-12-01T00:00:00Z"), 100),
        )
        .await
        .unwrap();
    // [from, to) ranges: the next month touches, it does not overlap.
    let b = svc
        .create_mrr_override(
            &maya,
            mrr("2026-12-01T00:00:00Z", Some("2027-01-01T00:00:00Z"), 200),
        )
        .await
        .unwrap();
    for clash in [
        mrr("2026-11-15T00:00:00Z", Some("2026-11-20T00:00:00Z"), 1),
        mrr("2026-10-01T00:00:00Z", Some("2026-11-02T00:00:00Z"), 1),
        mrr("2026-12-31T00:00:00Z", None, 1),
    ] {
        assert_eq!(
            svc.create_mrr_override(&maya, clash).await.unwrap_err(),
            RevenueError::OverlappingOverride
        );
    }
    // An open range from the end of b is fine; patching b to open its end then clashes with it.
    svc.create_mrr_override(&maya, mrr("2027-01-01T00:00:00Z", None, 300))
        .await
        .unwrap();
    assert_eq!(
        svc.patch_mrr_override(
            &maya,
            b.id,
            MrrOverridePatch {
                effective_to: Some(None),
                ..MrrOverridePatch::default()
            },
            Some(1)
        )
        .await
        .unwrap_err(),
        RevenueError::OverlappingOverride
    );
    // Moving a within its free space works and bumps the version; the event lists the changes.
    let moved = svc
        .patch_mrr_override(
            &maya,
            a.id,
            MrrOverridePatch {
                mrr_cents: Some(150),
                effective_from: Some(at("2026-11-05T00:00:00Z")),
                ..MrrOverridePatch::default()
            },
            Some(1),
        )
        .await
        .unwrap();
    assert_eq!((moved.version, moved.mrr_cents), (2, 150));
    let changed = w.events_of("revenue.override.changed").await;
    assert_eq!(changed[0]["kind"], "mrr");
    assert_eq!(changed[0]["changes"]["mrr_cents"]["to"], "150");
    // A deleted range frees its space.
    svc.delete_mrr_override(&maya, b.id, None).await.unwrap();
    svc.create_mrr_override(
        &maya,
        mrr("2026-12-10T00:00:00Z", Some("2026-12-20T00:00:00Z"), 5),
    )
    .await
    .unwrap();
    // The same subscription of another source is a different key; the list filters by it.
    let all = svc
        .list_mrr_overrides(
            &maya,
            &ConfigQuery {
                source: Some("toucan".to_owned()),
                subscription: Some(SUB.to_owned()),
                project: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(all.items.len(), 3);
    assert!(
        all.items
            .windows(2)
            .all(|w| w[0].effective_from <= w[1].effective_from)
    );
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn two_concurrent_overlapping_creates_have_exactly_one_winner() {
    let Some((w, _)) = mrr_world("admin_mrr_c").await else {
        return;
    };
    let svc = wrapt_revenue::service(w.deps.clone());
    let maya = w.cx(admin(&[Revenue]));
    let (one, two) = tokio::join!(
        svc.create_mrr_override(
            &maya,
            mrr("2026-11-01T00:00:00Z", Some("2026-12-01T00:00:00Z"), 100)
        ),
        svc.create_mrr_override(
            &maya,
            mrr("2026-11-10T00:00:00Z", Some("2026-12-10T00:00:00Z"), 200)
        ),
    );
    let outcomes = [one, two];
    assert_eq!(
        outcomes.iter().filter(|r| r.is_ok()).count(),
        1,
        "{outcomes:?}"
    );
    assert!(
        outcomes
            .iter()
            .any(|r| matches!(r, Err(RevenueError::OverlappingOverride)))
    );
    let live: i64 =
        sqlx::query_scalar("SELECT count(*) FROM revenue.mrr_override WHERE deleted_at IS NULL")
            .fetch_one(w.test.admin())
            .await
            .unwrap();
    assert_eq!(live, 1);
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn deleting_an_mrr_override_pushes_is_deleted_and_marks_dirty() {
    let Some((w, _)) = mrr_world("admin_mrr_d").await else {
        return;
    };
    let svc = wrapt_revenue::service(w.deps.clone());
    let maya = w.cx(admin(&[Revenue]));
    let made = svc
        .create_mrr_override(&maya, mrr("2026-11-01T00:00:00Z", None, 4_200))
        .await
        .unwrap();
    w.run_jobs(false).await;
    assert_eq!(dict_rows(&w).await, ["0:4200"]);
    clean(&w).await;
    assert_eq!(
        svc.delete_mrr_override(&maya, made.id, Some(9))
            .await
            .unwrap_err(),
        RevenueError::VersionConflict
    );
    svc.delete_mrr_override(&maya, made.id, Some(1))
        .await
        .unwrap();
    assert!(dirty(&w).await);
    assert_eq!(
        w.events_of("revenue.override.deleted").await[0]["kind"],
        "mrr"
    );
    assert_eq!(audits(&w, "revenue.mrr_override.deleted").await, 1);
    w.run_jobs(false).await;
    assert_eq!(dict_rows(&w).await, ["0:4200", "1:4200"]);
    w.test.close().await.unwrap();
}

async fn dict_rows(w: &World) -> Vec<String> {
    let ch = w.ch.as_ref().unwrap();
    let db = ch.dbs.get("revenue_dict").unwrap();
    ch.strings(&format!(
        "SELECT concat(toString(is_deleted), ':', toString(mrr_cents)) FROM {db}.subscription_mrr_overrides ORDER BY version"
    ))
    .await
}

/// B1 (PRD-09 section 11): overrides, exclusions, seat settings and manual mapping writes are
/// revenue-admin capabilities. A member with `revenue:write` and `dc:revenue` is refused; segments
/// stay open to the writer; an admin with the class succeeds.
#[tokio::test]
async fn override_exclusion_seat_and_mapping_writes_need_a_revenue_admin() {
    use wrapt_revenue_api::RevenueMapping;
    let w = world().await;
    w.bare_source("toucan").await;
    let svc = wrapt_revenue::service(w.deps.clone());
    let maya = w.cx(member(&[Revenue]));
    let id = Uuid::now_v7();
    let mrr = || CreateMrrOverride {
        source: "toucan".to_owned(),
        stripe_subscription_id: "sub_DT7cB1".to_owned(),
        mrr_cents: 100,
        currency: None,
        effective_from: at("2026-11-01T00:00:00Z"),
        effective_to: None,
        reason: "member".to_owned(),
        evidence: None,
    };
    let excl = || CreateExclusion {
        source: "toucan".to_owned(),
        pattern: "%@b1.example".to_owned(),
        note: None,
    };
    let denied = RevenueError::Forbidden;
    assert_eq!(
        svc.create_price_override(&maya, price("toucan", "price_DT7cB1"))
            .await
            .unwrap_err(),
        denied
    );
    assert_eq!(
        svc.patch_price_override(&maya, id, PriceOverridePatch::default(), Some(1))
            .await
            .unwrap_err(),
        denied
    );
    assert_eq!(
        svc.delete_price_override(&maya, id, Some(1))
            .await
            .unwrap_err(),
        denied
    );
    assert_eq!(
        svc.create_mrr_override(&maya, mrr()).await.unwrap_err(),
        denied
    );
    assert_eq!(
        svc.patch_mrr_override(&maya, id, MrrOverridePatch::default(), Some(1))
            .await
            .unwrap_err(),
        denied
    );
    assert_eq!(
        svc.delete_mrr_override(&maya, id, Some(1))
            .await
            .unwrap_err(),
        denied
    );
    assert_eq!(
        svc.create_exclusion(&maya, excl()).await.unwrap_err(),
        denied
    );
    assert_eq!(
        svc.patch_exclusion(&maya, id, ExclusionPatch::default(), Some(1))
            .await
            .unwrap_err(),
        denied
    );
    assert_eq!(
        svc.delete_exclusion(&maya, id, Some(1)).await.unwrap_err(),
        denied
    );
    assert_eq!(
        svc.patch_seat_settings(&maya, "toucan", SeatSettingsPatch::default(), Some(1))
            .await
            .unwrap_err(),
        denied
    );
    assert_eq!(
        svc.link_customer(
            &maya,
            "toucan",
            "cus_DT7cB1",
            wrapt_revenue_api::LinkCustomer {
                account_ref: Some("toucan:ws_1".to_owned()),
                company_key: None,
            }
        )
        .await
        .unwrap_err(),
        denied
    );
    assert_eq!(
        svc.unlink_customer(&maya, "toucan", "cus_DT7cB1")
            .await
            .unwrap_err(),
        denied
    );
    assert_eq!(
        svc.accept_suggestion(
            &maya,
            "toucan",
            "cus_DT7cB1",
            wrapt_revenue_api::AcceptSuggestion { suggestion_id: id }
        )
        .await
        .unwrap_err(),
        denied
    );
    // Segments stay with the writer; the admin writes the rest.
    let boss = w.cx(admin(&[Revenue]));
    svc.create_price_override(&boss, price("toucan", "price_DT7cB1"))
        .await
        .unwrap();
    svc.create_exclusion(&boss, excl()).await.unwrap();
    w.test.close().await.unwrap();
}

/// PL7 Revenue: an ordinary configuration write that passed the
/// route gate still answers `Disabled` and writes nothing while the purge fence is set.
#[tokio::test]
async fn configuration_writes_answer_disabled_and_write_nothing_while_the_purge_fence_is_set() {
    use wrapt_revenue_api::{PauseSource, RevenueAdmin};
    let w = world().await;
    w.bare_source("toucan").await;
    let svc = wrapt_revenue::service(w.deps.clone());
    let maya = w.cx(admin(&[Revenue]));
    wrapt_revenue::set_purge_fence(&w.deps, &w.system_cx())
        .await
        .unwrap();
    assert_eq!(
        svc.create_segment(
            &maya,
            CreateSegment {
                name: "Fenced".to_owned(),
                filter: SegmentFilter::default(),
            },
        )
        .await
        .unwrap_err(),
        RevenueError::Disabled
    );
    assert_eq!(
        svc.create_exclusion(
            &maya,
            CreateExclusion {
                source: "toucan".to_owned(),
                pattern: "%@fenced.example".to_owned(),
                note: None,
            },
        )
        .await
        .unwrap_err(),
        RevenueError::Disabled
    );
    assert_eq!(
        svc.create_price_override(&maya, price("toucan", "price_Fenced"))
            .await
            .unwrap_err(),
        RevenueError::Disabled
    );
    assert_eq!(
        svc.record_methodology_change(
            &maya,
            RecordMethodologyChange {
                summary: "fenced".to_owned(),
                details: None,
            },
        )
        .await
        .unwrap_err(),
        RevenueError::Disabled
    );
    assert_eq!(
        svc.pause_source(&maya, "toucan", PauseSource { reason: None })
            .await
            .unwrap_err(),
        RevenueError::Disabled
    );
    for table in [
        "segment",
        "exclusion",
        "price_override",
        "methodology_change",
    ] {
        let n: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT count(*) FROM revenue.{table}"
        )))
        .fetch_one(w.test.admin())
        .await
        .unwrap();
        assert_eq!(n, 0, "{table} stayed empty");
    }
    let status: String =
        sqlx::query_scalar("SELECT status FROM revenue.source WHERE key = 'toucan'")
            .fetch_one(w.test.admin())
            .await
            .unwrap();
    assert_eq!(status, "active", "the source was not paused");
    w.test.close().await.unwrap();
}

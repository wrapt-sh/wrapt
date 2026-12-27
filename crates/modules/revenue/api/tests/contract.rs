//! Wire contract: every event payload schema is pinned, and every error maps to its status.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use wrapt_core::{ErrorCode, HasErrorCode};
use wrapt_revenue_api::*;

macro_rules! schemas {
    ($($name:ident),+ $(,)?) => {
        $(
            #[test]
            #[allow(non_snake_case)]
            fn $name() {
                let schema = serde_json::to_value(schemars::schema_for!(super::$name)).unwrap();
                insta::assert_json_snapshot!(stringify!($name), schema);
            }
        )+
    };
}

mod event_schemas {
    schemas!(
        SourceConnectedV1,
        SourcePausedV1,
        SourceResumedV1,
        BackfillCompletedV1,
        SyncFailedV1,
        BuildPublishedV1,
        BuildFailedV1,
        TestsFailedV1,
        MovementRecordedV1,
        MovementRestatedV1,
        CustomerMrrChangedV1,
        CustomerMappedV1,
        OverrideCreatedV1,
        OverrideChangedV1,
        OverrideDeletedV1,
        MethodologyChangedV1,
        PriceChangedV1,
    );
}

#[test]
fn errors_map_to_the_status_table() {
    let cases: [(RevenueError, ErrorCode, u16, &str); 9] = [
        (
            RevenueError::DataClassRequired,
            ErrorCode::Forbidden,
            403,
            "data_class_required",
        ),
        (
            RevenueError::Forbidden,
            ErrorCode::Forbidden,
            403,
            "forbidden",
        ),
        (
            RevenueError::CurrenciesDiffer,
            ErrorCode::Conflict,
            409,
            "currencies_differ",
        ),
        (
            RevenueError::OverlappingOverride,
            ErrorCode::Conflict,
            409,
            "overlapping_override",
        ),
        (
            RevenueError::SourcePaused,
            ErrorCode::Conflict,
            409,
            "source_paused",
        ),
        (
            RevenueError::NotFound,
            ErrorCode::NotFound,
            404,
            "not_found",
        ),
        (
            RevenueError::RunnerUnavailable,
            ErrorCode::ServiceUnavailable,
            503,
            "runner_unavailable",
        ),
        (
            RevenueError::Disabled,
            ErrorCode::ServiceUnavailable,
            503,
            "disabled",
        ),
        (
            RevenueError::CrmUnavailable,
            ErrorCode::ServiceUnavailable,
            503,
            "crm_unavailable",
        ),
    ];
    for (error, code, status, reason) in cases {
        assert_eq!(error.error_code(), code, "{error:?}");
        assert_eq!(error.error_code().status(), status, "{error:?}");
        assert_eq!(error.reason(), reason, "{error:?}");
        assert!(!error.to_string().is_empty());
    }
}

#[test]
fn every_event_type_is_listed_once_with_its_version() {
    let types: Vec<&str> = EVENT_TYPES.iter().map(|(t, _)| *t).collect();
    let mut sorted = types.clone();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(sorted.len(), types.len());
    assert_eq!(types.len(), 17);
    assert!(EVENT_TYPES.contains(&("revenue.price.changed", 1)));
    assert!(types.iter().all(|t| t.starts_with("revenue.")));
}

#[test]
fn price_changed_round_trips_and_names_no_customer() {
    let event = PriceChangedV1 {
        source_id: uuid::Uuid::nil(),
        source_key: "acacia".into(),
        price_id: "price_1".into(),
        product_id: "prod_1".into(),
        change: PriceChange::Archived,
        snapshot_hash: "abc".into(),
    };
    let json = serde_json::to_value(&event).unwrap();
    assert_eq!(json["change"], "archived");
    assert_eq!(
        serde_json::from_value::<PriceChangedV1>(json).unwrap(),
        event
    );
    let schema = serde_json::to_value(schemars::schema_for!(PriceChangedV1)).unwrap();
    for field in schema["properties"].as_object().unwrap().keys() {
        for banned in ["email", "name", "address", "customer"] {
            assert!(!field.contains(banned), "{field}");
        }
    }
}

#[test]
fn catalog_query_defaults_and_ignores_unknown_fields() {
    let q = CatalogQuery::default();
    assert!(q.source.is_none() && q.currency.is_none() && q.product.is_none());
    assert!(!q.include_inactive && !q.include_one_time);
    assert!(q.q.is_none() && q.limit.is_none() && q.cursor.is_none());
    let q: CatalogQuery =
        serde_json::from_str(r#"{"currency":"eur","project":"x","future":1}"#).unwrap();
    assert_eq!(q.currency.as_deref(), Some("eur"));
}

#[test]
fn catalog_errors_are_conflicts() {
    for (error, reason) in [
        (RevenueError::SourceAmbiguous, "source_ambiguous"),
        (RevenueError::NoSource, "no_source"),
    ] {
        assert_eq!(error.error_code(), ErrorCode::Conflict);
        assert_eq!(error.error_code().status(), 409);
        assert_eq!(error.reason(), reason);
    }
}

#[test]
fn not_offered_uses_snake_case() {
    let json = serde_json::to_string(&NotOffered::NoPriceInCurrency).unwrap();
    assert_eq!(json, "\"no_price_in_currency\"");
}

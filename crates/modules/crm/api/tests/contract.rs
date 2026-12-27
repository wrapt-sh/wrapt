//! Wire contract and bounded events, independent of the database and HTTP stack.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use schemars::JsonSchema;
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use wrapt_core::id::UserId;
use wrapt_core::{ErrorCode, FieldError, HasErrorCode, Version};
use wrapt_crm_api::*;

#[test]
fn every_error_has_the_registered_code() {
    let cases = [
        (CrmError::NotFound, ErrorCode::NotFound),
        (CrmError::Forbidden, ErrorCode::Forbidden),
        (
            CrmError::Invalid(vec![FieldError::new(
                "/website",
                "invalid",
                "Invalid website.",
            )]),
            ErrorCode::ValidationFailed,
        ),
        (
            CrmError::VersionConflict {
                current: Version::INITIAL,
            },
            ErrorCode::VersionConflict,
        ),
        (
            CrmError::PreconditionRequired,
            ErrorCode::PreconditionRequired,
        ),
        (
            CrmError::Conflict {
                existing: Some("C-7".into()),
            },
            ErrorCode::Conflict,
        ),
        (CrmError::Conflict { existing: None }, ErrorCode::Conflict),
        (CrmError::Disabled, ErrorCode::ServiceUnavailable),
        (CrmError::Unavailable, ErrorCode::ServiceUnavailable),
    ];
    for (error, code) in cases {
        assert_eq!(error.error_code(), code, "{error:?}");
        assert!(!error.to_string().is_empty());
        let _: &dyn std::error::Error = &error;
    }
    assert_eq!(
        CrmError::Disabled.to_string(),
        "The CRM module is turned off."
    );
}

#[test]
fn conflict_carries_only_the_existing_key() {
    let CrmError::Conflict { existing } = (CrmError::Conflict {
        existing: Some("D-12".into()),
    }) else {
        unreachable!()
    };
    assert_eq!(existing.as_deref(), Some("D-12"));
    // The message never echoes the key or any content.
    assert!(
        !CrmError::Conflict {
            existing: Some("D-12".into())
        }
        .to_string()
        .contains("D-12")
    );
}

fn wires<T>(values: &[T], expected: &[&str])
where
    T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug,
{
    assert_eq!(values.len(), expected.len());
    for (value, wire) in values.iter().zip(expected) {
        assert_eq!(serde_json::to_value(value).unwrap(), json!(wire));
        assert_eq!(serde_json::from_value::<T>(json!(wire)).unwrap(), *value);
    }
    assert!(serde_json::from_value::<T>(json!("unknown")).is_err());
}

#[test]
fn enums_have_stable_wire_strings() {
    wires(CompanyStatus::ALL, &["active", "hidden", "merged"]);
    wires(PersonStatus::ALL, &["active", "merged", "erased"]);
    wires(DealStatus::ALL, &["open", "won", "lost", "merged"]);
    wires(StageKind::ALL, &["open", "won", "lost"]);
    wires(CloseOutcome::ALL, &["won", "lost"]);
    wires(NextActionsOnClose::ALL, &["keep", "complete"]);
    wires(
        Relationship::ALL,
        &[
            "customer", "prospect", "partner", "vendor", "investor", "other",
        ],
    );
    wires(
        Origin::ALL,
        &[
            "manual", "meeting", "loop", "import", "product", "stripe", "web_form",
        ],
    );
    wires(NextActionKind::ALL, &["follow_up", "meeting"]);
    wires(ValueMode::ALL, &["manual", "stripe"]);
    wires(
        SourceKind::ALL,
        &["user", "import", "loop", "vendor", "system"],
    );
    wires(FieldEntity::ALL, &["company", "deal", "person"]);
    wires(SubjectKind::ALL, &["email", "domain", "meeting"]);
    wires(SuggestionState::ALL, &["open", "added", "ignored"]);
    wires(TimelineGroup::ALL, &["crm", "meeting", "task", "note"]);
    for stage in StageKind::ALL {
        assert_eq!(stage.as_str().parse::<StageKind>().unwrap(), *stage);
    }
    assert!("Open".parse::<StageKind>().is_err());
}

#[test]
fn prefixes_and_collections_are_the_adr_values() {
    assert_eq!(COMPANY.as_str(), "C");
    assert_eq!(PERSON.as_str(), "P");
    assert_eq!(DEAL.as_str(), "D");
    assert_eq!(
        (MODULE, COMPANIES, PEOPLE, DEALS),
        ("crm", "companies", "people", "deals")
    );
}

fn card() -> DealCard {
    serde_json::from_value(json!({
        "id": "019a0000-0000-7000-8000-000000000001", "deal": "D-40", "status": "open",
        "stage": "demo", "closed_at": null, "version": 3, "rank": "a0", "company": "C-12", "company_name": "Kestrel Robotics",
        "owner_id": null, "seats": 14, "value_cents": 84000, "use_cases": ["Operations"],
        "next_action": {"task_key": "T-226", "kind": "follow_up", "due": "2026-10-24", "suggested": false},
        "existing_customer": false, "stage_entered_at": "2026-10-20T10:00:00Z", "lost_reason": null,
        "meeting_count": 2, "task_count": 3
    }))
    .unwrap()
}

#[test]
fn the_card_names_the_deal_and_its_status_and_round_trips() {
    let card = card();
    assert_eq!(card.deal, "D-40");
    assert_eq!(card.status, DealStatus::Open);
    assert_eq!(
        card.next_action.as_ref().unwrap().kind,
        NextActionKind::FollowUp
    );
    let value = serde_json::to_value(&card).unwrap();
    for key in [
        "deal",
        "status",
        "stage",
        "closed_at",
        "company",
        "company_name",
        "owner_id",
        "seats",
        "value_cents",
        "use_cases",
        "next_action",
        "existing_customer",
        "stage_entered_at",
        "lost_reason",
        "meeting_count",
        "task_count",
    ] {
        assert!(value.get(key).is_some(), "{key}");
    }
    assert_eq!(serde_json::from_value::<DealCard>(value).unwrap(), card);
}

#[test]
fn the_board_column_and_company_deal_list_shapes() {
    let column = BoardColumn {
        key: "demo".into(),
        name: "Demo".into(),
        kind: StageKind::Open,
        count: 12,
        value_cents: 840_000,
        total_cents: 840_000,
        weighted_cents: 294_000,
        one_time_cents: 0,
        without_value: 2,
        cards: vec![card()],
        next_cursor: Some("opaque".into()),
    };
    let value = serde_json::to_value(&column).unwrap();
    assert_eq!(value["key"], "demo");
    assert!(value.get("without_seats").is_none());
    assert_eq!(value["weighted_cents"], 294_000);
    assert_eq!(value["next_cursor"], "opaque");
    assert_eq!(value["cards"][0]["deal"], "D-40");
    let summary: DealSummary = serde_json::from_value(json!({
        "id": "019a0000-0000-7000-8000-000000000002", "key": "D-9", "status": "lost",
        "stage": "lost", "stage_name": "Lost", "stage_kind": "lost", "owner_id": null,
        "value_cents": null, "stage_entered_at": "2026-09-01T00:00:00Z",
        "closed_at": "2026-09-01T00:00:00Z", "lost_reason": "No budget"
    }))
    .unwrap();
    assert_eq!(summary.status, DealStatus::Lost);
}

/// CP3c release 2: the retired per-unit rate is not on the pipeline's wire shape.
#[test]
fn the_pipeline_has_no_unit_price() {
    use utoipa::PartialSchema;
    let schema = serde_json::to_value(Pipeline::schema()).unwrap();
    let properties = schema["properties"].as_object().unwrap();
    assert!(!properties.contains_key("unit_price_cents"));
    for key in ["value_mode", "unit_field_key", "pricing"] {
        assert!(properties.contains_key(key), "{key}");
    }
}

#[test]
fn company_schema_has_deals_contacts_and_masking_flag() {
    use utoipa::PartialSchema;
    let schema = serde_json::to_value(Company::schema()).unwrap();
    let properties = schema["properties"].as_object().unwrap();
    for key in [
        "deals",
        "deal",
        "contacts",
        "domains",
        "fields",
        "pii_masked",
        "relationship",
    ] {
        assert!(properties.contains_key(key), "{key}");
    }
}

fn refuses_unknown<T: DeserializeOwned>(valid: Value) {
    serde_json::from_value::<T>(valid.clone()).unwrap();
    let mut with_extra = valid;
    with_extra["surprise"] = json!(true);
    assert!(serde_json::from_value::<T>(with_extra).is_err());
}

#[test]
fn commands_refuse_unknown_members() {
    refuses_unknown::<CreateCompany>(
        json!({"name": "Kestrel Robotics", "website": "https://kestrel-robotics.example"}),
    );
    refuses_unknown::<CompanyPatch>(json!({"name": "Kestrel"}));
    refuses_unknown::<AddDomain>(json!({"domain": "kestrel.example"}));
    refuses_unknown::<CreateDeal>(json!({"company": "C-1"}));
    refuses_unknown::<DealPatch>(json!({"stage": "demo"}));
    refuses_unknown::<MoveDeal>(json!({"stage": "demo", "after": "D-2"}));
    refuses_unknown::<CloseDeal>(json!({"outcome": "lost", "reason": "No budget"}));
    refuses_unknown::<ReopenDeal>(json!({"stage": "contacted"}));
    refuses_unknown::<SetNextAction>(
        json!({"kind": "meeting", "due": "2026-11-02", "request_id": "r-1"}),
    );
    refuses_unknown::<CreatePerson>(json!({"full_name": "Jonas Example"}));
    refuses_unknown::<PersonPatch>(json!({"phone": null}));
    refuses_unknown::<AddContact>(json!({"person": "P-3", "title": "CTO"}));
    refuses_unknown::<ContactPatch>(json!({"is_current": false}));
    refuses_unknown::<PipelinePatch>(json!({"lost_reasons": ["No budget"]}));
    refuses_unknown::<RenameStage>(json!({"name": "Qualified"}));
    refuses_unknown::<SetMatchOverride>(
        json!({"subject_kind": "domain", "subject_key": "kestrel.example", "target": null}),
    );
    refuses_unknown::<AddSuggestion>(json!({"create_deal": true}));
    refuses_unknown::<MatchRequest>(
        json!({"meeting_ref": "M-41", "owner_id": UserId::new(), "participants": []}),
    );
    refuses_unknown::<Participant>(json!({"email": "jonas@kestrel-robotics.example"}));
    refuses_unknown::<MeetingFact>(json!({
        "event_id": "019a0000-0000-7000-8000-000000000003", "kind": "held", "meeting_ref": "M-41",
        "meeting_id": "019a0000-0000-7000-8000-000000000004", "version": 2,
        "starts_at": null, "ended_at": null
    }));
}

#[test]
fn merge_patches_distinguish_absent_null_and_value() {
    let patch: CompanyPatch = serde_json::from_value(json!({})).unwrap();
    assert_eq!(patch, CompanyPatch::default());
    let patch: CompanyPatch =
        serde_json::from_value(json!({"website": null, "owner_id": null})).unwrap();
    assert_eq!(patch.website, Some(None));
    assert_eq!(patch.owner_id, Some(None));
    assert!(patch.name.is_none());
    assert!(serde_json::from_value::<CompanyPatch>(json!({"name": null})).is_err());
    let patch: DealPatch = serde_json::from_value(json!({"value_cents": null})).unwrap();
    assert_eq!(patch.value_cents, Some(None));
    let patch: DealPatch = serde_json::from_value(json!({"value_cents": 6000})).unwrap();
    assert_eq!(patch.value_cents, Some(Some(6000)));
}

#[test]
fn defaults_and_untagged_person_reference() {
    let close: CloseDeal = serde_json::from_value(json!({"outcome": "won"})).unwrap();
    assert_eq!(close.next_actions, NextActionsOnClose::Keep);
    let contact: AddContact = serde_json::from_value(json!({"person": "P-3"})).unwrap();
    assert!(matches!(contact.person, PersonRef::Existing(ref key) if key == "P-3"));
    let contact: AddContact = serde_json::from_value(
        json!({"person": {"full_name": "Jonas Example", "emails": [{"email": "jonas@kestrel-robotics.example", "primary": true}]}}),
    )
    .unwrap();
    assert!(matches!(contact.person, PersonRef::New(_)));
}

fn schema_properties(value: &Value, out: &mut Vec<(String, Value)>) {
    match value {
        Value::Object(map) => {
            if let Some(Value::Object(properties)) = map.get("properties") {
                for (name, schema) in properties {
                    out.push((name.clone(), schema.clone()));
                }
            }
            for v in map.values() {
                schema_properties(v, out);
            }
        }
        Value::Array(items) => items.iter().for_each(|v| schema_properties(v, out)),
        _ => {}
    }
}

fn is_string_typed(schema: &Value) -> bool {
    let text = schema.to_string();
    text.contains("\"string\"")
        && !text.contains("\"type\":\"object\"")
        && !text.contains("\"type\":\"integer\"")
        && !text.contains("\"type\":\"boolean\"")
}

fn assert_no_pii_member<T: JsonSchema>() {
    let schema = serde_json::to_value(schemars::schema_for!(T)).unwrap();
    let mut properties = Vec::new();
    schema_properties(&schema, &mut properties);
    for (name, property) in properties {
        let lower = name.to_lowercase();
        if lower.contains("email") || lower.contains("phone") || lower.contains("linkedin") {
            // Only counts and flags may mention the words (`emails` is `{from_count, to_count}`).
            assert!(
                !is_string_typed(&property),
                "{} has a string member {name}",
                std::any::type_name::<T>()
            );
        }
    }
}

#[test]
fn no_event_payload_carries_an_email_phone_or_linkedin_value() {
    assert_no_pii_member::<CompanyCreatedV1>();
    assert_no_pii_member::<CompanyUpdatedV1>();
    assert_no_pii_member::<CompanyHiddenV1>();
    assert_no_pii_member::<CompanyDeletedV1>();
    assert_no_pii_member::<CompanyRestoredV1>();
    assert_no_pii_member::<CompanyDomainAddedV1>();
    assert_no_pii_member::<CompanyDomainRemovedV1>();
    assert_no_pii_member::<PersonCreatedV1>();
    assert_no_pii_member::<PersonUpdatedV1>();
    assert_no_pii_member::<DealCreatedV1>();
    assert_no_pii_member::<DealUpdatedV1>();
    assert_no_pii_member::<DealStageChangedV1>();
    assert_no_pii_member::<DealOwnerChangedV1>();
    assert_no_pii_member::<DealClosedV1>();
    assert_no_pii_member::<DealReopenedV1>();
    assert_no_pii_member::<DealDeletedV1>();
    assert_no_pii_member::<DealRestoredV1>();
    assert_no_pii_member::<DealNextActionChangedV1>();
    assert_no_pii_member::<DealNextActionMissingV1>();
}

#[test]
fn the_walk_catches_a_pii_string_member() {
    #[derive(JsonSchema)]
    #[allow(dead_code)]
    struct Bad {
        email: String,
    }
    let result = std::panic::catch_unwind(assert_no_pii_member::<Bad>);
    assert!(
        result.is_err(),
        "the walk must fail on a string `email` member"
    );
}

#[test]
fn next_action_changed_names_only_the_deal() {
    let payload = serde_json::to_value(DealNextActionChangedV1 {
        deal: "D-40".into(),
    })
    .unwrap();
    assert_eq!(payload, json!({"deal": "D-40"}));
    let schema = serde_json::to_value(schemars::schema_for!(DealCreatedV1)).unwrap();
    let mut properties = Vec::new();
    schema_properties(&schema, &mut properties);
    assert!(
        properties
            .iter()
            .all(|(name, _)| !name.contains("next_action"))
    );
    let schema = serde_json::to_value(schemars::schema_for!(DealUpdatedV1)).unwrap();
    assert!(!schema.to_string().contains("next_action"));
}

#[test]
fn person_changes_report_emails_as_counts() {
    let changes = PersonChangesV1 {
        emails: Some(CountChange {
            from_count: 1,
            to_count: 2,
        }),
        phone_changed: true,
        ..PersonChangesV1::default()
    };
    let value = serde_json::to_value(PersonUpdatedV1 { changes }).unwrap();
    assert_eq!(
        value["changes"]["emails"],
        json!({"from_count": 1, "to_count": 2})
    );
    assert_eq!(value["changes"]["phone_changed"], true);
}

#[test]
fn meeting_facts_and_privacy_types_round_trip() {
    let fact: MeetingFact = serde_json::from_value(json!({
        "event_id": "019a0000-0000-7000-8000-000000000003", "kind": "scheduled",
        "meeting_ref": "M-41", "meeting_id": "019a0000-0000-7000-8000-000000000004",
        "version": 1, "starts_at": "2026-10-30T14:00:00Z", "ended_at": null,
        "title": "Kestrel demo", "summary_first_line": null,
        "participants": [{"email": "jonas@kestrel-robotics.example", "display_name": "Jonas Example"}],
        "private": false, "company_refs": ["C-12"]
    }))
    .unwrap();
    assert_eq!(fact.kind, MeetingFactKind::Scheduled);
    assert_eq!(
        serde_json::from_value::<MeetingFact>(serde_json::to_value(&fact).unwrap()).unwrap(),
        fact
    );
    wires(
        &[
            FeedOutcome::Applied,
            FeedOutcome::Duplicate,
            FeedOutcome::Stale,
        ],
        &["applied", "duplicate", "stale"],
    );
    wires(
        &[EraseMode::Delete, EraseMode::Pseudonymize],
        &["delete", "pseudonymize"],
    );
    wires(
        &[
            CreatePolicy::Never,
            CreatePolicy::IfCompanyKnown,
            CreatePolicy::Always,
        ],
        &["never", "if_company_known", "always"],
    );
    assert_eq!(
        serde_json::to_value(MatchRule::UnknownBusinessDomain).unwrap(),
        json!("unknown_business_domain")
    );
    assert_eq!(
        serde_json::to_value(MatchRule::Erased).unwrap(),
        json!("erased")
    );
}

#[test]
fn the_traits_are_object_safe() {
    fn _service(_: &dyn CrmService) {}
    fn _feed(_: &dyn MeetingFeed) {}
    fn _privacy(_: &dyn CrmPrivacy) {}
}

// ------------------------------------------------------------------------- signals (CC5 A1)

fn fact_json(kind: &str, extra: &Value) -> Value {
    let mut v =
        json!({"kind": kind, "fact_id": {"event_id": "019a2000-0000-7000-8000-000000000001"}});
    for (k, val) in extra.as_object().unwrap() {
        v[k] = val.clone();
    }
    v
}

fn every_fact() -> Vec<Value> {
    let company = json!({"domain": "kestrel-robotics.example"});
    let account = json!({"namespace": "quince", "account_id": "a-1"});
    let source = json!({"id": "quince", "label": "Quince"});
    let experiment = json!({"ref": "AB-14", "id": "019a2000-0000-7000-8000-0000000000aa", "title": "Pricing page"});
    let evidence =
        json!({"module": "web", "target": "/web/companies/C-1?date=2026-10-27", "label": "Web"});
    vec![
        fact_json(
            "web_day",
            &json!({"company": company, "date": "2026-10-27", "people": 3,
            "pageviews": 12, "key_pages": ["/pricing"], "sources": ["identified", "reverse_ip"],
            "as_of": "2026-10-28T02:00:00Z", "evidence": evidence}),
        ),
        fact_json(
            "web_buying_signal",
            &json!({"company": company, "detected_at": "2026-10-27T10:00:00Z",
            "pages": ["/pricing"], "people": 2, "views": 5, "period_days": 7, "source": "account",
            "confidence": "high", "evidence": null}),
        ),
        fact_json(
            "product_account",
            &json!({"account": account, "name": "Kestrel", "created": true,
            "admin_domains": [{"domain": "kestrel-robotics.example", "admins": 2}], "members": 4,
            "occurred_at": "2026-10-27T10:00:00Z"}),
        ),
        fact_json(
            "product_usage",
            &json!({"account": account, "date": "2026-10-27",
            "active_users_7d": 14, "as_of": "2026-10-28T02:00:00Z"}),
        ),
        fact_json(
            "product_health",
            &json!({"account": account, "from": "healthy", "to": "at_risk",
            "occurred_at": "2026-10-27T10:00:00Z", "as_of": "2026-10-27T10:00:00Z"}),
        ),
        fact_json(
            "revenue_customer",
            &json!({"source": source, "customer_ref": "cus_1", "company": {"account": account},
            "currency": "USD", "mrr_cents": 15000, "plan": "Business", "billing_interval": "month",
            "seats": 150, "status": "paying", "paying_since": "2025-03-01", "as_of": "2026-10-28T02:00:00Z"}),
        ),
        fact_json(
            "revenue_movement",
            &json!({"movement_id": "mv_1", "source": source, "customer_ref": "cus_1",
            "company": {"company": "019a2000-0000-7000-8000-0000000000bb"}, "movement_type": "contraction",
            "mrr_delta_cents": -30000, "mrr_before_cents": 45000, "mrr_after_cents": 15000, "currency": "USD",
            "effective_at": "2026-10-27T00:00:00Z", "inferred": false, "restated": false,
            "detail": "130 → 150 seats", "as_of": "2026-10-28T02:00:00Z"}),
        ),
        fact_json(
            "ab_exposure",
            &json!({"company": company, "experiment": experiment, "variant": "B",
            "date": "2026-10-27", "units": 40, "as_of": "2026-10-28T02:00:00Z"}),
        ),
        fact_json(
            "ab_decision",
            &json!({"fact_id": {"event_id": "019a2000-0000-7000-8000-000000000001", "part": "C-1"},
            "company": company, "experiment": experiment, "decision": "ship", "variant": "B",
            "occurred_at": "2026-10-27T10:00:00Z"}),
        ),
    ]
}

#[test]
fn every_fact_round_trips_and_refuses_an_unknown_field() {
    for wire in every_fact() {
        let fact: CompanyFact = serde_json::from_value(wire.clone()).unwrap();
        let back = serde_json::to_value(&fact).unwrap();
        let again: CompanyFact = serde_json::from_value(back).unwrap();
        assert_eq!(fact, again, "{wire}");
        assert_eq!(
            fact.fact_id().event_id.to_string(),
            "019a2000-0000-7000-8000-000000000001"
        );
        let mut extra = wire.clone();
        extra["surprise"] = json!(1);
        assert!(
            serde_json::from_value::<CompanyFact>(extra).is_err(),
            "{wire}"
        );
    }
    assert!(serde_json::from_value::<CompanyFact>(json!({"kind": "nope"})).is_err());
}

#[test]
fn a_fact_part_defaults_to_empty() {
    let fact: CompanyFact = serde_json::from_value(every_fact().remove(0)).unwrap();
    assert_eq!(fact.fact_id().part, "");
    assert_eq!(FactId::new(fact.fact_id().event_id).part, "");
}

#[test]
fn company_keys_use_their_wire_shapes() {
    let id = uuid::Uuid::now_v7();
    let by_id: CompanyKey = serde_json::from_value(json!({"company": id})).unwrap();
    assert_eq!(by_id, CompanyKey::Company(id));
    let by_domain: CompanyKey =
        serde_json::from_value(json!({"domain": "kestrel-robotics.example"})).unwrap();
    assert!(matches!(by_domain, CompanyKey::Domain(_)));
    let by_account: CompanyKey =
        serde_json::from_value(json!({"account": {"namespace": "quince", "account_id": "a-1"}}))
            .unwrap();
    assert!(matches!(by_account, CompanyKey::Account(_)));
}

#[test]
fn account_refs_parse_namespace_and_id() {
    let parsed = AccountRef::parse("quince:acc-7").unwrap();
    assert_eq!(
        (parsed.namespace.as_str(), parsed.account_id.as_str()),
        ("quince", "acc-7")
    );
    assert_eq!(parsed.to_string(), "quince:acc-7");
    // The id may itself contain a colon.
    assert_eq!(AccountRef::parse("quince:a:b").unwrap().account_id, "a:b");
    for bad in [
        "",
        "quince",
        ":x",
        "quince:",
        "Quince:1",
        "qa se:1",
        "quince:a b",
        "quince:\n",
    ] {
        assert!(AccountRef::parse(bad).is_err(), "{bad:?}");
    }
}

#[test]
fn evidence_targets_are_paths_or_entity_references() {
    for good in [
        "/web/companies/C-1?date=2026-10-27",
        "/pricing",
        "AB-14",
        "N-3",
    ] {
        assert!(valid_evidence_target(good), "{good}");
    }
    for bad in [
        "",
        "https://evil.example/x",
        "//evil.example/x",
        "javascript:alert(1)",
        "evil.example/x",
        "/a//b",
        "/a b",
        "\\evil",
        "ab-14",
        "AB-",
        "AB-1x",
        "/\u{7}",
        "mailto:a@b.example",
    ] {
        assert!(!valid_evidence_target(bad), "{bad:?}");
    }
    assert!(!valid_evidence_target(&format!("/{}", "a".repeat(400))));
}

#[test]
fn signal_rule_keys_cover_the_seven_rules() {
    wires(
        SignalRuleKey::ALL,
        &[
            "web_buying_signal",
            "product_account_created",
            "product_health_dropped",
            "pilot_activity_drop",
            "revenue_movement",
            "ab_exposure",
            "ab_decision",
        ],
    );
    wires(SignalModule::ALL, &["web", "product", "revenue", "ab"]);
    wires(SignalSeverity::ALL, &["info", "notify"]);
    wires(LinkSource::ALL, &["auto", "manual"]);
    wires(AccountLinkStatus::ALL, &["linked", "unlinked"]);
    wires(
        BillingStatus::ALL,
        &["paying", "past_due", "churned", "never_paid"],
    );
}

#[test]
fn company_revenue_serialises_its_three_states() {
    assert_eq!(
        serde_json::to_value(CompanyRevenue::None).unwrap(),
        json!({"state": "none"})
    );
    assert_eq!(
        serde_json::to_value(CompanyRevenue::Hidden).unwrap(),
        json!({"state": "hidden"})
    );
    let shown = CompanyRevenue::Shown {
        totals: vec![],
        customers: vec![],
        movements: vec![],
        stale_since: None,
    };
    assert_eq!(
        serde_json::to_value(&shown).unwrap(),
        json!({"state": "shown", "totals": [], "customers": [], "movements": []})
    );
    let back: CompanyRevenue = serde_json::from_value(
        json!({"state": "shown", "totals": [], "customers": [], "movements": []}),
    )
    .unwrap();
    assert_eq!(back, shown);
}

#[test]
fn no_open_deal_is_a_409() {
    assert_eq!(CrmError::NoOpenDeal.error_code(), ErrorCode::Conflict);
    assert_eq!(CrmError::NoOpenDeal.error_code().status(), 409);
}

#[test]
fn unmatched_is_a_feed_outcome() {
    assert_eq!(
        serde_json::to_value(FeedOutcome::Unmatched).unwrap(),
        json!("unmatched")
    );
}

/// Person identity fields that no fact or signal event may carry. `people` and `active_users_7d`
/// are counts and stay allowed; account, experiment and company names stay allowed too.
fn assert_no_person_member<T: JsonSchema>() {
    let schema = serde_json::to_value(schemars::schema_for!(T)).unwrap();
    let mut properties = Vec::new();
    schema_properties(&schema, &mut properties);
    for (name, _) in properties {
        let lower = name.to_lowercase();
        let exact = [
            "email",
            "phone",
            "person",
            "full_name",
            "display_name",
            "user",
            "visitor",
        ];
        assert!(
            !exact.contains(&lower.as_str())
                && !lower.contains("email")
                && !lower.contains("phone"),
            "{} has the person member {name}",
            std::any::type_name::<T>()
        );
    }
}

#[test]
fn no_fact_or_signal_event_carries_a_person_field() {
    assert_no_person_member::<CompanyFact>();
    assert_no_person_member::<SignalFiredV1>();
    assert_no_person_member::<SignalAcknowledgedV1>();
    assert_no_person_member::<CompanyAccountLinkedV1>();
    assert_no_person_member::<CompanyAccountUnlinkedV1>();
    // Names of accounts and experiments are allowed.
    let schema = serde_json::to_value(schemars::schema_for!(CompanyFact)).unwrap();
    assert!(schema.to_string().contains("\"name\""));
}

#[test]
fn the_person_walk_catches_a_person_member() {
    #[derive(JsonSchema)]
    #[allow(dead_code)]
    struct Bad {
        full_name: String,
    }
    assert!(std::panic::catch_unwind(assert_no_person_member::<Bad>).is_err());
}

#[test]
fn a_revenue_signal_event_carries_no_rule_severity_or_text() {
    let event = SignalFiredV1 {
        signal_id: uuid::Uuid::nil(),
        company: "C-1".into(),
        source: SignalModule::Revenue,
        recipient: None,
        rule: None,
        severity: None,
        text: None,
    };
    assert_eq!(
        serde_json::to_value(event).unwrap(),
        json!({"signal_id": "00000000-0000-0000-0000-000000000000", "company": "C-1", "source": "revenue"})
    );
}

#[test]
fn signal_sources_start_empty() {
    assert!(SignalSources::new().is_empty());
}

#[test]
fn employee_range_buckets() {
    let cases: [(Option<i64>, Option<&str>); 14] = [
        (None, None),
        (Some(-5), None),
        (Some(0), None),
        (Some(1), Some("1-10")),
        (Some(10), Some("1-10")),
        (Some(11), Some("11-50")),
        (Some(50), Some("11-50")),
        (Some(51), Some("51-200")),
        (Some(500), Some("201-500")),
        (Some(1000), Some("501-1000")),
        (Some(1001), Some("1001-5000")),
        (Some(5000), Some("1001-5000")),
        (Some(5001), Some("5001+")),
        (Some(100_000), Some("5001+")),
    ];
    for (size, want) in cases {
        assert_eq!(employee_range(size), want, "{size:?}");
    }
}

#[test]
fn export_pages_round_trip() {
    let page = ExportPage {
        cursor: None,
        limit: 1000,
    };
    assert_eq!(
        serde_json::from_value::<ExportPage>(json!({"limit": 1000})).unwrap(),
        page
    );
    let batch = ExportBatch {
        rows: vec![RedirectRow {
            from_id: uuid::Uuid::nil(),
            from_key: "C-12".into(),
            to_id: uuid::Uuid::nil(),
            to_key: "C-7".into(),
        }],
        next: Some("cursor".into()),
    };
    let back: ExportBatch<RedirectRow> =
        serde_json::from_value(serde_json::to_value(&batch).unwrap()).unwrap();
    assert_eq!(back, batch);
}

#[test]
fn merge_requests_round_trip_and_refuse_unknown_members() {
    let body = json!({
        "into": "C-7",
        "fields": {"name": "survivor", "website": "loser"},
        "deal_survivors": [{"pipeline": "sales", "deal": "D-40"}]
    });
    let cmd: MergeCompany = serde_json::from_value(body.clone()).unwrap();
    assert_eq!(cmd.fields.as_ref().unwrap()["website"], MergeSide::Loser);
    assert_eq!(
        serde_json::to_value(&cmd).unwrap()["fields"]["name"],
        "survivor"
    );
    assert_eq!(cmd.deal_survivors.as_ref().unwrap()[0].deal, "D-40");
    let minimal: MergeCompany = serde_json::from_value(json!({"into": "C-7"})).unwrap();
    assert!(minimal.fields.is_none() && minimal.deal_survivors.is_none());
    assert!(serde_json::from_value::<MergeCompany>(json!({"into": "C-7", "x": 1})).is_err());
    assert!(
        serde_json::from_value::<MergePerson>(json!({"into": "P-9", "deal_survivors": []}))
            .is_err()
    );
    let person: MergePerson = serde_json::from_value(json!({"into": "P-9"})).unwrap();
    assert_eq!(person.into, "P-9");
    assert!(
        serde_json::from_value::<MergePerson>(json!({"into": "P-9", "fields": {"x": "both"}}))
            .is_err()
    );
}

#[test]
fn merge_preview_round_trips() {
    let preview = MergePreview {
        from: EntityRef {
            key: "C-12".into(),
            name: "Kestrel Robotics Ltd".into(),
        },
        into: EntityRef {
            key: "C-7".into(),
            name: "Kestrel Robotics".into(),
        },
        fields: vec![MergeFieldDiff {
            key: "website".into(),
            label: "Website".into(),
            loser_value: json!("https://kestrel-robotics.example"),
            survivor_value: Value::Null,
            default: MergeSide::Loser,
        }],
        deal_conflicts: vec![],
        moves: MergeMoves {
            domains: 2,
            deals: 1,
            ..MergeMoves::default()
        },
        blocked: Some(MergeBlocked {
            code: "already_merged".into(),
            message: "C-12 is already merged.".into(),
        }),
    };
    let value = serde_json::to_value(&preview).unwrap();
    assert_eq!(value["fields"][0]["default"], "loser");
    assert_eq!(value["moves"]["domains"], 2);
    assert_eq!(value["blocked"]["code"], "already_merged");
    assert_eq!(
        serde_json::from_value::<MergePreview>(value).unwrap(),
        preview
    );
}

#[test]
fn redirected_from_is_absent_unless_set() {
    let attribution = json!({
        "user_id": "019a0000-0000-7000-8000-000000000001",
        "via": {"type": "system", "user_id": "019a0000-0000-7000-8000-000000000001", "component": "crm.fixture"}
    });
    let person = json!({
        "id": "019a0000-0000-7000-8000-000000000002", "key": "P-9", "ref": "P-9", "number": 9,
        "version": 1, "created_at": "2026-10-28T10:00:00Z", "updated_at": "2026-10-28T10:00:00Z",
        "created_by": attribution, "updated_by": attribution, "url": "/crm/people/P-9",
        "full_name": null, "status": "active", "origin": "manual", "emails": [], "phone": null,
        "linkedin_url": null, "pii_masked": false, "companies": [], "last_meeting_at": null,
        "custom": {}, "fields": {}
    });
    let parsed: Person = serde_json::from_value(person.clone()).unwrap();
    assert_eq!(parsed.redirected_from, None);
    assert!(
        serde_json::to_value(&parsed)
            .unwrap()
            .get("redirected_from")
            .is_none()
    );
    let mut redirected = parsed;
    redirected.redirected_from = Some("P-31".into());
    let value = serde_json::to_value(&redirected).unwrap();
    assert_eq!(value["redirected_from"], "P-31");
    assert_eq!(serde_json::from_value::<Person>(value).unwrap(), redirected);
}

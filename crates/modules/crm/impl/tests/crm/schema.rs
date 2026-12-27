//! The CRM schema, constraints and migration seeds on a real Postgres database.

use rstest::rstest;
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::fields::FieldDef;
use wrapt_testkit::TestDb;

const SYSTEM: &str = "00000000-0000-7000-8000-000000000001";
const PIPELINE: &str = "019a1000-0000-7000-8000-000000000001";
const INBOUND: &str = "019a1000-0000-7000-8000-000000000011";
const DEMO: &str = "019a1000-0000-7000-8000-000000000013";

async fn company(test: &TestDb, number: i64) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO crm.company (id, number, name, origin, created_by, updated_by, created_via, updated_via, project_id)
         VALUES ($1, $2, 'Kestrel Robotics', 'manual', $3::uuid, $3::uuid, '{}', '{}', '01930000-0000-7000-8000-00000000de01')",
    )
    .bind(id)
    .bind(number)
    .bind(SYSTEM)
    .execute(test.admin())
    .await
    .unwrap();
    id
}

async fn person(test: &TestDb, number: i64) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO crm.person (id, number, full_name, origin, created_by, updated_by, created_via, updated_via, project_id)
         VALUES ($1, $2, 'Jonas Example', 'manual', $3::uuid, $3::uuid, '{}', '{}', '01930000-0000-7000-8000-00000000de01')",
    )
    .bind(id)
    .bind(number)
    .bind(SYSTEM)
    .execute(test.admin())
    .await
    .unwrap();
    id
}

async fn try_deal(
    test: &TestDb,
    number: i64,
    company_id: Uuid,
    stage: &str,
    rank: &str,
) -> Result<Uuid, sqlx::Error> {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO crm.deal (id, number, company_id, pipeline_id, stage_id, rank, stage_entered_at,
          created_by, updated_by, created_via, updated_via)
         VALUES ($1, $2, $3, $4::uuid, $5::uuid, $6, now(), $7::uuid, $7::uuid, '{}', '{}')",
    )
    .bind(id)
    .bind(number)
    .bind(company_id)
    .bind(PIPELINE)
    .bind(stage)
    .bind(rank)
    .bind(SYSTEM)
    .execute(test.admin())
    .await?;
    Ok(id)
}

fn constraint_of(error: &sqlx::Error) -> (Option<String>, Option<String>) {
    let db = error.as_database_error().unwrap();
    (
        db.code().map(std::borrow::Cow::into_owned),
        db.constraint().map(str::to_owned),
    )
}

#[rstest]
#[case::empty_name("name = ''", "company_name_check")]
#[case::long_name("name = repeat('x', 201)", "company_name_check")]
#[case::status("status = 'gone'", "company_status_check")]
#[case::origin("origin = 'dream'", "company_origin_check")]
#[case::relationship("relationship = 'friend'", "company_relationship_check")]
#[case::visibility("visibility = 'private'", "company_visibility_check")]
#[case::custom_bytes(
    "custom = jsonb_build_object('text', repeat('x', 16384))",
    "company_custom_check"
)]
#[tokio::test]
async fn company_checks_refuse_bad_rows(#[case] assignment: &str, #[case] constraint: &str) {
    let test = TestDb::new().await.unwrap();
    let id = company(&test, 1).await;
    let sql = format!("UPDATE crm.company SET {assignment} WHERE id = $1");
    let error = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(id)
        .execute(test.admin())
        .await
        .unwrap_err();
    assert_eq!(
        constraint_of(&error),
        (Some("23514".into()), Some(constraint.into()))
    );
}

#[rstest]
#[case::status("status = 'gone'", "person_status_check")]
#[case::origin("origin = 'dream'", "person_origin_check")]
#[case::empty_name("full_name = ''", "person_full_name_check")]
#[case::erased_keeps_name("status = 'erased'", "person_erased_check")]
#[case::custom_bytes(
    "custom = jsonb_build_object('text', repeat('x', 16384))",
    "person_custom_check"
)]
#[tokio::test]
async fn person_checks_refuse_bad_rows(#[case] assignment: &str, #[case] constraint: &str) {
    let test = TestDb::new().await.unwrap();
    let id = person(&test, 1).await;
    let sql = format!("UPDATE crm.person SET {assignment} WHERE id = $1");
    let error = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(id)
        .execute(test.admin())
        .await
        .unwrap_err();
    assert_eq!(
        constraint_of(&error),
        (Some("23514".into()), Some(constraint.into()))
    );
}

#[rstest]
#[case::status("status = 'gone'", "deal_status_check")]
#[case::closed_without_time("status = 'won'", "deal_closed_check")]
#[case::time_without_closed("closed_at = now()", "deal_closed_check")]
#[case::reason_on_open("lost_reason = 'No budget'", "deal_lost_reason_status_check")]
#[case::negative_value("value_cents = -1", "deal_value_cents_check")]
#[case::next_action_kind("next_action_kind = 'call'", "deal_next_action_kind_check")]
#[case::custom_bytes(
    "custom = jsonb_build_object('text', repeat('x', 16384))",
    "deal_custom_check"
)]
#[tokio::test]
async fn deal_checks_refuse_bad_rows(#[case] assignment: &str, #[case] constraint: &str) {
    let test = TestDb::new().await.unwrap();
    let company_id = company(&test, 1).await;
    let id = try_deal(&test, 1, company_id, INBOUND, "a0").await.unwrap();
    let sql = format!("UPDATE crm.deal SET {assignment} WHERE id = $1");
    let error = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(id)
        .execute(test.admin())
        .await
        .unwrap_err();
    assert_eq!(
        constraint_of(&error),
        (Some("23514".into()), Some(constraint.into()))
    );
}

#[rstest]
#[case::pipeline_slug(
    "INSERT INTO crm.pipeline (id, slug, name, value_mode, project_id) VALUES (gen_random_uuid(), 'Bad Slug', 'x', 'manual', '01930000-0000-7000-8000-00000000de01')",
    "pipeline_slug_check"
)]
#[case::pipeline_mode(
    "INSERT INTO crm.pipeline (id, slug, name, value_mode, project_id) VALUES (gen_random_uuid(), 'p2', 'x', 'wild', '01930000-0000-7000-8000-00000000de01')",
    "pipeline_value_mode_check"
)]
#[case::pipeline_per_unit_is_retired(
    "INSERT INTO crm.pipeline (id, slug, name, value_mode, project_id) VALUES (gen_random_uuid(), 'p2', 'x', 'per_unit', '01930000-0000-7000-8000-00000000de01')",
    "pipeline_value_mode_check"
)]
#[case::stage_kind(
    "INSERT INTO crm.stage (id, pipeline_id, key, name, position, kind) VALUES (gen_random_uuid(), '019a1000-0000-7000-8000-000000000001', 'extra', 'Extra', 9, 'maybe')",
    "stage_kind_check"
)]
#[case::stage_name(
    "INSERT INTO crm.stage (id, pipeline_id, key, name, position, kind) VALUES (gen_random_uuid(), '019a1000-0000-7000-8000-000000000001', 'extra', '', 9, 'open')",
    "stage_name_check"
)]
#[case::field_entity(
    "INSERT INTO crm.custom_field_def (id, entity_type, key, label, type, position, project_id) VALUES (gen_random_uuid(), 'task', 'k', 'K', 'text', 1, '01930000-0000-7000-8000-00000000de01')",
    "custom_field_def_entity_type_check"
)]
#[case::field_source_kind(
    "INSERT INTO crm.field_source (entity_id, field_key, source_kind, applied_at, applied_by) VALUES (gen_random_uuid(), 'name', 'dream', now(), '{}')",
    "field_source_source_kind_check"
)]
#[case::rule_kind(
    "INSERT INTO crm.domain_rule (pattern, kind, source) VALUES ('x.example', 'maybe', 'test')",
    "domain_rule_kind_check"
)]
#[case::override_kind(
    "INSERT INTO crm.match_override (id, subject_kind, subject_key, created_by) VALUES (gen_random_uuid(), 'phone', 'x', '00000000-0000-7000-8000-000000000001')",
    "match_override_subject_kind_check"
)]
#[case::decision_kind(
    "INSERT INTO crm.match_decision (id, subject_kind, subject_key, caller, rule, at) VALUES (gen_random_uuid(), 'phone', 'x', 'test', 'r', now())",
    "match_decision_subject_kind_check"
)]
#[case::suggestion_state(
    "INSERT INTO crm.company_suggestion (domain, derived_name, state, created_at) VALUES ('x.example', 'X', 'maybe', now())",
    "company_suggestion_state_check"
)]
#[case::meeting_state(
    "INSERT INTO crm.meeting_state (meeting_id, meeting_ref, version, state, updated_at) VALUES (gen_random_uuid(), 'M-1', 1, 'maybe', now())",
    "meeting_state_state_check"
)]
#[case::erasure_key_id(
    "INSERT INTO crm.erasure_key (id, key) VALUES (2, decode(repeat('ab', 32), 'hex'))",
    "erasure_key_id_check"
)]
#[tokio::test]
async fn other_checks_refuse_bad_rows(#[case] sql: &str, #[case] constraint: &str) {
    let test = TestDb::new().await.unwrap();
    let error = sqlx::query(sqlx::AssertSqlSafe(sql.to_owned()))
        .execute(test.admin())
        .await
        .unwrap_err();
    assert_eq!(
        constraint_of(&error),
        (Some("23514".into()), Some(constraint.into()))
    );
}

#[tokio::test]
async fn linked_task_and_timeline_checks() {
    let test = TestDb::new().await.unwrap();
    let company_id = company(&test, 1).await;
    let error = sqlx::query(
        "INSERT INTO crm.linked_task (task_id, task_key, company_id, via, status, task_version, set_at, updated_at)
         VALUES (gen_random_uuid(), 'T-1', $1, 'wish', 'todo', 1, now(), now())",
    )
    .bind(company_id)
    .execute(test.admin())
    .await
    .unwrap_err();
    assert_eq!(
        constraint_of(&error),
        (Some("23514".into()), Some("linked_task_via_check".into()))
    );
    let error = sqlx::query(
        "INSERT INTO crm.timeline_item (id, company_id, occurred_at, kind, source_module, visibility_ref, dedupe_key, payload, updated_at)
         VALUES (gen_random_uuid(), $1, now(), 'crm.created', 'crm', 'C-1', 'k', '{}', now())",
    )
    .bind(company_id)
    .execute(test.admin())
    .await
    .unwrap_err();
    // visibility_entity_id is not null.
    assert_eq!(
        error.as_database_error().unwrap().code().as_deref(),
        Some("23502")
    );
}

#[tokio::test]
async fn one_open_deal_per_company_and_pipeline() {
    let test = TestDb::new().await.unwrap();
    let company_id = company(&test, 1).await;
    let first = try_deal(&test, 1, company_id, INBOUND, "a0").await.unwrap();
    let error = try_deal(&test, 2, company_id, DEMO, "a0")
        .await
        .unwrap_err();
    assert_eq!(
        constraint_of(&error),
        (Some("23505".into()), Some("one_open_deal".into()))
    );
    // A closed (or deleted) deal frees the slot.
    sqlx::query("UPDATE crm.deal SET status = 'won', closed_at = now() WHERE id = $1")
        .bind(first)
        .execute(test.admin())
        .await
        .unwrap();
    try_deal(&test, 2, company_id, DEMO, "a0").await.unwrap();
}

#[tokio::test]
async fn open_live_deals_have_unique_ranks_per_stage() {
    let test = TestDb::new().await.unwrap();
    let a = company(&test, 1).await;
    let b = company(&test, 2).await;
    let first = try_deal(&test, 1, a, INBOUND, "a0").await.unwrap();
    let error = try_deal(&test, 2, b, INBOUND, "a0").await.unwrap_err();
    assert_eq!(
        constraint_of(&error),
        (Some("23505".into()), Some("deal_stage_rank".into()))
    );
    try_deal(&test, 2, b, DEMO, "a0").await.unwrap();
    // A trashed deal frees its rank.
    sqlx::query("UPDATE crm.deal SET deleted_at = now() WHERE id = $1")
        .bind(first)
        .execute(test.admin())
        .await
        .unwrap();
    let c = company(&test, 3).await;
    try_deal(&test, 3, c, INBOUND, "a0").await.unwrap();
}

#[tokio::test]
async fn one_primary_domain_email_and_contact() {
    let test = TestDb::new().await.unwrap();
    let a = company(&test, 1).await;
    let b = company(&test, 2).await;
    for (domain, company_id, primary) in [
        ("kestrel-robotics.example", a, true),
        ("kestrel.example", a, false),
    ] {
        sqlx::query("INSERT INTO crm.company_domain (domain, company_id, is_primary, source, project_id) VALUES ($1, $2, $3, 'manual', '01930000-0000-7000-8000-00000000de01')")
            .bind(domain).bind(company_id).bind(primary).execute(test.admin()).await.unwrap();
    }
    let error = sqlx::query("INSERT INTO crm.company_domain (domain, company_id, is_primary, source, project_id) VALUES ('kestrel.example', $1, false, 'manual', '01930000-0000-7000-8000-00000000de01')")
        .bind(b).execute(test.admin()).await.unwrap_err();
    assert_eq!(
        error.as_database_error().unwrap().code().as_deref(),
        Some("23505"),
        "a domain belongs to one company"
    );
    let error = sqlx::query(
        "UPDATE crm.company_domain SET is_primary = true WHERE domain = 'kestrel.example'",
    )
    .execute(test.admin())
    .await
    .unwrap_err();
    assert_eq!(
        constraint_of(&error).1.as_deref(),
        Some("one_primary_domain")
    );

    let p = person(&test, 1).await;
    let q = person(&test, 2).await;
    sqlx::query("INSERT INTO crm.person_email (email, match_key, person_id, is_primary, source, project_id) VALUES ('jonas@kestrel-robotics.example', 'jonas@kestrel-robotics.example', $1, true, 'manual', '01930000-0000-7000-8000-00000000de01')")
        .bind(p).execute(test.admin()).await.unwrap();
    let error = sqlx::query("INSERT INTO crm.person_email (email, match_key, person_id, is_primary, source, project_id) VALUES ('j2@kestrel-robotics.example', 'j2@kestrel-robotics.example', $1, true, 'manual', '01930000-0000-7000-8000-00000000de01')")
        .bind(p).execute(test.admin()).await.unwrap_err();
    assert_eq!(
        constraint_of(&error).1.as_deref(),
        Some("one_primary_email")
    );
    sqlx::query("INSERT INTO crm.person_email (email, match_key, person_id, is_primary, source, project_id) VALUES ('j2@kestrel-robotics.example', 'j2@kestrel-robotics.example', $1, true, 'manual', '01930000-0000-7000-8000-00000000de01')")
        .bind(q).execute(test.admin()).await.unwrap();

    sqlx::query("INSERT INTO crm.affiliation (person_id, company_id, is_primary_contact, source) VALUES ($1, $2, true, 'manual')")
        .bind(p).bind(a).execute(test.admin()).await.unwrap();
    let error = sqlx::query("INSERT INTO crm.affiliation (person_id, company_id, is_primary_contact, source) VALUES ($1, $2, true, 'manual')")
        .bind(q).bind(a).execute(test.admin()).await.unwrap_err();
    assert_eq!(
        constraint_of(&error).1.as_deref(),
        Some("one_primary_contact")
    );
    sqlx::query("INSERT INTO crm.affiliation (person_id, company_id, is_primary_contact, source) VALUES ($1, $2, false, 'manual')")
        .bind(q).bind(a).execute(test.admin()).await.unwrap();
}

#[tokio::test]
async fn seeded_pipeline_stages_and_domain_rules() {
    let test = TestDb::new().await.unwrap();
    let pipeline = sqlx::query(
        "SELECT slug, name, value_mode, unit_field_key, lost_reasons FROM crm.pipeline",
    )
    .fetch_all(test.admin())
    .await
    .unwrap();
    assert_eq!(pipeline.len(), 1);
    let row = &pipeline[0];
    assert_eq!(row.get::<String, _>("slug"), "sales");
    assert_eq!(row.get::<String, _>("name"), "Sales");
    assert_eq!(row.get::<String, _>("value_mode"), "manual");
    assert_eq!(row.get::<Option<String>, _>("unit_field_key"), None);
    assert_eq!(
        row.get::<Vec<String>, _>("lost_reasons"),
        [
            "No budget",
            "Chose a competitor",
            "Building in-house",
            "No response",
            "Not a fit"
        ]
    );
    let stages: Vec<(String, i64, String)> =
        sqlx::query_as("SELECT key, position, kind FROM crm.stage ORDER BY position")
            .fetch_all(test.admin())
            .await
            .unwrap();
    assert_eq!(
        stages,
        [
            ("inbound", 0, "open"),
            ("contacted", 1, "open"),
            ("demo", 2, "open"),
            ("pilot", 3, "open"),
            ("won", 4, "won"),
            ("lost", 5, "lost"),
        ]
        .map(|(k, p, kind)| (k.to_owned(), p, kind.to_owned()))
    );
    let rules: Vec<(String, String)> = sqlx::query_as("SELECT pattern, kind FROM crm.domain_rule")
        .fetch_all(test.admin())
        .await
        .unwrap();
    for (pattern, kind) in [
        ("gmail.com", "free_mail"),
        ("googlemail.com", "free_mail"),
        ("outlook.com", "free_mail"),
        ("hotmail.com", "free_mail"),
        ("yahoo.com", "free_mail"),
        ("icloud.com", "free_mail"),
        ("proton.me", "free_mail"),
        ("mailinator.com", "disposable"),
        ("zoom.us", "ignored"),
        ("calendly.com", "ignored"),
        ("resource.calendar.google.com", "ignored"),
    ] {
        assert!(rules.contains(&(pattern.into(), kind.into())), "{pattern}");
    }
}

#[tokio::test]
async fn nine_seeded_fields_parse_with_the_shared_validator() {
    let test = TestDb::new().await.unwrap();
    let rows = sqlx::query("SELECT entity_type, key, label, type, options, required FROM crm.custom_field_def ORDER BY entity_type, position")
        .fetch_all(test.admin())
        .await
        .unwrap();
    assert_eq!(rows.len(), 9);
    let mut keys = Vec::new();
    for row in rows {
        let key: String = row.get("key");
        let def = FieldDef::parse(
            &key,
            &row.get::<String, _>("label"),
            &row.get::<String, _>("type"),
            row.get("options"),
            row.get("required"),
        )
        .unwrap();
        match key.as_str() {
            "seats" | "org_size" => {
                assert!(def.options.integer);
                assert_eq!(def.options.min.unwrap().as_i64(), Some(0));
            }
            "use_cases" => {
                assert!(def.options.allow_other);
                assert_eq!(
                    def.options.choices,
                    ["Sales", "Operations", "Support", "Marketing"]
                );
            }
            "support_channels" => {
                assert!(def.options.allow_other);
                assert_eq!(def.options.visible_if.unwrap().field, "use_cases");
            }
            _ => {}
        }
        keys.push((row.get::<String, _>("entity_type"), key));
    }
    keys.sort();
    assert_eq!(
        keys,
        [
            ("company", "existing_customer"),
            ("company", "industry"),
            ("company", "languages"),
            ("company", "org_size"),
            ("company", "regions"),
            ("company", "seats"),
            ("company", "support_channels"),
            ("company", "use_cases"),
            ("deal", "pilot_start"),
        ]
        .map(|(e, k)| (e.to_owned(), k.to_owned()))
    );
}

#[tokio::test]
async fn the_erasure_key_exists_and_is_32_bytes() {
    let test = TestDb::new().await.unwrap();
    let length: i32 =
        sqlx::query_scalar("SELECT octet_length(key) FROM crm.erasure_key WHERE id = 1")
            .fetch_one(test.admin())
            .await
            .unwrap();
    assert_eq!(length, 32);
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM crm.erasure_key")
        .fetch_one(test.admin())
        .await
        .unwrap();
    assert_eq!(count, 1);
}

#[tokio::test]
async fn crm_role_may_allocate_keys_of_its_three_prefixes() {
    let test = TestDb::new().await.unwrap();
    for prefix in ["c", "p", "d"] {
        let allowed: bool =
            sqlx::query_scalar("SELECT has_sequence_privilege('harness_crm', $1, 'USAGE')")
                .bind(format!("graph.key_seq_{prefix}"))
                .fetch_one(test.admin())
                .await
                .unwrap();
        assert!(allowed, "{prefix}");
    }
}

// ------------------------------------------------------------------------- signals (CC5 A2)

#[tokio::test]
async fn seven_signal_rules_are_seeded_with_valid_params() {
    let test = TestDb::new().await.unwrap();
    let rows =
        sqlx::query("SELECT key, enabled, params, cooldown_days FROM crm.signal_rule ORDER BY key")
            .fetch_all(test.admin())
            .await
            .unwrap();
    let keys: Vec<String> = rows.iter().map(|r| r.get("key")).collect();
    assert_eq!(
        keys,
        [
            "ab_decision",
            "ab_exposure",
            "pilot_activity_drop",
            "product_account_created",
            "product_health_dropped",
            "revenue_movement",
            "web_buying_signal"
        ]
    );
    for row in &rows {
        assert!(row.get::<bool, _>("enabled"));
        assert_eq!(row.get::<i64, _>("cooldown_days"), 7);
        assert!(row.get::<serde_json::Value, _>("params").is_object());
    }
    let params = |key: &str| {
        rows.iter()
            .find(|r| r.get::<String, _>("key") == key)
            .unwrap()
            .get::<serde_json::Value, _>("params")
    };
    assert_eq!(
        params("pilot_activity_drop"),
        serde_json::json!({"drop_pct": 40, "min_previous": 5, "stage_keys": ["pilot"]})
    );
    assert_eq!(
        params("product_health_dropped"),
        serde_json::json!({"states": ["at_risk", "dormant"], "stage_keys": ["pilot"], "paying": true})
    );
    assert_eq!(
        params("revenue_movement"),
        serde_json::json!({"notify_types": ["churn", "contraction"], "notify_at_or_below_cents": -20000})
    );
    let error = sqlx::query("INSERT INTO crm.signal_rule (key, project_id) VALUES ('made_up', '01930000-0000-7000-8000-00000000de01')")
        .execute(test.admin())
        .await
        .unwrap_err();
    assert_eq!(
        constraint_of(&error),
        (Some("23514".into()), Some("signal_rule_key_check".into()))
    );
}

#[rstest]
#[case::link_source(
    "INSERT INTO crm.company_account (namespace, account_id, company_id, link_source, status, linked_at, updated_at) VALUES ('quince', 'a1', $1, 'guess', 'linked', now(), now())",
    "company_account_link_source_check"
)]
#[case::link_status(
    "INSERT INTO crm.company_account (namespace, account_id, company_id, link_source, status, linked_at, updated_at) VALUES ('quince', 'a1', $1, 'auto', 'gone', now(), now())",
    "company_account_status_check"
)]
#[case::severity(
    "INSERT INTO crm.timeline_item (id, company_id, occurred_at, kind, source_module, visibility_ref, visibility_entity_id, dedupe_key, payload, updated_at, signal_rule_key, severity) VALUES (gen_random_uuid(), $1, now(), 'signal', 'web', 'C-1', $1, 'k', '{}', now(), 'web_buying_signal', 'loud')",
    "timeline_item_severity_check"
)]
#[case::signal_rule(
    "INSERT INTO crm.timeline_item (id, company_id, occurred_at, kind, source_module, visibility_ref, visibility_entity_id, dedupe_key, payload, updated_at, signal_rule_key, severity) VALUES (gen_random_uuid(), $1, now(), 'signal', 'web', 'C-1', $1, 'k', '{}', now(), 'made_up', 'info')",
    "timeline_item_rule_check"
)]
#[case::revenue_status(
    "INSERT INTO crm.revenue_customer (source_id, customer_ref, company_id, source_label, currency, mrr_cents, status, as_of) VALUES ('quince', 'c1', $1, 'Quince', 'USD', 100, 'gone', now())",
    "revenue_customer_status_check"
)]
#[case::revenue_interval(
    "INSERT INTO crm.revenue_customer (source_id, customer_ref, company_id, source_label, currency, mrr_cents, billing_interval, status, as_of) VALUES ('quince', 'c1', $1, 'Quince', 'USD', 100, 'week', 'paying', now())",
    "revenue_customer_billing_interval_check"
)]
#[case::product_health(
    "INSERT INTO crm.product_account (namespace, account_id, name, health) VALUES ('quince', 'a1', 'Kestrel', 'asleep')",
    "product_account_health_check"
)]
#[case::summary_health(
    "INSERT INTO crm.company_summary (company_id, refreshed_at, product_health) VALUES ($1, now(), 'asleep')",
    "company_summary_health_check"
)]
#[case::summary_billing(
    "INSERT INTO crm.company_summary (company_id, refreshed_at, billing_status) VALUES ($1, now(), 'gone')",
    "company_summary_billing_check"
)]
#[tokio::test]
async fn signal_checks_refuse_bad_rows(#[case] sql: &str, #[case] constraint: &str) {
    let test = TestDb::new().await.unwrap();
    let company_id = company(&test, 1).await;
    let error = sqlx::query(sqlx::AssertSqlSafe(sql.to_owned()))
        .bind(company_id)
        .execute(test.admin())
        .await
        .unwrap_err();
    assert_eq!(
        constraint_of(&error),
        (Some("23514".into()), Some(constraint.into()))
    );
}

#[tokio::test]
async fn signal_state_tables_have_one_row_per_key() {
    let test = TestDb::new().await.unwrap();
    let company_id = company(&test, 1).await;
    let twice = |sql: &'static str| {
        let test = &test;
        async move {
            let run = || async {
                sqlx::query(sql)
                    .bind(company_id)
                    .execute(test.admin())
                    .await
            };
            run().await.unwrap();
            let error = run().await.unwrap_err();
            assert_eq!(
                error.as_database_error().unwrap().code().as_deref(),
                Some("23505"),
                "{sql}"
            );
        }
    };
    twice("INSERT INTO crm.company_account (namespace, account_id, company_id, link_source, status, linked_at, updated_at) VALUES ('quince', 'a1', $1, 'auto', 'linked', now(), now())").await;
    twice("INSERT INTO crm.product_account (namespace, account_id, name) VALUES ('quince', 'a1', 'Kestrel')").await;
    twice("INSERT INTO crm.account_usage (namespace, account_id, date, active_users_7d, as_of) VALUES ('quince', 'a1', '2026-10-27', 3, now())").await;
    twice("INSERT INTO crm.feed_event (event_id, part) VALUES ('019a2000-0000-7000-8000-000000000001', 'C-1')").await;
    twice("INSERT INTO crm.revenue_customer (source_id, customer_ref, source_label, currency, mrr_cents, status, as_of) VALUES ('quince', 'c1', 'Quince', 'USD', 100, 'paying', now())").await;
    twice("INSERT INTO crm.signal_fire (rule_key, company_id, last_fired_at) VALUES ('web_buying_signal', $1, now())").await;
    // The same event with another part is a different fact.
    sqlx::query("INSERT INTO crm.feed_event (event_id, part) VALUES ('019a2000-0000-7000-8000-000000000001', 'C-2')")
        .execute(test.admin())
        .await
        .unwrap();
}

#[tokio::test]
async fn the_summary_and_item_columns_for_signals_exist() {
    let test = TestDb::new().await.unwrap();
    for (table, columns) in [
        (
            "company_summary",
            &[
                "web_views_7d",
                "web_people_7d",
                "product_active_users_7d",
                "product_health",
                "mrr_cents",
                "mrr_currency",
                "seats",
                "plan",
                "billing_status",
                "paying_since",
                "customer_of",
            ][..],
        ),
        ("timeline_item", &["source_as_of"][..]),
    ] {
        for column in columns {
            let found: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM information_schema.columns WHERE table_schema = 'crm' AND table_name = $1 AND column_name = $2)",
            )
            .bind(table)
            .bind(*column)
            .fetch_one(test.admin())
            .await
            .unwrap();
            assert!(found, "{table}.{column}");
        }
    }
    let index: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM pg_indexes WHERE schemaname = 'crm' AND indexname = 'tl_open_signals')",
    )
    .fetch_one(test.admin())
    .await
    .unwrap();
    assert!(index);
}

/// F4-5: every check added `NOT VALID` is validated by a following migration.
#[tokio::test]
async fn no_crm_check_constraint_is_left_not_validated() {
    let test = TestDb::new().await.unwrap();
    let open: Vec<String> = sqlx::query_scalar(
        "SELECT c.conname FROM pg_constraint c JOIN pg_namespace n ON n.oid = c.connamespace \
         WHERE n.nspname = 'crm' AND c.contype = 'c' AND NOT c.convalidated ORDER BY c.conname",
    )
    .fetch_all(test.admin())
    .await
    .unwrap();
    assert!(open.is_empty(), "not validated: {open:?}");
}

/// PF-28: the hot-row table keeps free page space and vacuums early (reloptions migration).
#[tokio::test]
async fn deal_sets_hot_row_reloptions() {
    let test = TestDb::new().await.unwrap();
    let options: Vec<String> = sqlx::query_scalar(
        "SELECT unnest(reloptions) FROM pg_class WHERE oid = 'crm.deal'::regclass ORDER BY 1",
    )
    .fetch_all(test.admin())
    .await
    .unwrap();
    assert!(
        options.iter().any(|o| o.starts_with("fillfactor=")),
        "{options:?}"
    );
    assert!(
        options
            .iter()
            .any(|o| o.starts_with("autovacuum_vacuum_scale_factor=")),
        "{options:?}"
    );
}

/// Retention plan D7: the autovacuum and fillfactor profile of every approved `crm` table.
#[tokio::test]
async fn crm_tables_carry_their_autovacuum_profile() {
    let test = wrapt_testkit::TestDb::new().await.unwrap();
    let cases: &[(&str, &[&str])] = &[
        (
            "crm.signal_delivery",
            &[
                "autovacuum_analyze_scale_factor=0.5",
                "autovacuum_vacuum_scale_factor=0",
                "autovacuum_vacuum_threshold=50",
                "fillfactor=50",
            ],
        ),
        (
            "crm.tool_request",
            &[
                "autovacuum_vacuum_scale_factor=0.01",
                "autovacuum_vacuum_threshold=100",
                "fillfactor=70",
            ],
        ),
        (
            "crm.account_usage",
            &[
                "autovacuum_vacuum_scale_factor=0.01",
                "autovacuum_vacuum_threshold=100",
                "fillfactor=70",
            ],
        ),
        (
            "crm.company_summary",
            &["autovacuum_vacuum_scale_factor=0.02", "fillfactor=80"],
        ),
        (
            "crm.product_account",
            &["autovacuum_vacuum_scale_factor=0.02", "fillfactor=80"],
        ),
        (
            "crm.meeting_state",
            &["autovacuum_vacuum_scale_factor=0.02", "fillfactor=80"],
        ),
        (
            "crm.web_day_asof",
            &["autovacuum_vacuum_scale_factor=0.02", "fillfactor=80"],
        ),
        (
            "crm.processed_event",
            &[
                "autovacuum_analyze_scale_factor=0.1",
                "autovacuum_vacuum_insert_scale_factor=0.05",
                "autovacuum_vacuum_scale_factor=0.02",
            ],
        ),
        (
            "crm.merge_record",
            &[
                "autovacuum_analyze_scale_factor=0.05",
                "autovacuum_vacuum_insert_scale_factor=0.05",
                "autovacuum_vacuum_scale_factor=0.02",
            ],
        ),
        (
            "crm.timeline_item",
            &[
                "autovacuum_analyze_scale_factor=0.05",
                "autovacuum_vacuum_insert_scale_factor=0.05",
                "autovacuum_vacuum_scale_factor=0.05",
            ],
        ),
        (
            "crm.person",
            &[
                "autovacuum_analyze_scale_factor=0.05",
                "autovacuum_vacuum_scale_factor=0.05",
            ],
        ),
        (
            "crm.linked_task",
            &[
                "autovacuum_analyze_scale_factor=0.05",
                "autovacuum_vacuum_scale_factor=0.05",
            ],
        ),
        (
            "crm.revenue_customer",
            &[
                "autovacuum_analyze_scale_factor=0.05",
                "autovacuum_vacuum_scale_factor=0.05",
            ],
        ),
        (
            "crm.company_account",
            &[
                "autovacuum_analyze_scale_factor=0.05",
                "autovacuum_vacuum_scale_factor=0.05",
            ],
        ),
    ];
    for (table, expected) in cases {
        let mut options: Vec<String> =
            sqlx::query_scalar("SELECT unnest(reloptions) FROM pg_class WHERE oid = $1::regclass")
                .bind(table)
                .fetch_all(test.admin())
                .await
                .unwrap();
        options.sort();
        assert_eq!(options, *expected, "{table}");
    }
}

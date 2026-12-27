//! The company merge (CC6 B2, D1 to D9): moves, field choices, deal conflicts, preconditions,
//! chains, events, redirects, late writers, delete/restore/purge with merged rows.

use std::sync::Arc;

use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
use wrapt_crm_api::{CrmError, MergeCompany, SignalFeed};

use crate::support::{Fx, Script, admin, cmd, member, pii_member, user};
use wrapt_core::actor::AgentKind;

fn at(fx: &Fx, when: &str) {
    fx.clock.set(when.parse().unwrap());
}

fn merge(into: &str) -> MergeCompany {
    cmd(json!({"into": into}))
}

fn merge_with(body: Value) -> MergeCompany {
    cmd(body)
}

async fn cid(fx: &Fx, n: i64) -> Uuid {
    sqlx::query_scalar("SELECT id FROM crm.company WHERE number = $1")
        .bind(n)
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

async fn did(fx: &Fx, n: i64) -> Uuid {
    sqlx::query_scalar("SELECT id FROM crm.deal WHERE number = $1")
        .bind(n)
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

/// C-1 "Kestrel Robotics" (survivor) and C-2 "Kestrel Robotics Ltd" (loser), each with an Inbound
/// deal (D-1, D-2), a shared contact, a primary contact each, and one row in every table the
/// merge moves.
async fn world_on(fx: &Fx) {
    let cx = fx.cx(pii_member(1));
    fx.service
        .create_company(
            &cx,
            cmd(json!({
                "name": "Kestrel Robotics", "website": "https://kestrel-robotics.example",
                "domains": ["kestrel.example"], "owner_id": user(2), "deal": {}
            })),
        )
        .await
        .unwrap();
    fx.service
        .create_company(
            &cx,
            cmd(json!({
                "name": "Kestrel Robotics Ltd", "website": "https://kestrel-ltd.example",
                "domains": ["kestrel-ltd-eu.example"], "source": "Conference", "deal": {}
            })),
        )
        .await
        .unwrap();
    // P-1 works at both (the survivor's row has no title); P-2 is the survivor's primary
    // contact, P-3 the loser's.
    fx.service
        .add_contact(
            &cx,
            "C-1",
            cmd(json!({"person": {"full_name": "Jonas Example", "emails": [{"email": "jonas@kestrel.example"}]}})),
        )
        .await
        .unwrap();
    fx.service
        .add_contact(&cx, "C-2", cmd(json!({"person": "P-1", "title": "CTO"})))
        .await
        .unwrap();
    fx.service
        .add_contact(
            &cx,
            "C-1",
            cmd(json!({"person": {"full_name": "Ada Example", "emails": [{"email": "ada@kestrel.example"}]}, "is_primary_contact": true})),
        )
        .await
        .unwrap();
    fx.service
        .add_contact(
            &cx,
            "C-2",
            cmd(json!({"person": {"full_name": "Mila Example", "emails": [{"email": "mila@kestrel-ltd.example"}]}, "is_primary_contact": true})),
        )
        .await
        .unwrap();
    let (loser, survivor) = (cid(fx, 2).await, cid(fx, 1).await);
    let admin = fx.test.admin();
    // An account, cooldowns (the survivor's is the earlier one), a linked task, a suggestion, a
    // revenue customer, an override and a decision that name the loser.
    sqlx::query("INSERT INTO crm.company_account (namespace, account_id, company_id, link_source, status, linked_at, updated_at) VALUES ('quince', 'ws-9', $1, 'manual', 'linked', now(), now())")
        .bind(loser).execute(admin).await.unwrap();
    for (company, when) in [
        (loser, "2026-10-20T00:00:00Z"),
        (survivor, "2026-10-10T00:00:00Z"),
    ] {
        sqlx::query("INSERT INTO crm.signal_fire (rule_key, company_id, last_fired_at) VALUES ('web_buying_signal', $1, $2::timestamptz)")
            .bind(company).bind(when).execute(admin).await.unwrap();
    }
    sqlx::query("INSERT INTO crm.signal_fire (rule_key, company_id, last_fired_at) VALUES ('ab_decision', $1, '2026-10-01T00:00:00Z')")
        .bind(loser).execute(admin).await.unwrap();
    sqlx::query("INSERT INTO crm.linked_task (task_id, task_key, company_id, deal_id, via, status, task_version, set_at, updated_at) VALUES ($1, 'T-77', $2, $3, 'source', 'todo', 1, now(), now())")
        .bind(Uuid::now_v7()).bind(loser).bind(did(fx, 2).await).execute(admin).await.unwrap();
    sqlx::query("INSERT INTO crm.company_suggestion (domain, derived_name, state, created_at, company_id) VALUES ('ltd-suggested.example', 'Ltd', 'added', now(), $1)")
        .bind(loser).execute(admin).await.unwrap();
    sqlx::query("INSERT INTO crm.revenue_customer (source_id, customer_ref, company_id, source_label, currency, mrr_cents, status, as_of) VALUES ('quince', 'cus_9', $1, 'Quince', 'USD', 45000, 'paying', now())")
        .bind(loser).execute(admin).await.unwrap();
    sqlx::query("INSERT INTO crm.match_override (id, subject_kind, subject_key, target_ref, created_by) VALUES ($1, 'domain', 'kestrel-ltd.example', 'C-2', $2)")
        .bind(Uuid::now_v7()).bind(user(1).as_uuid()).execute(admin).await.unwrap();
    sqlx::query("INSERT INTO crm.match_decision (id, subject_kind, subject_key, caller, result_ref, rule, at) VALUES ($1, 'domain', 'kestrel-ltd.example', 'user', 'C-2', 'domain', now())")
        .bind(Uuid::now_v7()).execute(admin).await.unwrap();
    // Timeline rows whose keys embed the company id: one the survivor has no twin of, and one it
    // has (both stay).
    for (company, day) in [
        (loser, "2026-10-20"),
        (loser, "2026-10-21"),
        (survivor, "2026-10-21"),
    ] {
        sqlx::query("INSERT INTO crm.timeline_item (id, company_id, occurred_at, kind, source_module, visibility_ref, visibility_entity_id, dedupe_key, payload, updated_at) VALUES ($1, $2, $3::timestamptz, 'web.day', 'web', $4, $2, $5, '{\"pageviews\": 3, \"people\": 1}', now())")
            .bind(Uuid::now_v7()).bind(company).bind(format!("{day}T00:00:00Z"))
            .bind(if company == loser { "C-2" } else { "C-1" })
            .bind(format!("web.day:{company}:{day}"))
            .execute(admin).await.unwrap();
    }
    fx.drain().await;
}

async fn world() -> Fx {
    let fx = Fx::new().await;
    world_on(&fx).await;
    fx
}

fn admin_cx(fx: &Fx) -> wrapt_core::Ctx {
    fx.cx(admin(1))
}

async fn merge_ok(fx: &Fx, from: &str, body: MergeCompany) -> wrapt_crm_api::Company {
    fx.service
        .merge_company(&admin_cx(fx), from, body, None)
        .await
        .unwrap()
}

// -------------------------------------------------------------------------------- happy path

/// Every column that can name a company, with the loser's id or key bound as `$1`.
const REFERENCES: &[&str] = &[
    "SELECT count(*) FROM crm.company_domain WHERE company_id = $1",
    "SELECT count(*) FROM crm.affiliation WHERE company_id = $1",
    "SELECT count(*) FROM crm.company_account WHERE company_id = $1",
    "SELECT count(*) FROM crm.timeline_item WHERE company_id = $1 OR visibility_entity_id = $1",
    "SELECT count(*) FROM crm.signal_fire WHERE company_id = $1",
    "SELECT count(*) FROM crm.linked_task WHERE company_id = $1",
    "SELECT count(*) FROM crm.company_suggestion WHERE company_id = $1",
    "SELECT count(*) FROM crm.revenue_customer WHERE company_id = $1",
    "SELECT count(*) FROM crm.company_summary WHERE company_id = $1",
    "SELECT count(*) FROM crm.deal WHERE company_id = $1",
    "SELECT count(*) FROM crm.field_source WHERE entity_id = $1",
    "SELECT count(*) FROM graph.link WHERE from_id = $1 OR to_id = $1",
    "SELECT count(*) FROM crm.company WHERE merged_into_id = $1",
];

#[tokio::test]
async fn a_merge_leaves_no_reference_to_the_loser_and_gives_the_survivor_the_union() {
    let fx = world().await;
    let (loser, survivor) = (cid(&fx, 2).await, cid(&fx, 1).await);
    let merged = merge_ok(&fx, "C-2", merge("C-1")).await;
    assert_eq!(merged.key, "C-1");
    assert_eq!(merged.redirected_from, None);
    for statement in REFERENCES {
        let n: i64 = sqlx::query_scalar(*statement)
            .bind(loser)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
        assert_eq!(n, 0, "{statement}");
    }
    for statement in [
        "SELECT count(*) FROM crm.match_override WHERE target_ref = $1",
        "SELECT count(*) FROM crm.match_decision WHERE result_ref = $1",
    ] {
        let n: i64 = sqlx::query_scalar(statement)
            .bind("C-2")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
        assert_eq!(n, 0, "{statement}");
    }
    let overrides: Vec<String> = sqlx::query_scalar("SELECT target_ref FROM crm.match_override")
        .fetch_all(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(overrides, ["C-1"]);
    // The loser row is a tombstone that keeps its name.
    let row = sqlx::query("SELECT status, merged_into_id, name FROM crm.company WHERE id = $1")
        .bind(loser)
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(row.get::<String, _>("status"), "merged");
    assert_eq!(row.get::<Option<Uuid>, _>("merged_into_id"), Some(survivor));
    assert_eq!(row.get::<String, _>("name"), "Kestrel Robotics Ltd");
    // Domains: all four, one primary (the survivor's).
    let domains: Vec<(String, bool)> = sqlx::query_as(
        "SELECT domain, is_primary FROM crm.company_domain WHERE company_id = $1 ORDER BY domain",
    )
    .bind(survivor)
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(domains.len(), 4, "{domains:?}");
    assert_eq!(domains.iter().filter(|(_, p)| *p).count(), 1);
    assert!(
        domains
            .iter()
            .any(|(d, p)| d == "kestrel-robotics.example" && *p)
    );
    // Contacts: the shared person once (title from the loser), two different primaries are
    // reduced to the survivor's.
    let contacts: Vec<(i64, Option<String>, bool)> = sqlx::query_as(
        "SELECT p.number, a.title, a.is_primary_contact FROM crm.affiliation a \
         JOIN crm.person p ON p.id = a.person_id WHERE a.company_id = $1 ORDER BY p.number",
    )
    .bind(survivor)
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(
        contacts,
        [
            (1, Some("CTO".into()), false),
            (2, None, true),
            (3, None, false)
        ]
    );
    // The accounts and the cooldown (the later one wins).
    let account: Uuid =
        sqlx::query_scalar("SELECT company_id FROM crm.company_account WHERE account_id = 'ws-9'")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(account, survivor);
    let fires: Vec<(String, String)> = sqlx::query_as(
        "SELECT rule_key, last_fired_at::text FROM crm.signal_fire WHERE company_id = $1 ORDER BY rule_key",
    )
    .bind(survivor)
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(fires.len(), 2);
    assert!(
        fires
            .iter()
            .any(|(k, t)| k == "ab_decision" && t.starts_with("2026-10-01"))
    );
    assert!(
        fires
            .iter()
            .any(|(k, t)| k == "web_buying_signal" && t.starts_with("2026-10-20"))
    );
    // Timeline keys that embed the loser's id follow, except where the survivor has the key.
    let keys: Vec<String> = sqlx::query_scalar(
        "SELECT dedupe_key FROM crm.timeline_item WHERE kind = 'web.day' AND company_id = $1 ORDER BY dedupe_key",
    )
    .bind(survivor)
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(keys.len(), 3);
    assert!(keys.contains(&format!("web.day:{survivor}:2026-10-20")));
    // works_at links point at the survivor for every contact, none at the loser.
    let works_at: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM graph.link l JOIN graph.entity c ON c.id = l.to_id \
         WHERE l.kind = 'works_at' AND c.prefix = 'C' AND c.number = 1",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(works_at, 3);
    // The merge record holds both sides and what moved.
    let record =
        sqlx::query("SELECT entity, from_id, into_id, snapshot, moved FROM crm.merge_record")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(record.get::<String, _>("entity"), "company");
    assert_eq!(record.get::<Uuid, _>("from_id"), loser);
    let snapshot: Value = record.get("snapshot");
    assert_eq!(snapshot["from"]["company"]["name"], "Kestrel Robotics Ltd");
    assert_eq!(snapshot["into"]["company"]["name"], "Kestrel Robotics");
    assert_eq!(snapshot["from"]["domains"].as_array().unwrap().len(), 2);
    let moved: Value = record.get("moved");
    assert_eq!(moved["company_domain"].as_array().unwrap().len(), 2);
    assert_eq!(
        moved["demoted_primary_contact"].as_array().unwrap().len(),
        1
    );
}

// ---------------------------------------------------------------------------------- fields

#[tokio::test]
async fn fields_follow_the_default_rule_and_explicit_choices_with_their_provenance() {
    let fx = world().await;
    // The loser's name came from an import; its source text from the conference list.
    let loser = cid(&fx, 2).await;
    sqlx::query("UPDATE crm.field_source SET source_kind = 'import', source_ref = 'import-7' WHERE entity_id = $1 AND field_key = 'name'")
        .bind(loser).execute(fx.test.admin()).await.unwrap();
    let preview = fx
        .service
        .merge_preview_company(&admin_cx(&fx), "C-2", "C-1")
        .await
        .unwrap();
    assert!(preview.blocked.is_none());
    let keys: Vec<&str> = preview.fields.iter().map(|f| f.key.as_str()).collect();
    assert_eq!(keys, ["name", "website", "owner_id", "source"]);
    let side = |k: &str| preview.fields.iter().find(|f| f.key == k).unwrap().default;
    assert_eq!(side("name"), wrapt_crm_api::MergeSide::Survivor);
    assert_eq!(
        side("source"),
        wrapt_crm_api::MergeSide::Loser,
        "the survivor has none"
    );
    assert_eq!(preview.moves.domains, 2);
    assert_eq!(preview.moves.contacts, 3 - 1);
    assert_eq!(preview.deal_conflicts.len(), 1);
    // Default merge, with one explicit choice: the loser's name, with its provenance.
    let merged = merge_ok(
        &fx,
        "C-2",
        merge_with(json!({"into": "C-1", "fields": {"name": "loser"}})),
    )
    .await;
    assert_eq!(merged.name, "Kestrel Robotics Ltd");
    assert_eq!(merged.source.as_deref(), Some("Conference"));
    assert_eq!(
        merged.website.as_deref(),
        Some("https://kestrel-robotics.example")
    );
    let rows: Vec<(String, String, Option<String>)> = sqlx::query_as(
        "SELECT field_key, source_kind, source_ref FROM crm.field_source WHERE entity_id = $1 \
         AND field_key IN ('name', 'source') ORDER BY field_key",
    )
    .bind(cid(&fx, 1).await)
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(
        rows[0],
        ("name".into(), "import".into(), Some("import-7".into()))
    );
    assert_eq!(rows[1].0, "source");
    // The graph title follows the chosen name.
    let title: String =
        sqlx::query_scalar("SELECT title FROM graph.entity WHERE prefix = 'C' AND number = 1")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(title, "Kestrel Robotics Ltd");
}

#[tokio::test]
async fn an_unknown_field_is_a_422() {
    let fx = world().await;
    let error = fx
        .service
        .merge_company(
            &admin_cx(&fx),
            "C-2",
            merge_with(json!({"into": "C-1", "fields": {"phone": "loser"}})),
            None,
        )
        .await
        .unwrap_err();
    let CrmError::Invalid(errors) = error else {
        panic!("{error:?}")
    };
    assert_eq!(errors[0].pointer, "/fields/phone");
    assert_eq!(fx.count("company").await, 2);
    assert_eq!(
        fx.scalar::<String>("SELECT status FROM crm.company WHERE number = 2")
            .await,
        "active"
    );
}

// ----------------------------------------------------------------------------------- deals

#[tokio::test]
async fn two_open_deals_in_one_pipeline_default_to_the_survivors_and_move_what_hangs_on_the_other()
{
    let fx = world().await;
    let (d1, d2) = (did(&fx, 1).await, did(&fx, 2).await);
    sqlx::query("INSERT INTO crm.timeline_item (id, company_id, deal_id, occurred_at, kind, source_module, visibility_ref, visibility_entity_id, dedupe_key, payload, updated_at) VALUES ($1, $2, $3, now(), 'task.created', 'tasks', 'T-77', $1, 'task:t77:created', '{}', now())")
        .bind(Uuid::now_v7()).bind(cid(&fx, 2).await).bind(d2).execute(fx.test.admin()).await.unwrap();
    let merged = merge_ok(&fx, "C-2", merge("C-1")).await;
    assert_eq!(merged.deals.len(), 1, "{:?}", merged.deals);
    assert_eq!(merged.deals[0].key, "D-1");
    let row = sqlx::query(
        "SELECT status, merged_into_id, company_id, closed_at FROM crm.deal WHERE number = 2",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(row.get::<String, _>("status"), "merged");
    assert_eq!(row.get::<Option<Uuid>, _>("merged_into_id"), Some(d1));
    assert_eq!(row.get::<Uuid, _>("company_id"), cid(&fx, 1).await);
    assert!(
        row.get::<Option<wrapt_core::Timestamp>, _>("closed_at")
            .is_none()
    );
    // The timeline item and the linked task moved to the surviving deal.
    let item_deal: Uuid = sqlx::query_scalar(
        "SELECT deal_id FROM crm.timeline_item WHERE dedupe_key = 'task:t77:created'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(item_deal, d1);
    let task_deal: Uuid =
        sqlx::query_scalar("SELECT deal_id FROM crm.linked_task WHERE task_key = 'T-77'")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(task_deal, d1);
    // D-2 resolves to D-1 through the graph and through get_deal.
    let graph_target: Uuid = sqlx::query_scalar(
        "SELECT merged_into FROM graph.entity WHERE prefix = 'D' AND number = 2",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(graph_target, d1);
    let deal = fx.service.deal(&fx.cx(member(1)), "D-2").await.unwrap();
    assert_eq!(deal.key, "D-1");
    assert_eq!(deal.redirected_from.as_deref(), Some("D-2"));
    let survivor = fx.service.deal(&fx.cx(member(1)), "D-1").await.unwrap();
    assert_eq!(survivor.redirected_from, None);
    // The payload lists the merged deal.
    let events = fx.events("crm.company.merged").await;
    let payload: Value = events[0].get("payload");
    assert_eq!(payload["merged_deals"][0]["from"]["ref"], "D-2");
    assert_eq!(payload["merged_deals"][0]["into"]["ref"], "D-1");
    assert_eq!(payload["moved_deals"], json!([]));
}

#[tokio::test]
async fn an_explicit_deal_survivor_moves_the_losers_deal_and_merges_the_survivors() {
    let fx = world().await;
    let pipeline = fx
        .service
        .deal(&fx.cx(member(1)), "D-2")
        .await
        .unwrap()
        .pipeline;
    // Unknown pipeline and a deal outside the pair are 422.
    for body in [
        json!({"into": "C-1", "deal_survivors": [{"pipeline": "nope", "deal": "D-2"}]}),
        json!({"into": "C-1", "deal_survivors": [{"pipeline": pipeline, "deal": "D-9"}]}),
    ] {
        let error = fx
            .service
            .merge_company(&admin_cx(&fx), "C-2", merge_with(body), None)
            .await
            .unwrap_err();
        assert!(matches!(error, CrmError::Invalid(_)), "{error:?}");
    }
    merge_ok(
        &fx,
        "C-2",
        merge_with(
            json!({"into": "C-1", "deal_survivors": [{"pipeline": pipeline, "deal": "D-2"}]}),
        ),
    )
    .await;
    let rows: Vec<(i64, String, Uuid)> =
        sqlx::query_as("SELECT number, status, company_id FROM crm.deal ORDER BY number")
            .fetch_all(fx.test.admin())
            .await
            .unwrap();
    let c1 = cid(&fx, 1).await;
    assert_eq!(rows, [(1, "merged".into(), c1), (2, "open".into(), c1)]);
    let payload: Value = fx.events("crm.company.merged").await[0].get("payload");
    assert_eq!(payload["moved_deals"][0]["ref"], "D-2");
    assert_eq!(payload["merged_deals"][0]["from"]["ref"], "D-1");
    // The deal's company link in the graph points at the survivor.
    let link: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM graph.link l JOIN graph.entity d ON d.id = l.from_id \
         JOIN graph.entity c ON c.id = l.to_id WHERE l.kind = 'deal_of' AND d.prefix = 'D' \
         AND d.number = 2 AND c.prefix = 'C' AND c.number = 1",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(link, 1);
}

#[tokio::test]
async fn closed_deals_move_unchanged() {
    let fx = world().await;
    let cx = fx.cx(member(1));
    fx.service
        .close_deal(&cx, "D-2", cmd(json!({"outcome": "won"})), None)
        .await
        .unwrap();
    let merged = merge_ok(&fx, "C-2", merge("C-1")).await;
    let keys: Vec<(&str, String)> = merged
        .deals
        .iter()
        .map(|d| (d.key.as_str(), format!("{:?}", d.status)))
        .collect();
    assert_eq!(keys, [("D-1", "Open".into()), ("D-2", "Won".into())]);
    assert_eq!(fx.events("crm.company.merged").await.len(), 1);
}

/// C-1 (survivor, 100 seats, no deal) and C-2 (loser, 60 seats, an open deal D-1).
async fn seats_world() -> Fx {
    let fx = Fx::new().await;
    let cx = fx.cx(pii_member(1));
    fx.service
        .create_company(
            &cx,
            cmd(
                json!({"name": "Heron Systems", "domains": ["heron.example"],
                       "custom": {"seats": 100}}),
            ),
        )
        .await
        .unwrap();
    fx.service
        .create_company(
            &cx,
            cmd(
                json!({"name": "Heron Systems Ltd", "domains": ["heron-ltd.example"],
                       "custom": {"seats": 60}, "deal": {}}),
            ),
        )
        .await
        .unwrap();
    fx
}

#[tokio::test]
async fn a_moved_open_deal_takes_its_value_from_the_survivors_final_fields() {
    let fx = seats_world().await;
    let cx = fx.cx(member(1));
    // CP3c: only a priced deal has a computed value; $50 a seat a month.
    fx.catalog.put(crate::support::per_unit_price(
        "price_team",
        "prod_team",
        5000,
        "month",
    ));
    fx.service
        .update_pipeline(
            &fx.cx(crate::support::admin(9)),
            "sales",
            cmd(crate::pricing_deals::rule(
                crate::pricing_deals::team_offer(),
            )),
            None,
        )
        .await
        .unwrap();
    crate::pricing_deals::patch(&fx, "D-1", json!({"price_id": "price_team"}))
        .await
        .unwrap();
    assert_eq!(
        fx.service.deal(&cx, "D-1").await.unwrap().value_cents,
        Some(300_000)
    );
    merge_ok(&fx, "C-2", merge("C-1")).await;
    let deal = fx.service.deal(&cx, "D-1").await.unwrap();
    assert_eq!(deal.value_cents, Some(500_000));
    let last: Value = fx
        .events("crm.deal.updated")
        .await
        .last()
        .unwrap()
        .get("payload");
    assert_eq!(
        last["changes"]["value_cents"]["to"],
        json!(500_000),
        "{last}"
    );
}

#[tokio::test]
async fn moved_won_and_manual_deals_keep_their_values() {
    let fx = seats_world().await;
    let cx = fx.cx(member(1));
    fx.service
        .update_deal(&cx, "D-1", cmd(json!({"value_cents": 360_000})), None)
        .await
        .unwrap();
    fx.service
        .close_deal(&cx, "D-1", cmd(json!({"outcome": "won"})), None)
        .await
        .unwrap();
    fx.service
        .create_deal(&cx, cmd(json!({"company": "C-2"})))
        .await
        .unwrap();
    fx.service
        .update_deal(&cx, "D-2", cmd(json!({"value_cents": 1_000})), None)
        .await
        .unwrap();
    merge_ok(&fx, "C-2", merge("C-1")).await;
    assert_eq!(
        fx.service.deal(&cx, "D-1").await.unwrap().value_cents,
        Some(360_000)
    );
    assert_eq!(
        fx.service.deal(&cx, "D-2").await.unwrap().value_cents,
        Some(1_000)
    );
}

// ----------------------------------------------------------------------------- preconditions

#[tokio::test]
async fn preconditions_are_checked_with_their_codes() {
    let fx = world().await;
    let a = admin_cx(&fx);
    let svc = &fx.service;
    // Self and unknown survivor.
    let e = svc
        .merge_company(&a, "C-2", merge("C-2"), None)
        .await
        .unwrap_err();
    assert!(
        matches!(e, CrmError::Invalid(ref v) if v[0].pointer == "/into"),
        "{e:?}"
    );
    let e = svc
        .merge_company(&a, "C-2", merge("C-99"), None)
        .await
        .unwrap_err();
    assert_eq!(e, CrmError::NotFound);
    // Members and agents are refused.
    let e = svc
        .merge_company(&fx.cx(member(1)), "C-2", merge("C-1"), None)
        .await
        .unwrap_err();
    assert_eq!(e, CrmError::Forbidden);
    let e = svc
        .merge_company(
            &fx.agent_cx(AgentKind::Thread, true),
            "C-2",
            merge("C-1"),
            Some(wrapt_core::Version::INITIAL),
        )
        .await
        .unwrap_err();
    assert_eq!(e, CrmError::Forbidden);
    let e = svc
        .merge_preview_company(&fx.cx(member(1)), "C-2", "C-1")
        .await
        .unwrap_err();
    assert_eq!(e, CrmError::Forbidden);
    // A stale If-Match.
    let e = svc
        .merge_company(
            &a,
            "C-2",
            merge("C-1"),
            Some(serde_json::from_value(json!(99)).unwrap()),
        )
        .await
        .unwrap_err();
    assert!(matches!(e, CrmError::VersionConflict { .. }), "{e:?}");
    // ACL mismatch, also shown by the preview.
    sqlx::query("UPDATE crm.company SET visibility = 'restricted', acl_principals = ARRAY[$1]::uuid[] WHERE number = 2")
        .bind(user(1).as_uuid()).execute(fx.test.admin()).await.unwrap();
    let e = svc
        .merge_company(&a, "C-2", merge("C-1"), None)
        .await
        .unwrap_err();
    assert_eq!(
        e,
        CrmError::MergeRefused {
            code: "acl_mismatch"
        }
    );
    let preview = svc.merge_preview_company(&a, "C-2", "C-1").await.unwrap();
    assert_eq!(preview.blocked.unwrap().code, "acl_mismatch");
    sqlx::query(
        "UPDATE crm.company SET visibility = 'org', acl_principals = '{}' WHERE number = 2",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
    // Deleted.
    fx.service
        .create_company(&fx.cx(member(1)), cmd(json!({"name": "Tessellate AI"})))
        .await
        .unwrap();
    svc.delete_company(&fx.cx(member(1)), "C-3", None)
        .await
        .unwrap();
    let e = svc
        .merge_company(&a, "C-3", merge("C-1"), None)
        .await
        .unwrap_err();
    assert_eq!(e, CrmError::MergeRefused { code: "deleted" });
    // Already merged, as loser and as survivor.
    merge_ok(&fx, "C-2", merge("C-1")).await;
    let e = svc
        .merge_company(&a, "C-2", merge("C-1"), None)
        .await
        .unwrap_err();
    assert_eq!(
        e,
        CrmError::AlreadyMerged {
            survivor: "C-1".into()
        }
    );
    fx.service
        .create_company(&fx.cx(member(1)), cmd(json!({"name": "Orbit Labs"})))
        .await
        .unwrap();
    let e = svc
        .merge_company(&a, "C-4", merge("C-2"), None)
        .await
        .unwrap_err();
    assert_eq!(
        e,
        CrmError::AlreadyMerged {
            survivor: "C-1".into()
        }
    );
}

#[tokio::test]
async fn a_chain_is_one_hop() {
    let fx = world().await;
    fx.service
        .create_company(&fx.cx(member(1)), cmd(json!({"name": "Orbit Labs"})))
        .await
        .unwrap();
    merge_ok(&fx, "C-2", merge("C-1")).await;
    merge_ok(&fx, "C-1", merge("C-3")).await;
    let c3 = cid(&fx, 3).await;
    let into: Vec<(i64, Option<Uuid>)> =
        sqlx::query_as("SELECT number, merged_into_id FROM crm.company ORDER BY number")
            .fetch_all(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(into, [(1, Some(c3)), (2, Some(c3)), (3, None)]);
    let graph: Vec<Option<Uuid>> = sqlx::query_scalar(
        "SELECT merged_into FROM graph.entity WHERE prefix = 'C' ORDER BY number",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(graph, [Some(c3), Some(c3), None]);
    let company = fx.service.company(&fx.cx(member(1)), "C-2").await.unwrap();
    assert_eq!(company.key, "C-3");
    assert_eq!(company.redirected_from.as_deref(), Some("C-2"));
}

// -------------------------------------------------------------------- events and redirects

#[tokio::test]
async fn a_merge_emits_one_company_event_and_the_graph_events() {
    let fx = world().await;
    let (loser, survivor) = (cid(&fx, 2).await, cid(&fx, 1).await);
    merge_ok(&fx, "C-2", merge("C-1")).await;
    let events = fx.events("crm.company.merged").await;
    assert_eq!(events.len(), 1);
    let payload: Value = events[0].get("payload");
    assert_eq!(
        payload["from"],
        json!({"id": loser, "ref": "C-2", "name": "Kestrel Robotics Ltd"})
    );
    assert_eq!(
        payload["into"],
        json!({"id": survivor, "ref": "C-1", "name": "Kestrel Robotics"})
    );
    assert!(payload["merge_record"].is_string());
    assert_eq!(events[0].get::<String, _>("subject_ref"), "C-1");
    // One graph event for the company and one for the merged deal.
    assert_eq!(fx.events("graph.entity.merged").await.len(), 2);
}

#[tokio::test]
async fn writes_to_a_merged_key_are_refused_and_reads_redirect() {
    let fx = world().await;
    merge_ok(&fx, "C-2", merge("C-1")).await;
    let cx = fx.cx(member(1));
    let gone = CrmError::AlreadyMerged {
        survivor: "C-1".into(),
    };
    let company = fx.service.company(&cx, "C-2").await.unwrap();
    assert_eq!(
        (company.key.as_str(), company.redirected_from.as_deref()),
        ("C-1", Some("C-2"))
    );
    let e = fx
        .service
        .update_company(&cx, "C-2", cmd(json!({"name": "X"})), None)
        .await
        .unwrap_err();
    assert_eq!(e, gone);
    let e = fx
        .service
        .add_domain(&cx, "C-2", cmd(json!({"domain": "x.example"})), None)
        .await
        .unwrap_err();
    assert_eq!(e, gone);
    let e = fx
        .service
        .add_contact(&cx, "C-2", cmd(json!({"person": "P-1"})))
        .await
        .unwrap_err();
    assert_eq!(e, gone);
    let e = fx
        .service
        .create_deal(&cx, cmd(json!({"company": "C-2"})))
        .await
        .unwrap_err();
    assert_eq!(e, gone);
    let e = fx
        .service
        .delete_company(&cx, "C-2", None)
        .await
        .unwrap_err();
    assert_eq!(e, gone);
    let e = fx
        .service
        .merge_company(&admin_cx(&fx), "C-2", merge("C-1"), None)
        .await
        .unwrap_err();
    assert_eq!(e, gone);
    let deal_gone = CrmError::AlreadyMerged {
        survivor: "D-1".into(),
    };
    let e = fx
        .service
        .move_deal(&cx, "D-2", cmd(json!({"stage": "demo"})), None)
        .await
        .unwrap_err();
    assert_eq!(e, deal_gone);
    let e = fx
        .service
        .update_deal(&cx, "D-2", cmd(json!({"source": "x"})), None)
        .await
        .unwrap_err();
    assert_eq!(e, deal_gone);
    let e = fx
        .service
        .close_deal(&cx, "D-2", cmd(json!({"outcome": "won"})), None)
        .await
        .unwrap_err();
    assert_eq!(e, deal_gone);
    // The timeline of the old key is the survivor's.
    let page = fx
        .service
        .timeline(&cx, "C-2", &[], None, Some(50))
        .await
        .unwrap();
    assert!(!page.items.is_empty());
    // The person's old company is untouched by the merge: P-1 still reads.
    assert!(fx.service.person(&cx, "P-1").await.is_ok());
}

#[tokio::test]
async fn search_drops_the_losers_deal() {
    let fx = world().await;
    let provider = wrapt_crm::search_provider(fx.deps.db.clone());
    assert!(
        provider
            .documents(&fx.system_cx(), did(&fx, 2).await)
            .await
            .unwrap()
            .is_some()
    );
    merge_ok(&fx, "C-2", merge("C-1")).await;
    assert!(
        provider
            .documents(&fx.system_cx(), did(&fx, 2).await)
            .await
            .unwrap()
            .is_none()
    );
    // The merge event re-indexes the right subjects (the companies' documents are the
    // Directory's).
    assert!(provider.triggers().contains(&"graph.entity.merged"));
}

#[tokio::test]
async fn the_registry_keeps_merged_rows_merged() {
    let fx = world().await;
    merge_ok(&fx, "C-2", merge("C-1")).await;
    let source = wrapt_crm::registry_source(fx.deps.db.clone());
    let report = fx
        .graph
        .check_consistency(fx.test.db(), &fx.system_cx(), &[source])
        .await
        .unwrap();
    assert!(report.module("crm").unwrap().is_consistent(), "{report:?}");
}

// -------------------------------------------------------------------------- concurrency

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_merges_of_one_loser_leave_one_winner() {
    let fx = world().await;
    fx.service
        .create_company(&fx.cx(member(1)), cmd(json!({"name": "Orbit Labs"})))
        .await
        .unwrap();
    let (s1, s2) = (fx.service.clone(), fx.service.clone());
    let (cx1, cx2) = (fx.cx(admin(1)), fx.cx(admin(2)));
    let (a, b) = tokio::join!(
        async move { s1.merge_company(&cx1, "C-2", merge("C-1"), None).await },
        async move { s2.merge_company(&cx2, "C-2", merge("C-3"), None).await },
    );
    let (ok, err) = match (a, b) {
        (Ok(c), Err(e)) | (Err(e), Ok(c)) => (c, e),
        other => panic!("{other:?}"),
    };
    assert_eq!(
        err,
        CrmError::AlreadyMerged {
            survivor: ok.key.clone()
        }
    );
    assert_eq!(fx.count("company").await, 3);
    let merged: i64 = fx.scalar("SELECT count(*) FROM crm.merge_record").await;
    assert_eq!(merged, 1);
    assert_eq!(fx.events("crm.company.merged").await.len(), 1);
}

// ------------------------------------------------------------------------- late writers

#[tokio::test]
async fn events_emitted_before_the_merge_land_on_the_survivor_when_delivered_after_it() {
    let fx = Fx::new().await;
    // World without a drain: the creation events of C-2 and D-2 are still in the outbox.
    {
        let cx = fx.cx(member(1));
        for (name, site) in [
            ("Kestrel Robotics", "kestrel.example"),
            ("Kestrel Robotics Ltd", "ltd.example"),
        ] {
            fx.service
                .create_company(&cx, cmd(json!({"name": name, "website": site, "deal": {}})))
                .await
                .unwrap();
        }
        fx.service
            .move_deal(&cx, "D-2", cmd(json!({"stage": "demo"})), None)
            .await
            .unwrap();
    }
    merge_ok(&fx, "C-2", merge("C-1")).await;
    fx.drain().await;
    let loser = cid(&fx, 2).await;
    let on_loser: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM crm.timeline_item WHERE company_id = $1 OR visibility_entity_id = $1 \
         OR deal_id = $2 OR visibility_entity_id = $2",
    )
    .bind(loser)
    .bind(did(&fx, 2).await)
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(on_loser, 0);
    let items: Vec<(String, Uuid, Option<Uuid>, String)> = sqlx::query_as(
        "SELECT kind, company_id, deal_id, visibility_ref FROM crm.timeline_item \
         WHERE kind IN ('crm.created', 'crm.stage_changed') ORDER BY kind, visibility_ref",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    let (c1, d1) = (cid(&fx, 1).await, did(&fx, 1).await);
    // The deal's events and the loser's company event arrive as the survivor's.
    assert!(items.iter().all(|(_, c, _, _)| *c == c1), "{items:?}");
    assert!(
        items
            .iter()
            .any(|(k, _, d, r)| k == "crm.stage_changed" && *d == Some(d1) && r == "D-1")
    );
}

#[tokio::test]
async fn signal_facts_and_customers_for_the_loser_resolve_to_the_survivor() {
    let fx = world().await;
    let (loser, survivor) = (cid(&fx, 2).await, cid(&fx, 1).await);
    merge_ok(&fx, "C-2", merge("C-1")).await;
    at(&fx, "2026-10-28T12:00:00Z");
    let feed: Arc<dyn SignalFeed> = wrapt_crm::signal_feed(fx.deps.clone());
    let cx = fx.system_cx();
    for (n, key) in [
        json!({"company": loser}),
        json!({"domain": "kestrel-ltd-eu.example"}),
        json!({"account": {"namespace": "quince", "account_id": "ws-9"}}),
    ]
    .into_iter()
    .enumerate()
    {
        let fact = cmd(json!({
            "kind": "web_day", "fact_id": {"event_id": Uuid::now_v7()}, "company": key,
            "date": format!("2026-10-2{n}"), "people": 2, "pageviews": 4, "key_pages": [],
            "sources": ["identified"], "as_of": "2026-10-28T02:00:00Z",
        }));
        feed.apply(&cx, fact).await.unwrap();
    }
    let rows: Vec<Uuid> = sqlx::query_scalar("SELECT company_id FROM crm.timeline_item WHERE kind = 'web.day' AND payload->>'pageviews' = '4'")
        .fetch_all(fx.test.admin()).await.unwrap();
    assert_eq!(rows, [survivor, survivor, survivor]);
    let customer = cmd(json!({
        "kind": "revenue_customer", "fact_id": {"event_id": Uuid::now_v7()},
        "source": {"id": "quince", "label": "Quince"}, "customer_ref": "cus_10",
        "company": {"company": loser}, "currency": "USD", "mrr_cents": 100, "plan": "Pro",
        "billing_interval": "month", "seats": 5, "status": "paying", "paying_since": "2025-03-01",
        "as_of": "2026-10-28T02:00:00Z",
    }));
    feed.apply(&cx, customer).await.unwrap();
    let target: Option<Uuid> = sqlx::query_scalar(
        "SELECT company_id FROM crm.revenue_customer WHERE customer_ref = 'cus_10'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(target, Some(survivor));
    let summaries: i64 = fx.scalar("SELECT count(*) FROM crm.company_summary").await;
    assert_eq!(summaries, 1, "only the survivor has a summary");
}

#[tokio::test]
async fn a_task_of_the_merged_deal_projects_to_the_surviving_deal() {
    let script = Arc::new(Script::default());
    let fx = Fx::with_tasks(script.tasks()).await;
    {
        let cx = fx.cx(member(1));
        for name in ["Kestrel Robotics", "Kestrel Robotics Ltd"] {
            fx.service
                .create_company(&cx, cmd(json!({"name": name, "deal": {}})))
                .await
                .unwrap();
        }
        fx.service
            .set_next_action(
                &cx,
                "D-2",
                cmd(json!({"kind": "meeting", "due": "2026-11-03", "request_id": "r1"})),
            )
            .await
            .unwrap();
    }
    merge_ok(&fx, "C-2", merge("C-1")).await;
    let (c1, d1) = (cid(&fx, 1).await, did(&fx, 1).await);
    let row = sqlx::query("SELECT company_id, deal_id FROM crm.linked_task WHERE task_key = 'T-1'")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(
        (row.get::<Uuid, _>(0), row.get::<Option<Uuid>, _>(1)),
        (c1, Some(d1))
    );
    // The task is completed in Tasks; reconcile projects the new snapshot, whose source still
    // names D-2.
    {
        let mut tasks = script.tasks.lock().unwrap();
        let task = tasks.get_mut("T-1").unwrap();
        script.finish(task);
    }
    fx.run_job("crm.reconcile").await;
    let row = sqlx::query(
        "SELECT company_id, deal_id, status FROM crm.linked_task WHERE task_key = 'T-1'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(
        (row.get::<Uuid, _>(0), row.get::<Option<Uuid>, _>(1)),
        (c1, Some(d1))
    );
    assert_eq!(row.get::<String, _>(2), "done");
    let item = sqlx::query(
        "SELECT company_id, deal_id FROM crm.timeline_item WHERE kind = 'task.completed'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(
        (item.get::<Uuid, _>(0), item.get::<Option<Uuid>, _>(1)),
        (c1, Some(d1))
    );
}

// ----------------------------------------------------------- delete, restore and purge

#[tokio::test]
async fn deleting_and_restoring_the_survivor_skips_merged_rows() {
    let fx = world().await;
    merge_ok(&fx, "C-2", merge("C-1")).await;
    let cx = admin_cx(&fx);
    fx.service.delete_company(&cx, "C-1", None).await.unwrap();
    let state: Vec<(String, bool)> =
        sqlx::query_as("SELECT status, deleted_at IS NOT NULL FROM crm.deal ORDER BY number")
            .fetch_all(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(state, [("open".into(), true), ("merged".into(), false)]);
    let restored = fx.service.restore_company(&cx, "C-1").await.unwrap();
    assert_eq!(restored.key, "C-1");
    let merged: String = fx
        .scalar("SELECT status FROM crm.company WHERE number = 2")
        .await;
    assert_eq!(merged, "merged");
    let open: i64 = fx
        .scalar("SELECT count(*) FROM crm.deal WHERE status = 'open' AND deleted_at IS NULL")
        .await;
    assert_eq!(open, 1);
}

#[tokio::test]
async fn purging_the_survivor_removes_the_merged_rows_and_their_records() {
    let fx = world().await;
    at(&fx, "2026-10-01T09:00:00Z");
    merge_ok(&fx, "C-2", merge("C-1")).await;
    fx.service
        .delete_company(&admin_cx(&fx), "C-1", None)
        .await
        .unwrap();
    at(&fx, "2026-11-05T09:00:00Z");
    fx.sweep_trash(wrapt_privacy_api::LegalHolds::empty()).await;
    for table in ["company", "deal"] {
        assert_eq!(fx.count(table).await, 0, "{table}");
    }
    let records: i64 = fx.scalar("SELECT count(*) FROM crm.merge_record").await;
    assert_eq!(records, 0);
    // The graph keeps its tombstones and aliases.
    let alias: i64 = sqlx::query_scalar("SELECT count(*) FROM graph.alias WHERE alias = 'C-2'")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(alias, 1);
    let states: Vec<String> =
        sqlx::query_scalar("SELECT state FROM graph.entity WHERE prefix = 'C' ORDER BY number")
            .fetch_all(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(states, ["purged", "merged"]);
}

// ------------------------------------------------------------ overlapping transactions

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_writer_that_locked_the_loser_first_finishes_and_the_merge_moves_its_row() {
    let fx = world().await;
    let (loser, survivor) = (cid(&fx, 2).await, cid(&fx, 1).await);
    // The writer's transaction holds the key-share lock `canonical_company` takes, then writes.
    let mut tx = fx.test.admin().begin().await.unwrap();
    sqlx::query("SELECT id FROM crm.company WHERE id = $1 FOR KEY SHARE")
        .bind(loser)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    let (service, cx) = (fx.service.clone(), admin_cx(&fx));
    let merging =
        tokio::spawn(async move { service.merge_company(&cx, "C-2", merge("C-1"), None).await });
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert!(!merging.is_finished(), "the merge waits for the writer");
    sqlx::query("INSERT INTO crm.timeline_item (id, company_id, occurred_at, kind, source_module, visibility_ref, visibility_entity_id, dedupe_key, payload, updated_at) VALUES ($1, $2, now(), 'web.day', 'web', 'C-2', $2, 'overlap:1', '{}', now())")
        .bind(Uuid::now_v7())
        .bind(loser)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    merging.await.unwrap().unwrap();
    let (company, entity): (Uuid, Uuid) = sqlx::query_as(
        "SELECT company_id, visibility_entity_id FROM crm.timeline_item WHERE dedupe_key = 'overlap:1'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!((company, entity), (survivor, survivor));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_feed_write_racing_the_merge_ends_on_the_survivor_either_way() {
    let fx = world().await;
    at(&fx, "2026-10-28T12:00:00Z");
    let (loser, survivor) = (cid(&fx, 2).await, cid(&fx, 1).await);
    let feed: Arc<dyn SignalFeed> = wrapt_crm::signal_feed(fx.deps.clone());
    let (service, cx, system) = (fx.service.clone(), admin_cx(&fx), fx.system_cx());
    let fact = cmd(json!({
        "kind": "web_day", "fact_id": {"event_id": Uuid::now_v7()}, "company": {"company": loser},
        "date": "2026-10-25", "people": 2, "pageviews": 77, "key_pages": [],
        "sources": ["identified"], "as_of": "2026-10-28T02:00:00Z",
    }));
    let (merged, written) = tokio::join!(
        async move { service.merge_company(&cx, "C-2", merge("C-1"), None).await },
        async move { feed.apply(&system, fact).await },
    );
    merged.unwrap();
    written.unwrap();
    let owners: Vec<Uuid> = sqlx::query_scalar(
        "SELECT company_id FROM crm.timeline_item WHERE payload->>'pageviews' = '77'",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(owners, [survivor]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_merge_queued_behind_a_slow_holder_outlasts_the_default_statement_timeout() {
    // Under load a second merge of the loser waits for the first longer than the 5 s statement
    // timeout of ordinary requests; it must then see the first merge's result, not fail.
    let fx = world().await;
    let loser = cid(&fx, 2).await;
    let mut tx = fx.test.admin().begin().await.unwrap();
    sqlx::query("SELECT id FROM crm.company WHERE id = $1 FOR UPDATE")
        .bind(loser)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    let (service, cx) = (fx.service.clone(), admin_cx(&fx));
    let merging =
        tokio::spawn(async move { service.merge_company(&cx, "C-2", merge("C-1"), None).await });
    tokio::time::sleep(std::time::Duration::from_secs(6)).await;
    assert!(!merging.is_finished());
    tx.commit().await.unwrap();
    merging.await.unwrap().unwrap();
}

// -------------------------------------------------------------------------------- retention

#[tokio::test]
async fn housekeeping_deletes_merge_records_after_90_days_and_keeps_younger_ones() {
    let fx = world().await;
    at(&fx, "2026-07-01T09:00:00Z");
    merge_ok(&fx, "C-2", merge("C-1")).await;
    // A second, younger record.
    at(&fx, "2026-09-20T09:00:00Z");
    fx.service
        .create_company(&fx.cx(member(1)), cmd(json!({"name": "Orbit Labs"})))
        .await
        .unwrap();
    merge_ok(&fx, "C-3", merge("C-1")).await;
    let count = || async {
        fx.scalar::<i64>("SELECT count(*) FROM crm.merge_record")
            .await
    };
    assert_eq!(count().await, 2);
    // 89 days after the first one: both stay.
    at(&fx, "2026-09-28T09:00:00Z");
    fx.run_job("crm.housekeeping").await;
    assert_eq!(count().await, 2);
    // 91 days after the first one and 12 after the second: only the old one goes.
    at(&fx, "2026-09-30T09:00:00Z");
    fx.run_job("crm.housekeeping").await;
    assert_eq!(count().await, 1);
    let remaining: Uuid = fx.scalar("SELECT from_id FROM crm.merge_record").await;
    assert_eq!(remaining, cid(&fx, 3).await);
}

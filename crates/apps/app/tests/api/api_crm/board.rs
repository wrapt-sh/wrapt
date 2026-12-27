//! The pipeline board and its column continuation through the composed app (CC4 C2, reviews
//! m1, M6, B2).
use super::fixture::{Browser, World};
use crate::support::{MAYA, TOM};
use serde_json::{Value, json};

const BOARD: &str = "/api/v1/crm/pipelines/{slug}/board";
const COLUMN: &str = "/api/v1/crm/pipelines/{slug}/board/stages/{key}";

async fn board(w: &World, who: &Browser, query: &str) -> Value {
    let uri = format!("/api/v1/crm/pipelines/sales/board?{query}");
    let (s, b) = w.get(who, BOARD, &uri).await;
    assert_eq!(s, 200, "{uri}: {b}");
    b
}

fn column<'a>(board: &'a Value, key: &str) -> &'a Value {
    board["stages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["key"] == key)
        .unwrap_or_else(|| panic!("no column {key}: {board}"))
}

fn cards(column: &Value) -> Vec<String> {
    column["cards"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["deal"].as_str().unwrap().to_owned())
        .collect()
}

async fn close(w: &World, deal: &str, body: Value) {
    let template = "/api/v1/deals/{key}:close";
    let (s, b) = w
        .call(
            &w.maya,
            "POST",
            template,
            &format!("/api/v1/deals/{deal}:close"),
            Some(body),
        )
        .await;
    assert_eq!(s, 200, "{b}");
}

/// Inbound: C-1 Alpha (10 seats, D-1), C-2 Bravo (no seats, D-2), C-3 Charlie (D-3, Tom's);
/// Demo: C-4 Delta (20 seats, D-4); Won: C-5 Echo (5 seats); Lost: C-6 Foxtrot then C-7 Golf;
/// C-8 Hotel is hidden, with an Inbound deal.
async fn populate(w: &World) {
    w.company(json!({"name": "Alpha", "deal": {"owner_id": MAYA}, "custom": {"seats": 10, "use_cases": ["Operations"], "existing_customer": true}})).await;
    w.company(json!({"name": "Bravo", "deal": {}})).await;
    w.company(json!({"name": "Charlie", "deal": {"owner_id": TOM}, "custom": {"seats": 4}}))
        .await;
    w.company(json!({"name": "Delta", "deal": {"stage": "demo"}, "custom": {"seats": 20}}))
        .await;
    w.company(json!({"name": "Echo", "deal": {}, "custom": {"seats": 5}}))
        .await;
    w.company(json!({"name": "Foxtrot", "deal": {}, "custom": {"seats": 3}}))
        .await;
    w.company(json!({"name": "Golf", "deal": {}, "custom": {"seats": 2}}))
        .await;
    w.company(json!({"name": "Hotel", "deal": {}})).await;
    // A deal with no price and no typed value has no value (ADR-0111 CP3c), so the deals that
    // carry an amount get a typed monthly one: $600 for each of ten seats and so on.
    for (deal, cents) in [
        ("D-1", 60_000),
        ("D-3", 24_000),
        ("D-4", 120_000),
        ("D-5", 30_000),
        ("D-6", 18_000),
        ("D-7", 12_000),
    ] {
        let (s, b) = w
            .call(
                &w.maya,
                "PATCH",
                "/api/v1/deals/{key}",
                &format!("/api/v1/deals/{deal}"),
                Some(json!({"value_cents": cents})),
            )
            .await;
        assert_eq!(s, 200, "{b}");
    }
    close(w, "D-5", json!({"outcome": "won"})).await;
    w.t.clock.advance(jiff::SignedDuration::from_hours(1));
    close(w, "D-6", json!({"outcome": "lost", "reason": "No budget"})).await;
    w.t.clock.advance(jiff::SignedDuration::from_hours(1));
    close(
        w,
        "D-7",
        json!({"outcome": "lost", "reason": "Building in-house"}),
    )
    .await;
    let (s, b) = w
        .call(
            &w.maya,
            "PATCH",
            "/api/v1/companies/{key}",
            "/api/v1/companies/C-8",
            Some(json!({"status": "hidden"})),
        )
        .await;
    assert_eq!(s, 200, "{b}");
}

#[tokio::test]
async fn the_board_has_six_columns_with_counts_values_and_closed_cards_by_closure() {
    let w = World::new().await;
    populate(&w).await;
    let b = board(&w, &w.maya, "").await;
    assert_eq!(b["pipeline"]["slug"], "sales");
    let keys: Vec<&str> = b["stages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["key"].as_str().unwrap())
        .collect();
    assert_eq!(
        keys,
        ["inbound", "contacted", "demo", "pilot", "won", "lost"]
    );
    // Newest first inside an open column; the hidden company's deal is absent.
    let inbound = column(&b, "inbound");
    assert_eq!(cards(inbound), ["D-3", "D-2", "D-1"]);
    assert_eq!(inbound["count"], 3);
    assert_eq!(inbound["value_cents"], 10 * 6000 + 4 * 6000);
    assert_eq!(inbound["without_value"], 1);
    assert!(inbound.get("without_seats").is_none(), "removed in CP3b");
    assert_eq!(inbound["kind"], "open");
    assert_eq!(column(&b, "contacted")["count"], 0);
    assert_eq!(column(&b, "contacted")["cards"], json!([]));
    let demo = column(&b, "demo");
    assert_eq!(cards(demo), ["D-4"]);
    assert_eq!(demo["value_cents"], 120_000);
    // Closed columns order by closure, newest first, and carry the deal key and status.
    let won = column(&b, "won");
    assert_eq!(cards(won), ["D-5"]);
    assert_eq!(won["cards"][0]["status"], "won");
    assert_eq!(won["value_cents"], 30_000);
    let lost = column(&b, "lost");
    assert_eq!(cards(lost), ["D-7", "D-6"]);
    assert_eq!(lost["cards"][0]["status"], "lost");
    assert_eq!(lost["cards"][0]["lost_reason"], "Building in-house");
    assert_eq!(lost["cards"][1]["lost_reason"], "No budget");
    // Lost deals carry no value on the board.
    assert_eq!(lost["value_cents"], 0);
    assert_eq!(lost["count"], 2);
    // The card shows the company and its profile.
    let alpha = &inbound["cards"][2];
    assert_eq!(alpha["company"], "C-1");
    assert_eq!(alpha["company_name"], "Alpha");
    assert_eq!(alpha["seats"], 10);
    assert_eq!(alpha["use_cases"], json!(["Operations"]));
    assert_eq!(alpha["existing_customer"], true);
    assert_eq!(alpha["stage"], "inbound");
    assert_eq!(alpha["value_cents"], 60_000);
    // A filter narrows the cards and the numbers together.
    let mine = board(&w, &w.maya, "q=owner:@me").await;
    assert_eq!(cards(column(&mine, "inbound")), ["D-1"]);
    assert_eq!(column(&mine, "inbound")["count"], 1);
    assert_eq!(column(&mine, "inbound")["value_cents"], 60_000);
    assert_eq!(column(&mine, "inbound")["without_value"], 0);
    assert_eq!(column(&mine, "demo")["count"], 0);
    // Moving a deal between columns changes both.
    let (s, b) = w
        .call(
            &w.maya,
            "POST",
            "/api/v1/deals/{key}:move",
            "/api/v1/deals/D-2:move",
            Some(json!({"stage": "pilot"})),
        )
        .await;
    assert_eq!(s, 200, "{b}");
    let b = board(&w, &w.maya, "").await;
    assert_eq!(cards(column(&b, "pilot")), ["D-2"]);
    assert_eq!(column(&b, "inbound")["count"], 2);
    assert_eq!(column(&b, "inbound")["without_value"], 0);
}

#[tokio::test]
async fn a_column_continues_from_its_cursor_without_repeating_a_card() {
    let w = World::new().await;
    populate(&w).await;
    let first = board(&w, &w.maya, "limit_per_stage=1").await;
    let inbound = column(&first, "inbound");
    assert_eq!(cards(inbound), ["D-3"]);
    // The totals cover the whole column, not the page.
    assert_eq!(inbound["count"], 3);
    assert_eq!(inbound["value_cents"], 84_000);
    let cursor = inbound["next_cursor"].as_str().unwrap().to_owned();
    assert!(column(&first, "demo")["next_cursor"].is_null());
    let uri = format!("/api/v1/crm/pipelines/sales/board/stages/inbound?cursor={cursor}&limit=1");
    let (s, second) = w.get(&w.maya, COLUMN, &uri).await;
    assert_eq!(s, 200, "{second}");
    assert_eq!(cards(&second), ["D-2"]);
    // The continuation reports the same column numbers.
    assert_eq!(second["count"], 3);
    assert_eq!(second["value_cents"], 84_000);
    assert_eq!(second["without_value"], 1);
    let cursor = second["next_cursor"].as_str().unwrap().to_owned();
    let uri = format!("/api/v1/crm/pipelines/sales/board/stages/inbound?cursor={cursor}&limit=1");
    let (s, third) = w.get(&w.maya, COLUMN, &uri).await;
    assert_eq!(s, 200, "{third}");
    assert_eq!(cards(&third), ["D-1"]);
    assert!(third["next_cursor"].is_null());
    // A closed column continues by closure order.
    let first = board(&w, &w.maya, "limit_per_stage=1").await;
    let cursor = column(&first, "lost")["next_cursor"]
        .as_str()
        .unwrap()
        .to_owned();
    let uri = format!("/api/v1/crm/pipelines/sales/board/stages/lost?cursor={cursor}");
    let (s, rest) = w.get(&w.maya, COLUMN, &uri).await;
    assert_eq!(s, 200, "{rest}");
    assert_eq!(cards(&rest), ["D-6"]);
    // The cursor is bound to its stage and its filter.
    let cursor = column(&board(&w, &w.maya, "limit_per_stage=1").await, "inbound")["next_cursor"]
        .as_str()
        .unwrap()
        .to_owned();
    for uri in [
        format!("/api/v1/crm/pipelines/sales/board/stages/demo?cursor={cursor}"),
        format!("/api/v1/crm/pipelines/sales/board/stages/inbound?cursor={cursor}&q=owner:@me"),
    ] {
        let (s, b) = w.get(&w.maya, COLUMN, &uri).await;
        assert_eq!(s, 400, "{uri}: {b}");
        assert_eq!(b["code"], "cursor_mismatch");
    }
    let (s, b) = w
        .get(
            &w.maya,
            COLUMN,
            "/api/v1/crm/pipelines/sales/board/stages/nope",
        )
        .await;
    assert_eq!(s, 404, "{b}");
    let (s, b) = w
        .get(&w.maya, BOARD, "/api/v1/crm/pipelines/nope/board")
        .await;
    assert_eq!(s, 404, "{b}");
}

#[tokio::test]
async fn cards_count_and_show_only_what_the_viewer_can_read() {
    let w = World::new().await;
    populate(&w).await;
    let open = w.task(json!({"title": "Follow up with Alpha"})).await;
    let secret = w
        .task(json!({"title": "Fictional restricted call", "visibility": "restricted"}))
        .await;
    w.link_task(&open, 1, Some(1), "follow_up", Some("2026-11-02"))
        .await;
    w.link_task(&secret, 1, None, "meeting", None).await;
    // Two meetings on Alpha's timeline: one readable by everyone, one only by Maya.
    for (n, entity) in [(1, &open), (2, &secret)] {
        sqlx::query(
            "INSERT INTO crm.timeline_item (id, company_id, occurred_at, kind, source_module, subject_ref, \
             visibility_ref, visibility_entity_id, dedupe_key, payload, updated_at) \
             SELECT gen_random_uuid(), c.id, now(), 'meeting.held', 'meetings', 'M-' || $1::text, \
             'M-' || $1::text, $2, 'meeting:' || $1::text, '{}'::jsonb, now() FROM crm.company c WHERE c.number = 1",
        )
        .bind(n)
        .bind(entity["id"].as_str().unwrap().parse::<uuid::Uuid>().unwrap())
        .execute(w.t.test.admin())
        .await
        .unwrap();
    }
    let maya = board(&w, &w.maya, "").await;
    let alpha = &column(&maya, "inbound")["cards"][2];
    assert_eq!(alpha["deal"], "D-1");
    assert_eq!(alpha["task_count"], 2);
    assert_eq!(alpha["meeting_count"], 2);
    assert_eq!(alpha["next_action"]["task_key"], open["key"]);
    assert_eq!(alpha["next_action"]["kind"], "follow_up");
    assert_eq!(alpha["next_action"]["due"], "2026-11-02");
    let tom = board(&w, &w.tom, "").await;
    let alpha = &column(&tom, "inbound")["cards"][2];
    assert_eq!(alpha["task_count"], 1);
    assert_eq!(alpha["meeting_count"], 1);
    // Narrow the open task after projection: Tom loses the next action and the count.
    sqlx::query("UPDATE graph.entity SET visibility = 'restricted', acl_principals = ARRAY[$2::uuid] WHERE id = $1")
        .bind(open["id"].as_str().unwrap().parse::<uuid::Uuid>().unwrap())
        .bind(MAYA.as_uuid())
        .execute(w.t.test.admin())
        .await
        .unwrap();
    let tom = board(&w, &w.tom, "").await;
    let alpha = &column(&tom, "inbound")["cards"][2];
    assert_eq!(alpha["task_count"], 0);
    assert_eq!(alpha["next_action"], Value::Null);
    // A closed deal shows no next action.
    close(&w, "D-1", json!({"outcome": "won"})).await;
    let b = board(&w, &w.maya, "").await;
    assert_eq!(column(&b, "won")["cards"][0]["deal"], "D-1");
    assert_eq!(column(&b, "won")["cards"][0]["next_action"], Value::Null);
}

const SUMMARY: &str = "/api/v1/crm/pipelines/{slug}/summary";

async fn summary(w: &World, who: &Browser) -> Value {
    let (s, b) = w
        .get(who, SUMMARY, "/api/v1/crm/pipelines/sales/summary")
        .await;
    assert_eq!(s, 200, "{b}");
    b
}

/// Per stage: (key, kind, count, value_cents), from the summary or from the board's columns.
fn numbers(stages: &Value) -> Vec<(String, String, u64, i64)> {
    stages
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            (
                c["key"].as_str().unwrap().to_owned(),
                c["kind"].as_str().unwrap().to_owned(),
                c["count"].as_u64().unwrap(),
                c["value_cents"].as_i64().unwrap(),
            )
        })
        .collect()
}

#[tokio::test]
async fn the_pipeline_summary_equals_the_board_headers_for_each_viewer() {
    let w = World::new().await;
    populate(&w).await;
    for who in [&w.maya, &w.tom] {
        let (s, b) = (summary(&w, who).await, board(&w, who, "").await);
        assert_eq!(s["pipeline"], "sales");
        assert_eq!(numbers(&s["stages"]), numbers(&b["stages"]));
    }
    let s = summary(&w, &w.maya).await;
    assert_eq!(column(&s, "inbound")["count"], 3);
    assert_eq!(column(&s, "demo")["value_cents"], 120_000);
    assert_eq!(column(&s, "lost")["count"], 2);
    assert_eq!(column(&s, "lost")["value_cents"], 0);
    assert!(column(&s, "won").get("cards").is_none());
    // A deal only Maya may read leaves Tom's numbers, in the summary as on the board.
    sqlx::query("UPDATE crm.deal SET visibility = 'restricted', acl_principals = ARRAY[$1::uuid] WHERE number = 1")
        .bind(MAYA.as_uuid())
        .execute(w.t.test.admin())
        .await
        .unwrap();
    let (s, b) = (summary(&w, &w.tom).await, board(&w, &w.tom, "").await);
    assert_eq!(numbers(&s["stages"]), numbers(&b["stages"]));
    assert_eq!(column(&s, "inbound")["count"], 2);
    let maya = summary(&w, &w.maya).await;
    assert_eq!(column(&maya, "inbound")["count"], 3);
    let (status, _) = w
        .get(&w.maya, SUMMARY, "/api/v1/crm/pipelines/nope/summary")
        .await;
    assert_eq!(status, 404);
}

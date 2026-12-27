//! The pipeline board's statements (performance plan PF3, finding PF-05): the statement count
//! does not depend on the number of stages, the card statement reads the company once, and the
//! board answers what the old per-stage statements answered.

use serde_json::json;
use sqlx::Row;
use wrapt_crm_api::Board;

use crate::support::{Fx, cmd, member};
use wrapt_testkit::statements::capture;

async fn company(fx: &Fx, name: &str, custom: serde_json::Value) {
    let cx = fx.cx(member(1));
    fx.service
        .create_company(
            &cx,
            cmd(json!({"name": name, "custom": custom, "deal": {}})),
        )
        .await
        .unwrap();
}

/// A seeded board: 9 companies spread over all six stages, some without a seat count.
async fn seed(fx: &Fx) {
    let cx = fx.cx(member(1));
    company(
        fx,
        "Kestrel Robotics",
        json!({"seats": 40, "use_cases": ["sales", "operations"]}),
    )
    .await;
    company(fx, "Tessellate AI", json!({"seats": 12})).await;
    company(fx, "Larkspur Bank", json!({"use_cases": ["training"]})).await;
    company(
        fx,
        "Driftwood CMS",
        json!({"seats": 7, "existing_customer": true}),
    )
    .await;
    company(fx, "Ferrous Labs", json!({})).await;
    company(fx, "Quill Media", json!({"seats": 90})).await;
    company(fx, "Harbor Freight Co", json!({"seats": 3})).await;
    company(fx, "Ibex Systems", json!({})).await;
    company(fx, "Juniper Health", json!({"seats": 25})).await;
    // CP3c: a deal with no price has no value, so give some typed ones.
    for (deal, cents) in [
        ("D-1", 240_000),
        ("D-2", 72_000),
        ("D-6", 540_000),
        ("D-9", 150_000),
    ] {
        fx.service
            .update_deal(&cx, deal, cmd(json!({"value_cents": cents})), None)
            .await
            .unwrap();
    }
    for (deal, stage) in [
        ("D-2", "contacted"),
        ("D-3", "demo"),
        ("D-4", "demo"),
        ("D-5", "pilot"),
    ] {
        fx.service
            .move_deal(&cx, deal, cmd(json!({"stage": stage})), None)
            .await
            .unwrap();
    }
    for (deal, body) in [
        ("D-6", json!({"outcome": "won"})),
        ("D-7", json!({"outcome": "won"})),
        (
            "D-8",
            json!({"outcome": "lost", "reason": "Building in-house"}),
        ),
    ] {
        fx.clock.advance(jiff::SignedDuration::from_hours(2));
        fx.service
            .close_deal(&cx, deal, cmd(body), None)
            .await
            .unwrap();
    }
}

async fn statements_of_board(fx: &Fx, limit: u32) -> (Vec<String>, Board) {
    let cx = fx.cx(member(1));
    let cap = capture();
    let board = fx
        .service
        .board(&cx, "sales", None, Some(limit))
        .await
        .unwrap();
    (cap.finish(), board)
}

#[tokio::test]
async fn the_board_statement_count_does_not_depend_on_the_number_of_stages() {
    let fx = Fx::new().await;
    seed(&fx).await;
    // Only Inbound and Won keep deals; Contacted, Demo, Pilot and Lost are then removed, which
    // leaves a two-stage pipeline (the stage key enum allows at most six stages).
    for (deal, stage) in [
        ("D-2", "inbound"),
        ("D-3", "inbound"),
        ("D-4", "inbound"),
        ("D-5", "inbound"),
    ] {
        fx.service
            .move_deal(&fx.cx(member(1)), deal, cmd(json!({"stage": stage})), None)
            .await
            .unwrap();
    }
    let (six, board) = statements_of_board(&fx, 5).await;
    assert_eq!(board.stages.len(), 6);
    sqlx::query("DELETE FROM crm.deal_stage_entry")
        .execute(fx.test.admin())
        .await
        .unwrap();
    sqlx::query("DELETE FROM crm.deal WHERE number = 8")
        .execute(fx.test.admin())
        .await
        .unwrap();
    sqlx::query("DELETE FROM crm.stage WHERE key IN ('contacted', 'demo', 'pilot', 'lost')")
        .execute(fx.test.admin())
        .await
        .unwrap();
    let (two, board) = statements_of_board(&fx, 5).await;
    assert_eq!(board.stages.len(), 2);
    println!(
        "board statements: {} at 6 stages, {} at 2",
        six.len(),
        two.len()
    );
    assert_eq!(
        six.len(),
        two.len(),
        "statements at 6 stages: {six:#?}\nat 2 stages: {two:#?}"
    );
}

#[tokio::test]
async fn the_card_statement_reads_the_company_in_one_batch_not_per_row_subselects() {
    let fx = Fx::new().await;
    seed(&fx).await;
    let (statements, _) = statements_of_board(&fx, 5).await;
    let cards: Vec<&String> = statements
        .iter()
        .filter(|s| s.contains("col_count"))
        .collect();
    assert!(!cards.is_empty(), "no card statement in {statements:#?}");
    for s in &cards {
        // Name, number, seat count, use cases and the Quince flag are not selected per
        // row with correlated subselects on crm.company.
        for column in [
            "AS company_name",
            "AS company_number",
            "AS use_cases",
            "AS existing_customer",
        ] {
            assert!(
                !s.contains(column),
                "{column} is still a per-row subselect in {s}"
            );
        }
    }
    // The company parts come from one statement over all cards.
    let batches = statements
        .iter()
        .filter(|s| s.contains("FROM crm.company") && s.contains("AS use_cases"))
        .count();
    assert_eq!(batches, 1, "{statements:#?}");
}

const OLD_SEATS: &str = "CASE WHEN jsonb_typeof(dc.custom->'seats') = 'number' THEN (dc.custom->>'seats')::numeric::bigint END";

/// The statement the board ran per stage before PF-05 (a literal copy of its shape).
fn old_stage_sql(closed: bool) -> String {
    let sort = if closed {
        "d.closed_at DESC, d.id"
    } else {
        "d.rank ASC, d.id"
    };
    format!(
        "SELECT d.id, d.number, d.status, d.rank, d.value_cents, d.closed_at, d.lost_reason, \
         (SELECT s.key FROM crm.stage s WHERE s.id = d.stage_id) AS stage_key, \
         (SELECT dc.number FROM crm.company dc WHERE dc.id = d.company_id) AS company_number, \
         (SELECT dc.name FROM crm.company dc WHERE dc.id = d.company_id) AS company_name, \
         (SELECT {OLD_SEATS} FROM crm.company dc WHERE dc.id = d.company_id) AS seats, \
         (SELECT ARRAY(SELECT jsonb_array_elements_text(CASE WHEN jsonb_typeof(dc.custom->'use_cases') = 'array' THEN dc.custom->'use_cases' ELSE '[]'::jsonb END)) FROM crm.company dc WHERE dc.id = d.company_id) AS use_cases, \
         (SELECT COALESCE(dc.custom->>'existing_customer' = 'true', false) FROM crm.company dc WHERE dc.id = d.company_id) AS existing_customer, \
         count(*) OVER () AS col_count, COALESCE(sum(d.value_cents) OVER (), 0)::bigint AS col_value \
         FROM crm.deal d WHERE d.deleted_at IS NULL \
         AND (SELECT s.key FROM crm.stage s WHERE s.id = d.stage_id) = $1 \
         AND (SELECT dc.status FROM crm.company dc WHERE dc.id = d.company_id) = 'active' \
         ORDER BY {sort} LIMIT $2"
    )
}

#[tokio::test]
async fn the_board_equals_what_the_old_per_stage_statements_returned() {
    let fx = Fx::new().await;
    seed(&fx).await;
    let limit = 1_i64;
    let (_, board) = statements_of_board(&fx, 1).await;
    assert_eq!(board.stages.len(), 6);
    for column in &board.stages {
        let closed = matches!(column.key.as_str(), "won" | "lost");
        let rows = sqlx::query(sqlx::AssertSqlSafe(old_stage_sql(closed)))
            .bind(&column.key)
            .bind(limit)
            .fetch_all(fx.test.admin())
            .await
            .unwrap();
        let ids: Vec<uuid::Uuid> = rows.iter().map(|r| r.get("id")).collect();
        let got: Vec<uuid::Uuid> = column.cards.iter().map(|c| c.id.as_uuid()).collect();
        assert_eq!(got, ids, "cards of {}", column.key);
        if let Some(first) = rows.first() {
            let count: i64 = first.get("col_count");
            let value: i64 = first.get("col_value");
            assert_eq!(
                column.count,
                u64::try_from(count).unwrap(),
                "{}",
                column.key
            );
            if column.key != "lost" {
                assert_eq!(column.value_cents, value, "{}", column.key);
            }
        } else {
            assert_eq!(column.count, 0);
        }
        for (card, row) in column.cards.iter().zip(&rows) {
            let n: i64 = row.get("company_number");
            assert_eq!(card.company, format!("C-{n}"));
            assert_eq!(card.company_name, row.get::<String, _>("company_name"));
            assert_eq!(card.seats, row.get::<Option<i64>, _>("seats"));
            assert_eq!(card.use_cases, row.get::<Vec<String>, _>("use_cases"));
            assert_eq!(
                card.existing_customer,
                row.get::<bool, _>("existing_customer")
            );
            assert_eq!(card.stage, row.get::<String, _>("stage_key"));
            assert_eq!(card.value_cents, row.get::<Option<i64>, _>("value_cents"));
            assert_eq!(card.rank, row.get::<String, _>("rank"));
            assert_eq!(
                card.lost_reason,
                row.get::<Option<String>, _>("lost_reason")
            );
        }
    }
    // A column that overflows the page continues from its cursor, in the old order and with the
    // same totals, for an open and for a closed stage.
    for key in ["demo", "won"] {
        let column = board.stages.iter().find(|c| c.key == key).unwrap();
        let cursor = column.next_cursor.as_deref().expect("the column overflows");
        let next = fx
            .service
            .board_column(&fx.cx(member(1)), "sales", key, None, Some(cursor), Some(1))
            .await
            .unwrap();
        let rows = sqlx::query(sqlx::AssertSqlSafe(old_stage_sql(key == "won")))
            .bind(key)
            .bind(2_i64)
            .fetch_all(fx.test.admin())
            .await
            .unwrap();
        let second: uuid::Uuid = rows[1].get("id");
        assert_eq!(next.cards.len(), 1);
        assert_eq!(next.cards[0].id.as_uuid(), second, "{key}");
        assert_eq!(next.count, column.count);
        assert_eq!(next.value_cents, column.value_cents);
        assert!(next.next_cursor.is_none());
    }
}

async fn summary_statements(
    fx: &Fx,
    who: wrapt_core::Principal,
) -> (Vec<String>, wrapt_crm_api::PipelineSummary) {
    let cap = capture();
    let summary = fx
        .service
        .pipeline_summary(&fx.cx(who), "sales")
        .await
        .unwrap();
    (cap.finish(), summary)
}

fn assert_summary_matches_board(summary: &wrapt_crm_api::PipelineSummary, board: &Board) {
    assert_eq!(summary.pipeline, "sales");
    assert_eq!(summary.stages.len(), board.stages.len());
    for (s, c) in summary.stages.iter().zip(&board.stages) {
        assert_eq!((s.key.as_str(), s.kind), (c.key.as_str(), c.kind));
        assert_eq!(s.count, c.count, "count of {}", s.key);
        assert_eq!(s.value_cents, c.value_cents, "value of {}", s.key);
    }
}

#[tokio::test]
async fn the_pipeline_summary_equals_the_board_headers_in_a_constant_number_of_statements() {
    let fx = Fx::new().await;
    seed(&fx).await;
    let (six, summary) = summary_statements(&fx, member(1)).await;
    let (_, board) = statements_of_board(&fx, 5).await;
    assert_summary_matches_board(&summary, &board);
    assert!(
        summary
            .stages
            .iter()
            .any(|s| s.count > 0 && s.value_cents > 0)
    );
    // Fewer stages, the same statements.
    for (deal, stage) in [
        ("D-2", "inbound"),
        ("D-3", "inbound"),
        ("D-4", "inbound"),
        ("D-5", "inbound"),
    ] {
        fx.service
            .move_deal(&fx.cx(member(1)), deal, cmd(json!({"stage": stage})), None)
            .await
            .unwrap();
    }
    sqlx::query("DELETE FROM crm.deal_stage_entry")
        .execute(fx.test.admin())
        .await
        .unwrap();
    sqlx::query("DELETE FROM crm.deal WHERE number = 8")
        .execute(fx.test.admin())
        .await
        .unwrap();
    sqlx::query("DELETE FROM crm.stage WHERE key IN ('contacted', 'demo', 'pilot', 'lost')")
        .execute(fx.test.admin())
        .await
        .unwrap();
    let (two, summary) = summary_statements(&fx, member(1)).await;
    assert_eq!(summary.stages.len(), 2);
    println!(
        "summary statements: {} at 6 stages, {} at 2",
        six.len(),
        two.len()
    );
    assert_eq!(six.len(), two.len(), "{six:#?}\n{two:#?}");
    assert!(
        six.len() <= 3,
        "the summary is one stage lookup and one grouped read: {six:#?}"
    );
}

#[tokio::test]
async fn the_pipeline_summary_counts_only_what_the_viewer_can_read() {
    let fx = Fx::new().await;
    seed(&fx).await;
    let (_, before) = summary_statements(&fx, member(2)).await;
    // D-3 (Demo) and D-6 (Won) become unreadable to everyone without an ACL entry.
    sqlx::query("UPDATE crm.deal SET visibility = 'restricted', acl_principals = '{}' WHERE number IN (3, 6)")
        .execute(fx.test.admin())
        .await
        .unwrap();
    let (_, after) = summary_statements(&fx, member(2)).await;
    let board = fx
        .service
        .board(&fx.cx(member(2)), "sales", None, Some(5))
        .await
        .unwrap();
    assert_summary_matches_board(&after, &board);
    let of = |s: &wrapt_crm_api::PipelineSummary, key: &str| {
        s.stages.iter().find(|x| x.key == key).unwrap().count
    };
    assert_eq!(of(&after, "demo"), of(&before, "demo") - 1);
    assert_eq!(of(&after, "won"), of(&before, "won") - 1);
    // A pipeline that does not exist is not found.
    let missing = fx
        .service
        .pipeline_summary(&fx.cx(member(1)), "nope")
        .await
        .unwrap_err();
    assert_eq!(missing, wrapt_crm_api::CrmError::NotFound);
}

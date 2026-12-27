//! The D10/D14 content-free schema, constraints and indexes.
#![allow(clippy::unwrap_used)]
use crate::pipeline_support;
use pipeline_support::*;

#[tokio::test]
async fn call_gate_and_batch_columns_constraints_and_indexes_match_the_plan() {
    let db = database().await;
    for (table, expected) in [
        (
            "call",
            vec![
                "id",
                "created_at",
                "finished_at",
                "route",
                "prompt_id",
                "prompt_version",
                "model",
                "served_model",
                "provider",
                "geo",
                "lane",
                "kind",
                "actor",
                "on_behalf_of",
                "subject_ref",
                "run_ref",
                "thread_ref",
                "input_refs",
                "data_classes",
                "input_tokens",
                "output_tokens",
                "cache_read_tokens",
                "cache_creation_tokens",
                "web_search_requests",
                "iterations",
                "fallback_used",
                "stop_reason",
                "refusal_category",
                "outcome",
                "error_code",
                "latency_ms",
                "attempts",
                "request_id",
                "batch_id",
                "custom_id",
            ],
        ),
        (
            "rate_gate",
            vec![
                "provider",
                "model",
                "blocked_until",
                "requests_limit",
                "requests_remaining",
                "requests_reset",
                "input_tokens_limit",
                "input_tokens_remaining",
                "input_tokens_reset",
                "updated_at",
            ],
        ),
        (
            "batch",
            vec![
                "id",
                "route",
                "prompt_version",
                "model",
                "actor",
                "on_behalf_of",
                "item_count",
                "created_at",
                "collected_at",
            ],
        ),
        (
            "batch_item",
            vec![
                "batch_id",
                "custom_id",
                "input_refs",
                "data_classes",
                "subject_ref",
                "run_ref",
                "thread_ref",
                "state",
                "ai_call_id",
            ],
        ),
    ] {
        let columns:Vec<String>=sqlx::query_scalar("SELECT column_name::text FROM information_schema.columns WHERE table_schema='ai' AND table_name=$1 ORDER BY ordinal_position").bind(table).fetch_all(db.admin()).await.unwrap();
        assert_eq!(columns, expected);
    }
    let narrow: i64 = sqlx::query_scalar("SELECT count(*) FROM information_schema.columns WHERE table_schema='ai' AND data_type='integer'")
        .fetch_one(db.admin()).await.unwrap();
    assert_eq!(narrow, 0, "AI counters and prompt versions use bigint");
    let indexes: Vec<String> = sqlx::query_scalar(
        "SELECT indexdef FROM pg_indexes WHERE schemaname='ai' AND tablename='call'",
    )
    .fetch_all(db.admin())
    .await
    .unwrap();
    for key in ["(route, created_at)", "(run_ref)", "(subject_ref)"] {
        assert!(indexes.iter().any(|i| i.contains(key)));
    }
    let (ai, r) = make(&db, fake(vec![answer("end_turn", "ok")]), g3::ROUTE);
    wrapt_ai_api::AiService::call(&ai, &cx(), r, input())
        .await
        .unwrap();
    for sql in [
        "UPDATE ai.call SET kind = 'unknown'",
        "UPDATE ai.call SET outcome = 'unknown'",
    ] {
        let e = sqlx::query(sql).execute(db.admin()).await.unwrap_err();
        assert_eq!(
            e.as_database_error().unwrap().code().as_deref(),
            Some("23514")
        );
    }
    sqlx::query("INSERT INTO ai.batch (id,route,prompt_version,model,actor,on_behalf_of,item_count,created_at) VALUES ('batch_sample','tasks.answer',1,'claude-opus-5-5','{}',$1,1,$2)").bind(cx().actor().user_id().as_uuid()).bind(cx().now()).execute(db.admin()).await.unwrap();
    for state in ["pending", "collected", "rerun", "failed"] {
        sqlx::query("INSERT INTO ai.batch_item (batch_id,custom_id,input_refs,data_classes,state) VALUES ('batch_sample',$1,'{}','{}',$1)").bind(state).execute(db.admin()).await.unwrap();
    }
    let e=sqlx::query("INSERT INTO ai.batch_item (batch_id,custom_id,input_refs,data_classes,state) VALUES ('batch_sample','bad','{}','{}','unknown')").execute(db.admin()).await.unwrap_err();
    assert_eq!(
        e.as_database_error().unwrap().code().as_deref(),
        Some("23514")
    );
    db.close().await.unwrap();
}

/// Retention plan D7: the autovacuum and fillfactor profile of every approved `ai` table.
#[tokio::test]
async fn ai_tables_carry_their_autovacuum_profile() {
    let test = wrapt_testkit::TestDb::new().await.unwrap();
    let cases: [(&str, &[&str]); 2] = [
        (
            "ai.call",
            &["autovacuum_vacuum_scale_factor=0.02", "fillfactor=85"],
        ),
        (
            "ai.rate_gate",
            &[
                "autovacuum_analyze_scale_factor=0.5",
                "autovacuum_vacuum_scale_factor=0",
                "autovacuum_vacuum_threshold=50",
                "fillfactor=50",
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
        let mut expected: Vec<&str> = expected.to_vec();
        expected.sort_unstable();
        assert_eq!(options, expected, "{table}");
    }
}

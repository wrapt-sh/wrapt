//! G1: audit read predicates, table union and stable keyset pagination.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::json;
use sqlx::AssertSqlSafe;
use uuid::Uuid;
use wrapt_core::Timestamp;
use wrapt_core::actor::ActorKind;
use wrapt_events::audit_read::{self, ActionFilter, AuditCursor, AuditQuery};
use wrapt_events::{AuditCategory, AuditOutcome};
use wrapt_testkit::TestDb;

async fn seed(test: &TestDb) {
    for (n, category, actor, action, outcome) in [
        (1, "security", "user", "token.created", "success"),
        (2, "domain_write", "agent", "tasks.task.updated", "success"),
        (
            3,
            "sensitive_read",
            "integration",
            "tasks.task.read",
            "denied",
        ),
        (4, "agent_call", "agent", "tasks.task.read", "failed"),
        (5, "security", "system", "system.started", "success"),
    ] {
        let table = if category == "agent_call" {
            "audit.agent_call"
        } else {
            "audit.entry"
        };
        sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO {table} (id,occurred_at,category,action,outcome,actor,actor_user_id,agent_ref,subject_ref,correlation_id,ip,user_agent,request_id) \
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,'203.0.113.7','Wrapt test',$11)"
        )))
        .bind(Uuid::from_u128(n))
        .bind("2026-10-25T12:00:00Z".parse::<Timestamp>().unwrap())
        .bind(category).bind(action).bind(outcome)
        .bind(json!({"type":actor,"user_id":Uuid::from_u128(if n == 1 || n == 2 || n == 4 { 10 } else { 20 })}))
        .bind(Uuid::from_u128(if n == 1 || n == 2 || n == 4 { 10 } else { 20 }))
        .bind((actor == "agent").then_some("TH-1"))
        .bind(if n == 5 { "T-2" } else { "T-1" })
        .bind(Uuid::from_u128(if n == 5 { 31 } else { 30 }))
        .bind(Uuid::from_u128(40).to_string())
        .execute(test.admin()).await.unwrap();
    }
}

async fn ids(test: &TestDb, query: &AuditQuery) -> Vec<u128> {
    audit_read::list(test.db(), &support::ctx(), query, None, 200)
        .await
        .unwrap()
        .iter()
        .map(|r| r.id.as_u128())
        .collect()
}

#[tokio::test]
async fn filters_alone_and_combined_cover_both_tables_and_actor_semantics() {
    let test = TestDb::new().await.unwrap();
    seed(&test).await;
    assert_eq!(ids(&test, &AuditQuery::default()).await, [5, 4, 3, 2, 1]);
    for (query, expected) in [
        (
            AuditQuery {
                categories: vec![AuditCategory::Security],
                ..Default::default()
            },
            vec![5, 1],
        ),
        (
            AuditQuery {
                categories: vec![AuditCategory::DomainWrite, AuditCategory::AgentCall],
                ..Default::default()
            },
            vec![4, 2],
        ),
        (
            AuditQuery {
                categories: vec![AuditCategory::SensitiveRead],
                ..Default::default()
            },
            vec![3],
        ),
        (
            AuditQuery {
                actor_user_id: Some(Uuid::from_u128(10)),
                ..Default::default()
            },
            vec![4, 2, 1],
        ),
        (
            AuditQuery {
                actor_type: Some(ActorKind::User),
                ..Default::default()
            },
            vec![1],
        ),
        (
            AuditQuery {
                actor_type: Some(ActorKind::Integration),
                ..Default::default()
            },
            vec![3],
        ),
        (
            AuditQuery {
                actor_type: Some(ActorKind::System),
                ..Default::default()
            },
            vec![5],
        ),
        (
            AuditQuery {
                agent_ref: Some("TH-1".into()),
                ..Default::default()
            },
            vec![4, 2],
        ),
        (
            AuditQuery {
                subject_ref: Some("T-2".into()),
                ..Default::default()
            },
            vec![5],
        ),
        (
            AuditQuery {
                action: Some(ActionFilter::Exact("tasks.task.read".into())),
                ..Default::default()
            },
            vec![4, 3],
        ),
        (
            AuditQuery {
                action: Some(ActionFilter::Prefix("tasks.".into())),
                ..Default::default()
            },
            vec![4, 3, 2],
        ),
        (
            AuditQuery {
                action: Some(ActionFilter::Prefix("tasks%".into())),
                ..Default::default()
            },
            vec![],
        ),
        (
            AuditQuery {
                outcome: Some(AuditOutcome::Denied),
                ..Default::default()
            },
            vec![3],
        ),
        (
            AuditQuery {
                from: Some("2026-10-25T12:00:00Z".parse().unwrap()),
                ..Default::default()
            },
            vec![5, 4, 3, 2, 1],
        ),
        (
            AuditQuery {
                to: Some("2026-10-25T12:00:00Z".parse().unwrap()),
                ..Default::default()
            },
            vec![],
        ),
        (
            AuditQuery {
                categories: vec![AuditCategory::DomainWrite],
                actor_user_id: Some(Uuid::from_u128(10)),
                actor_type: Some(ActorKind::Agent),
                agent_ref: Some("TH-1".into()),
                subject_ref: Some("T-1".into()),
                action: Some(ActionFilter::Prefix("tasks.".into())),
                outcome: Some(AuditOutcome::Success),
                from: Some("2026-10-25T11:00:00Z".parse().unwrap()),
                to: Some("2026-10-25T13:00:00Z".parse().unwrap()),
            },
            vec![2],
        ),
    ] {
        assert_eq!(ids(&test, &query).await, expected, "{query:?}");
    }
    test.close().await.unwrap();
}

#[tokio::test]
async fn equal_timestamp_pages_get_related_and_capped_export() {
    let test = TestDb::new().await.unwrap();
    seed(&test).await;
    let cx = support::ctx();
    let q = AuditQuery::default();
    let mut after = None;
    let mut all = Vec::new();
    loop {
        let rows = audit_read::list(test.db(), &cx, &q, after, 2)
            .await
            .unwrap();
        if rows.is_empty() {
            break;
        }
        after = rows.last().map(AuditCursor::from);
        all.extend(rows.iter().map(|r| r.id.as_u128()));
    }
    assert_eq!(all, [5, 4, 3, 2, 1]);
    for n in [1, 4] {
        let row = audit_read::get(test.db(), &cx, Uuid::from_u128(n))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.entry.id, Uuid::from_u128(n));
        assert_eq!(row.ip.as_deref(), Some("203.0.113.7"));
        assert_eq!(row.user_agent.as_deref(), Some("Wrapt test"));
        let json = serde_json::to_value(&row.entry).unwrap();
        assert!(json.get("ip").is_none());
        assert!(json.get("user_agent").is_none());
        assert_eq!(row.entry.request_id, Some(Uuid::from_u128(40)));
    }
    assert!(
        audit_read::get(test.db(), &cx, Uuid::nil())
            .await
            .unwrap()
            .is_none()
    );
    let related = audit_read::related(test.db(), &cx, Uuid::from_u128(30), Uuid::from_u128(2), 50)
        .await
        .unwrap();
    assert_eq!(
        related.iter().map(|r| r.id.as_u128()).collect::<Vec<_>>(),
        [4, 3, 1]
    );
    assert_eq!(
        audit_read::export_rows(test.db(), &cx, &q, 5)
            .await
            .unwrap()
            .len(),
        5
    );
    assert!(matches!(
        audit_read::export_rows(test.db(), &cx, &q, 4).await,
        Err(audit_read::AuditReadError::TooManyRows { limit: 4 })
    ));
    test.close().await.unwrap();
}

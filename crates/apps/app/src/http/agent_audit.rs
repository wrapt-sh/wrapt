//! Content-free audit records for REST calls by agents (ID2 D21, ADR-0006 §Audit (4)).
//! The asynchronous writer is the same one the MCP gateway uses; human reads write nothing.

use std::time::Instant;

use serde_json::json;
use wrapt_core::Ctx;
use wrapt_core::principal::PrincipalKind;
use wrapt_events::audit::{AuditCategory, AuditDraft, AuditOutcome, AuditWriter};

/// Queues one agent call, attributed by the request context, on every handler exit. The route
/// is an operation id, never a raw path; details contain only counts, status and latency.
pub(crate) fn record_agent_call(
    writer: Option<&AuditWriter>,
    cx: &Ctx,
    route: &'static str,
    status: u16,
    items: usize,
    started: Instant,
) {
    if cx.principal().kind != PrincipalKind::Agent {
        return;
    }
    let Some(writer) = writer else {
        return;
    };
    let outcome = match status {
        200..=299 | 404 => AuditOutcome::Success,
        401 | 403 => AuditOutcome::Denied,
        _ => AuditOutcome::Failed,
    };
    let latency_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let mut draft = AuditDraft::new(AuditCategory::AgentCall, "rest.call", outcome).details(
        json!({ "route": route, "status": status, "items": items, "latency_ms": latency_ms }),
    );
    draft.request_id = Some(cx.request_id());
    writer.record_async(cx, draft);
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use serde_json::Value;
    use sqlx::Row;
    use wrapt_core::actor::{Actor, AgentInfo, AgentKind};
    use wrapt_core::id::{GrantId, RequestId, UserId};
    use wrapt_core::principal::{AgentScope, Principal, Role};
    use wrapt_core::refs::Ref;
    use wrapt_events::audit::AuditWriterConfig;
    use wrapt_testkit::{TestDb, manual_clock};

    use super::*;

    fn agent_ctx() -> Ctx {
        let user_id = UserId::new();
        let grant_id = GrantId::new();
        let subject: Ref = "TH-1".parse().unwrap();
        let actor = Actor::Agent {
            user_id,
            agent: AgentInfo {
                kind: AgentKind::Thread,
                reference: subject.clone(),
                grant_id,
                provider: "codex".to_owned(),
            },
        };
        let principal = Principal::new(user_id, Role::Member, PrincipalKind::Agent)
            .with_scopes(["tasks:read".parse().unwrap()].into_iter().collect())
            .with_agent(AgentScope::new(
                grant_id,
                subject,
                "2026-10-24T14:00:00Z".parse().unwrap(),
            ));
        Ctx::builder(actor, principal, manual_clock())
            .request_id(RequestId::new())
            .build()
            .unwrap()
    }

    /// ID2 B7a: agent calls retain their outcome and attribution without request content.
    #[tokio::test]
    async fn agent_calls_record_outcomes_attribution_and_only_content_free_details() {
        let test = TestDb::new().await.unwrap();
        let (writer, task) = AuditWriter::spawn(test.db().clone(), AuditWriterConfig::default());
        let cx = agent_ctx();
        let probes = [
            (200, "users_list", 3, "success"),
            (404, "users_get", 0, "success"),
            (400, "users_batch_get", 0, "failed"),
            (401, "users_list", 0, "denied"),
        ];
        for (status, route, items, _) in probes {
            record_agent_call(Some(&writer), &cx, route, status, items, Instant::now());
        }
        writer.flush().await;
        let rows = sqlx::query(
            "SELECT category, action, outcome, actor, actor_user_id, agent_ref, request_id, details \
             FROM audit.agent_call",
        )
        .fetch_all(test.admin())
        .await
        .unwrap();
        writer.shutdown().await;
        task.await.unwrap();

        assert_eq!(rows.len(), probes.len(), "one row per agent call");
        for (status, route, items, outcome) in probes {
            let row = rows
                .iter()
                .find(|row| row.get::<Value, _>("details")["status"] == status)
                .unwrap();
            assert_eq!(row.get::<String, _>("category"), "agent_call");
            assert_eq!(row.get::<String, _>("action"), "rest.call");
            assert_eq!(row.get::<String, _>("outcome"), outcome);
            assert_eq!(
                row.get::<Value, _>("actor"),
                serde_json::to_value(cx.actor()).unwrap()
            );
            assert_eq!(
                row.get::<uuid::Uuid, _>("actor_user_id"),
                cx.principal().user_id.as_uuid()
            );
            assert_eq!(row.get::<String, _>("agent_ref"), "TH-1");
            assert_eq!(
                row.get::<String, _>("request_id"),
                cx.request_id().to_string()
            );
            let details: Value = row.get("details");
            assert!(details["latency_ms"].is_u64());
            assert_eq!(
                details,
                json!({
                    "route": route,
                    "status": status,
                    "items": items,
                    "latency_ms": details["latency_ms"],
                }),
                "exactly the route, status, item count and latency; no request content"
            );
        }
        test.close().await.unwrap();
    }

    /// ID2 D21: human and system reads, and a missing writer, produce no audit row.
    #[tokio::test]
    async fn non_agent_calls_and_a_missing_writer_record_nothing() {
        let test = TestDb::new().await.unwrap();
        let (writer, task) = AuditWriter::spawn(test.db().clone(), AuditWriterConfig::default());
        let user_id = UserId::new();
        let mut contexts = Vec::new();
        for kind in [PrincipalKind::Session, PrincipalKind::Pat] {
            contexts.push(
                Ctx::builder(
                    Actor::User { user_id },
                    Principal::new(user_id, Role::Member, kind),
                    manual_clock(),
                )
                .build()
                .unwrap(),
            );
        }
        contexts.push(Ctx::system("test", manual_clock()));
        for cx in contexts {
            record_agent_call(Some(&writer), &cx, "users_list", 200, 3, Instant::now());
            record_agent_call(None, &cx, "users_list", 200, 3, Instant::now());
        }
        record_agent_call(None, &agent_ctx(), "users_list", 200, 3, Instant::now());
        writer.flush().await;
        let calls: i64 = sqlx::query_scalar("SELECT count(*) FROM audit.agent_call")
            .fetch_one(test.admin())
            .await
            .unwrap();
        let entries: i64 = sqlx::query_scalar("SELECT count(*) FROM audit.entry")
            .fetch_one(test.admin())
            .await
            .unwrap();
        writer.shutdown().await;
        task.await.unwrap();
        assert_eq!(calls, 0, "only agent principals are audited");
        assert_eq!(entries, 0, "no other audit category is written");
        test.close().await.unwrap();
    }
}

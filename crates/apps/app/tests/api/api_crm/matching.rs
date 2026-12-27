//! Matching routes, suggestions and the company timeline against the real application
//! (CC4 F1, F3, D9, D11): schemas are validated against the OpenAPI document, the task timeline
//! items come from the real Tasks events through the `crm.tasks` consumer, and a restricted task
//! is hidden from others and counted.
use super::fixture::World;
use crate::support::{MAYA, TOM};
use serde_json::{Value, json};

async fn world() -> World {
    let w = World::new().await;
    w.company(
        json!({"name": "Kestrel Robotics", "website": "kestrel-robotics.example", "deal": {}}),
    )
    .await;
    w
}

#[tokio::test]
async fn resolve_answers_by_domain_and_by_email_only_with_the_pii_class() {
    let w = world().await;
    let (s, by_domain) = w
        .get(
            &w.tom,
            "/api/v1/crm/resolve",
            "/api/v1/crm/resolve?domain=Kestrel-Robotics.example",
        )
        .await;
    assert_eq!(s, 200, "{by_domain}");
    assert_eq!(by_domain["company"]["key"], "C-1");
    assert_eq!(by_domain["rule"], "domain_exact");
    let (s, b) = w
        .get(
            &w.tom,
            "/api/v1/crm/resolve",
            "/api/v1/crm/resolve?email=jonas@kestrel-robotics.example",
        )
        .await;
    assert_eq!(s, 403, "{b}");
    let (s, b) = w
        .get(&w.tom, "/api/v1/crm/resolve", "/api/v1/crm/resolve")
        .await;
    assert_eq!(s, 422, "{b}");
    let (s, free) = w
        .get(
            &w.tom,
            "/api/v1/crm/resolve",
            "/api/v1/crm/resolve?domain=gmail.com",
        )
        .await;
    assert_eq!((s, free["rule"].as_str()), (200, Some("free_mail")));
}

#[tokio::test]
async fn overrides_and_suggestions_work_over_rest() {
    let w = world().await;
    let (s, o) = w
        .call(
            &w.tom,
            "POST",
            "/api/v1/crm/match-overrides",
            "/api/v1/crm/match-overrides",
            Some(json!({"subject_kind": "domain", "subject_key": "northwind.example", "target": "C-1"})),
        )
        .await;
    assert_eq!(s, 201, "{o}");
    let (_, r) = w
        .get(
            &w.tom,
            "/api/v1/crm/resolve",
            "/api/v1/crm/resolve?domain=northwind.example",
        )
        .await;
    assert_eq!(
        (r["rule"].as_str(), r["company"]["key"].as_str()),
        (Some("override"), Some("C-1"))
    );
    let id = o["id"].as_str().unwrap().to_owned();
    let (s, _) = w
        .call(
            &w.tom,
            "DELETE",
            "/api/v1/crm/match-overrides/{id}",
            &format!("/api/v1/crm/match-overrides/{id}"),
            None,
        )
        .await;
    assert_eq!(s, 204);
    // Two open suggestions waiting for Maya, as the matching service leaves them.
    for domain in ["quillstack.example", "fernhill.example"] {
        sqlx::query("INSERT INTO crm.company_suggestion (domain, derived_name, state, recipients, first_caller_ref, created_at) VALUES ($1, initcap($2), 'open', ARRAY[$3::uuid], 'M-41', now())")
            .bind(domain)
            .bind(domain.split('.').next().unwrap())
            .bind(MAYA.as_uuid())
            .execute(w.t.test.admin())
            .await
            .unwrap();
    }
    let (s, list) = w
        .get(
            &w.maya,
            "/api/v1/crm/suggestions",
            "/api/v1/crm/suggestions",
        )
        .await;
    assert_eq!(s, 200, "{list}");
    assert_eq!(list.as_array().unwrap().len(), 2);
    let (_, tom) = w
        .get(&w.tom, "/api/v1/crm/suggestions", "/api/v1/crm/suggestions")
        .await;
    assert!(
        tom.as_array().unwrap().is_empty(),
        "only the meeting owner sees them"
    );
    let (s, company) = w
        .call(
            &w.maya,
            "POST",
            "/api/v1/crm/suggestions/{domain}:add",
            "/api/v1/crm/suggestions/quillstack.example:add",
            Some(json!({"create_deal": true})),
        )
        .await;
    assert_eq!(s, 201, "{company}");
    assert_eq!(company["name"], "Quillstack");
    assert!(company["deal"].is_object());
    let (s, b) = w
        .call(
            &w.tom,
            "POST",
            "/api/v1/crm/suggestions/{domain}:ignore",
            "/api/v1/crm/suggestions/fernhill.example:ignore",
            None,
        )
        .await;
    assert_eq!(s, 404, "{b}");
    let (s, _) = w
        .call(
            &w.maya,
            "POST",
            "/api/v1/crm/suggestions/{domain}:ignore",
            "/api/v1/crm/suggestions/fernhill.example:ignore",
            None,
        )
        .await;
    assert_eq!(s, 204);
    let (_, rest) = w
        .get(
            &w.maya,
            "/api/v1/crm/suggestions",
            "/api/v1/crm/suggestions",
        )
        .await;
    assert!(rest.as_array().unwrap().is_empty());
}

#[tokio::test]
async fn the_timeline_carries_task_items_and_hides_a_restricted_task() {
    let w = world().await;
    let (s, deal) = w
        .set_next(
            "D-1",
            json!({"kind": "follow_up", "due": "2026-11-02", "request_id": "r1"}),
        )
        .await;
    assert_eq!(s, 200, "{deal}");
    w.drain().await;
    let timeline = |who| {
        let w = &w;
        async move {
            let (s, b) = w
                .get(
                    who,
                    "/api/v1/companies/{key}/timeline",
                    "/api/v1/companies/C-1/timeline",
                )
                .await;
            assert_eq!(s, 200, "{b}");
            b
        }
    };
    let kinds = |page: &Value| {
        let mut k: Vec<String> = page["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["kind"].as_str().unwrap().to_owned())
            .collect();
        k.sort();
        k
    };
    let tom = timeline(&w.tom).await;
    assert_eq!(
        kinds(&tom),
        ["crm.created", "crm.created", "task.created"],
        "{tom}"
    );
    assert_eq!(tom["hidden_count"], 0);
    // Completing the task writes `task.completed`.
    let (s, b) = w
        .call(
            &w.maya,
            "PATCH",
            "/api/v1/tasks/{key}",
            "/api/v1/tasks/T-1",
            Some(json!({"status": "done"})),
        )
        .await;
    assert_eq!(s, 200, "{b}");
    w.drain().await;
    assert!(kinds(&timeline(&w.maya).await).contains(&"task.completed".to_owned()));
    // Narrowed to Maya: Tom keeps the company's own items and sees the hidden ones counted.
    let (s, b) = w
        .call(
            &w.maya,
            "POST",
            "/api/v1/tasks/{key}:setVisibility",
            "/api/v1/tasks/T-1:setVisibility",
            Some(json!({"visibility": "restricted", "principals": [MAYA]})),
        )
        .await;
    assert_eq!(s, 200, "{b}");
    w.drain().await;
    let tom = timeline(&w.tom).await;
    assert_eq!(kinds(&tom), ["crm.created", "crm.created"], "{tom}");
    assert_eq!(tom["hidden_count"], 2, "created and completed");
    let maya = timeline(&w.maya).await;
    assert_eq!(maya["hidden_count"], 0);
    assert!(kinds(&maya).contains(&"task.created".to_owned()));
    let (s, filtered) = w
        .get(
            &w.tom,
            "/api/v1/companies/{key}/timeline",
            "/api/v1/companies/C-1/timeline?kinds=task&limit=5",
        )
        .await;
    assert_eq!(
        (
            s,
            filtered["items"].as_array().unwrap().len(),
            filtered["hidden_count"].as_u64()
        ),
        (200, 0, Some(2))
    );
    let (s, _) = w
        .get(
            &w.tom,
            "/api/v1/companies/{key}/timeline",
            "/api/v1/companies/C-1/timeline?kinds=bogus",
        )
        .await;
    assert_eq!(s, 422);
    let _ = TOM;
}

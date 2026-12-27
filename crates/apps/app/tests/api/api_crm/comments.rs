//! Comments on CRM entities (CC4 D19): allowed on companies and deals with their activity under
//! the company, refused on persons, and refused while the module is off.
use super::fixture::World;
use serde_json::json;

async fn comment(w: &World, subject: &str) -> (u16, serde_json::Value) {
    w.call(
        &w.maya,
        "POST",
        "/api/v1/comments",
        "/api/v1/comments",
        Some(json!({"subject": subject, "body_md": "Fictional note for the account team"})),
    )
    .await
}

#[tokio::test]
async fn companies_and_deals_take_comments_and_persons_do_not() {
    let w = World::new().await;
    w.company(json!({"name": "Kestrel Robotics", "deal": {}}))
        .await;
    let (s, b) = w
        .call(
            &w.maya,
            "POST",
            "/api/v1/people",
            "/api/v1/people",
            Some(json!({"full_name": "Jonas Example"})),
        )
        .await;
    assert_eq!(s, 201, "{b}");
    for subject in ["C-1", "D-1"] {
        let (s, b) = comment(&w, subject).await;
        assert_eq!(s, 201, "{subject}: {b}");
    }
    let (s, b) = comment(&w, "P-1").await;
    assert_eq!(s, 403, "{b}");
    w.drain().await;
    // Both comments appear in the company's activity (the deal's through `related_ids`).
    let entries: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM events.activity a JOIN events.outbox o ON o.id = a.event_id \
         JOIN graph.entity e ON e.prefix = 'C' AND e.number = 1 \
         WHERE o.type = 'comments.comment.created' AND (a.subject_id = e.id OR e.id = ANY(a.related_ids))",
    )
    .fetch_one(w.t.test.admin())
    .await
    .unwrap();
    assert!(entries >= 1, "{entries}");
    let on_deal: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM events.activity a JOIN events.outbox o ON o.id = a.event_id \
         JOIN graph.entity e ON e.prefix = 'D' AND e.number = 1 \
         WHERE o.type = 'comments.comment.created' AND a.subject_id = e.id",
    )
    .fetch_one(w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(on_deal, 1);
}

#[tokio::test]
async fn comments_are_refused_while_the_module_is_off() {
    let w = World::new().await;
    w.company(json!({"name": "Kestrel Robotics", "deal": {}}))
        .await;
    let (s, b) = comment(&w, "C-1").await;
    assert_eq!(s, 201, "{b}");
    let (s, b) = w
        .call(
            &w.maya,
            "PATCH",
            "/api/v1/admin/settings/{key}",
            "/api/v1/admin/settings/crm.enabled",
            Some(json!({"value": {"all": false}})),
        )
        .await;
    assert_eq!(s, 200, "{b}");
    w.t.app.platform.settings.load().await.unwrap();
    let (s, b) = comment(&w, "C-1").await;
    assert_eq!(s, 403, "{b}");
    let (s, b) = comment(&w, "D-1").await;
    assert_eq!(s, 403, "{b}");
}

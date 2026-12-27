//! `GET /crm/export` through the composed app (CC4 C3, D7).
use super::fixture::World;
use serde_json::json;

#[tokio::test]
async fn the_export_route_serves_csv_as_an_attachment_and_validates_its_input() {
    let w = World::new().await;
    w.company(
        json!({"name": "Kestrel Robotics", "website": "kestrel-robotics.example", "deal": {}}),
    )
    .await;
    for (entity, header, lines) in [
        ("companies", "Key,Name,Status", 2),
        ("contacts", "Key,Name,Title", 1),
        ("deals", "Key,Company,Company name", 2),
    ] {
        let (s, headers, body) = w
            .text(&w.tom, &format!("/api/v1/crm/export?entity={entity}"))
            .await;
        assert_eq!(s, 200, "{entity}: {body}");
        assert_eq!(headers["content-type"], "text/csv; charset=utf-8");
        assert_eq!(
            headers["content-disposition"],
            format!("attachment; filename=\"crm-{entity}.csv\"").as_str()
        );
        assert!(body.starts_with(header), "{body}");
        assert_eq!(body.split("\r\n").filter(|l| !l.is_empty()).count(), lines);
    }
    let (s, _, _) = w.text(&w.tom, "/api/v1/crm/export?entity=nope").await;
    assert_eq!(s, 400);
    let (s, _, _) = w.text(&w.tom, "/api/v1/crm/export").await;
    assert_eq!(s, 400);
    // Each export is audited with counts only.
    let audited: i64 =
        sqlx::query_scalar("SELECT count(*) FROM audit.entry WHERE action = 'crm.export'")
            .fetch_one(w.t.test.admin())
            .await
            .unwrap();
    assert_eq!(audited, 3);
}

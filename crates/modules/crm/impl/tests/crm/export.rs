//! CSV export (CC4 C3, D7): the three entities, RFC 4180, formula escaping, masking without the
//! class, agents refused, and an audit entry with counts and no content.

use serde_json::json;
use sqlx::Row;
use wrapt_core::actor::AgentKind;
use wrapt_crm_api::{CrmError, ExportEntity};

use crate::support::{Fx, cmd, member, pii_member};

const BULLETS: &str = "\u{2022}\u{2022}\u{2022}";

/// `=SUM(1)` company with a comma name, a person with a quote in the name, one deal.
async fn world(fx: &Fx) {
    let cx = fx.cx(pii_member(1));
    fx.service
        .create_company(
            &cx,
            cmd(json!({
                "name": "=cmd|calc, \"Inc\"", "website": "kestrel-robotics.example",
                "owner_id": member(1).user_id, "source": "+Conference",
                "custom": {"seats": 14}, "deal": {}
            })),
        )
        .await
        .unwrap();
    fx.service
        .create_company(&cx, cmd(json!({"name": "Tessellate AI"})))
        .await
        .unwrap();
    fx.service
        .add_contact(
            &cx,
            "C-1",
            cmd(json!({
                "person": {
                    "full_name": "Jonas \"JJ\" Example",
                    "emails": [{"email": "jonas@kestrel-robotics.example"}],
                    "phone": "+1 555 010 4242",
                    "linkedin_url": "https://www.linkedin.example/in/jonas"
                },
                "title": "@CTO",
                "is_primary_contact": true
            })),
        )
        .await
        .unwrap();
}

fn rows(csv: &str) -> Vec<&str> {
    csv.split("\r\n").filter(|l| !l.is_empty()).collect()
}

#[tokio::test]
async fn the_three_entities_have_their_header_rows_and_one_row_per_readable_record() {
    let fx = Fx::new().await;
    world(&fx).await;
    let cx = fx.cx(pii_member(1));
    let companies = fx
        .service
        .export(&cx, ExportEntity::Companies)
        .await
        .unwrap();
    let lines = rows(&companies);
    assert_eq!(
        lines[0],
        "Key,Name,Status,Relationship,Owner,Website,Primary domain,Source,Origin,Open deal,Stage,Seats,Last activity,Created"
    );
    assert_eq!(lines.len(), 3);
    assert!(lines[1].starts_with("C-1,"));
    assert!(lines[2].starts_with("C-2,Tessellate AI,active,"));
    let contacts = fx
        .service
        .export(&cx, ExportEntity::Contacts)
        .await
        .unwrap();
    let lines = rows(&contacts);
    assert_eq!(
        lines[0],
        "Key,Name,Title,Company,Company name,Email,Phone,LinkedIn,Last meeting,Created"
    );
    assert_eq!(lines.len(), 2);
    let deals = fx.service.export(&cx, ExportEntity::Deals).await.unwrap();
    let lines = rows(&deals);
    assert_eq!(
        lines[0],
        "Key,Company,Company name,Pipeline,Stage,Status,Owner,Value (USD),Price,Quantity,One-time (USD),Weighted (USD),Next action,Next action due,Stage entered,Closed,Lost reason"
    );
    assert_eq!(lines.len(), 2);
    assert!(lines[1].starts_with("D-1,C-1,"), "{}", lines[1]);
    assert!(
        lines[1].contains(",sales,inbound,open,,,,14,"),
        "{}",
        lines[1]
    );
    // Deleted companies and their deals leave the export.
    fx.service.delete_company(&cx, "C-1", None).await.unwrap();
    let companies = fx
        .service
        .export(&cx, ExportEntity::Companies)
        .await
        .unwrap();
    assert_eq!(rows(&companies).len(), 2);
    let deals = fx.service.export(&cx, ExportEntity::Deals).await.unwrap();
    assert_eq!(rows(&deals).len(), 1);
}

#[tokio::test]
async fn cells_are_quoted_per_rfc_4180_and_formulas_are_escaped() {
    let fx = Fx::new().await;
    world(&fx).await;
    let cx = fx.cx(pii_member(1));
    let companies = fx
        .service
        .export(&cx, ExportEntity::Companies)
        .await
        .unwrap();
    let row = rows(&companies)[1];
    // A formula prefix is neutralised first, then the cell is quoted for its comma and quotes.
    assert!(row.contains("\"'=cmd|calc, \"\"Inc\"\"\""), "{row}");
    assert!(row.contains(",'+Conference,"), "{row}");
    let contacts = fx
        .service
        .export(&cx, ExportEntity::Contacts)
        .await
        .unwrap();
    let row = rows(&contacts)[1];
    assert!(row.contains("\"Jonas \"\"JJ\"\" Example\""), "{row}");
    assert!(row.contains(",'@CTO,"), "{row}");
    // Records end in CRLF.
    assert!(contacts.ends_with("\r\n"));
}

#[tokio::test]
async fn without_the_class_contact_details_are_masked() {
    let fx = Fx::new().await;
    world(&fx).await;
    let clear = fx
        .service
        .export(&fx.cx(pii_member(1)), ExportEntity::Contacts)
        .await
        .unwrap();
    assert!(clear.contains("jonas@kestrel-robotics.example"));
    assert!(clear.contains("+1 555 010 4242"));
    assert!(clear.contains("https://www.linkedin.example/in/jonas"));
    let masked = fx
        .service
        .export(&fx.cx(member(2)), ExportEntity::Contacts)
        .await
        .unwrap();
    assert!(!masked.contains("jonas@"), "{masked}");
    assert!(!masked.contains("4242"), "{masked}");
    assert!(!masked.contains("linkedin"), "{masked}");
    assert!(
        masked.contains(&format!("j{BULLETS}@kestrel-robotics.example")),
        "{masked}"
    );
    assert!(masked.contains(&format!("{BULLETS}42")), "{masked}");
}

#[tokio::test]
async fn agents_are_refused_and_nothing_is_audited_for_them() {
    let fx = Fx::new().await;
    world(&fx).await;
    for kind in [AgentKind::Thread, AgentKind::LoopRun] {
        let cx = fx.agent_cx(kind, true);
        for entity in [
            ExportEntity::Companies,
            ExportEntity::Contacts,
            ExportEntity::Deals,
        ] {
            assert_eq!(
                fx.service.export(&cx, entity).await.unwrap_err(),
                CrmError::Forbidden
            );
        }
    }
    let audited: i64 = fx
        .scalar("SELECT count(*) FROM audit.entry WHERE action = 'crm.export'")
        .await;
    assert_eq!(audited, 0);
    // The module off answers Disabled first.
    fx.gate(false).await;
    assert_eq!(
        fx.service
            .export(&fx.cx(member(1)), ExportEntity::Companies)
            .await
            .unwrap_err(),
        CrmError::Disabled
    );
}

#[tokio::test]
async fn an_export_is_audited_with_the_entity_and_the_row_count_and_no_content() {
    let fx = Fx::new().await;
    world(&fx).await;
    let cx = fx.cx(pii_member(1));
    fx.service
        .export(&cx, ExportEntity::Companies)
        .await
        .unwrap();
    fx.service
        .export(&cx, ExportEntity::Contacts)
        .await
        .unwrap();
    let rows = sqlx::query(
        "SELECT category, details, actor_user_id FROM audit.entry WHERE action = 'crm.export' ORDER BY occurred_at, id",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].get::<String, _>("category"), "sensitive_read");
    assert_eq!(
        rows[0].get::<serde_json::Value, _>("details"),
        json!({"entity": "companies", "rows": 2})
    );
    assert_eq!(
        rows[1].get::<serde_json::Value, _>("details"),
        json!({"entity": "contacts", "rows": 1})
    );
    let text = rows[0].get::<serde_json::Value, _>("details").to_string();
    assert!(!text.contains("Kestrel") && !text.contains("jonas"));
}

//! Base ADR-0009 authorization of CRM entities (`org`, no data class; PII is field-level),
//! before the service's creator-or-admin delete and agent rules.

use std::path::Path;

use wrapt_authz::{Action, decide};
use wrapt_testkit::authz::run_matrix;

#[test]
fn the_matrix_holds_and_covers_every_action() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("authz_matrix.yaml");
    let actions: Vec<_> = Action::ALL.iter().map(|a| a.as_str()).collect();
    let report = run_matrix(&path, &actions, |p, action, r| {
        decide(p, action.parse::<Action>().unwrap(), r)
    })
    .unwrap_or_else(|e| panic!("{e}"));
    assert!(report.rows >= 14, "{report:?}");
    assert_eq!(report.checks, report.rows * actions.len());
}

#[test]
fn the_matrix_names_the_crm_module_and_the_pii_class() {
    let text =
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("authz_matrix.yaml"))
            .unwrap();
    assert!(text.contains("\"module\": \"crm\""));
    assert!(!text.contains("\"module\": \"tasks\""));
    assert!(text.contains("crm:read") && text.contains("crm:write"));
    assert!(text.contains("crm.pii"));
}

#[test]
fn the_pricing_endpoints_are_pinned_in_the_matrix() {
    let text =
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("authz_matrix.yaml"))
            .unwrap();
    for endpoint in [":previewPricing", ":linkDeals", "stage-hints"] {
        assert!(text.contains(endpoint), "{endpoint}");
    }
}

/// The service follows the rows above: pricing changes need the `admin` action, hints the `read`.
#[tokio::test]
async fn the_pricing_endpoints_follow_the_matrix_rows() {
    use serde_json::json;
    use wrapt_core::actor::AgentKind;
    use wrapt_crm_api::{CrmError, LinkDeals, PricingRule};

    use crate::support::{Fx, admin, agent, cmd, guest, member};
    let fx = Fx::new().await;
    let rule: PricingRule = cmd(json!({
        "mode": "manual", "counted_field": null, "unit_label": "seat",
        "unit_label_plural": "seats", "include_one_time": false, "offer": [],
        "stage_probabilities": {},
    }));
    let link: LinkDeals = cmd(json!({"price_id": "price_x", "deals": ["D-1"], "dry_run": true}));
    let (actor, principal) = agent(1, AgentKind::Thread, false);
    let agent_cx = wrapt_core::Ctx::builder(actor, principal, fx.clock.clone())
        .build()
        .unwrap();
    for cx in [fx.cx(member(1)), fx.cx(admin(9)), agent_cx.clone()] {
        assert!(fx.service.stage_hints(&cx, "sales").await.is_ok());
    }
    for cx in [fx.cx(member(1)), agent_cx] {
        assert_eq!(
            fx.service
                .preview_pricing(&cx, "sales", rule.clone())
                .await
                .unwrap_err(),
            CrmError::Forbidden
        );
        assert_eq!(
            fx.service
                .link_deals(&cx, "sales", link.clone())
                .await
                .unwrap_err(),
            CrmError::Forbidden
        );
    }
    assert!(
        fx.service
            .stage_hints(&fx.cx(guest(5)), "sales")
            .await
            .is_err()
    );
}

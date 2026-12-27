//! Base ADR-0009 authorization of Revenue (`dc:revenue` on the content, `dc:crm.pii` on customer
//! emails and addresses), before the service's own `data_class_required` answer.

use std::path::Path;

use wrapt_authz::{Action, decide};
use wrapt_testkit::authz::run_matrix;

#[test]
fn the_matrix_holds_and_covers_its_actions() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("authz_matrix.yaml");
    let actions = ["read", "write", "admin"];
    let report = run_matrix(&path, &actions, |p, action, r| {
        decide(p, action.parse::<Action>().unwrap(), r)
    })
    .unwrap_or_else(|e| panic!("{e}"));
    assert!(report.rows >= 34, "{report:?}");
    assert_eq!(report.checks, report.rows * actions.len());
}

#[test]
fn the_matrix_names_the_module_and_both_classes() {
    let text =
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("authz_matrix.yaml"))
            .unwrap();
    assert!(text.contains("\"module\": \"revenue\""));
    assert!(text.contains("revenue:read") && text.contains("revenue:write"));
    assert!(text.contains("\"revenue\"") && text.contains("crm.pii"));
    assert!(!text.contains("\"module\": \"crm\""));
}

#[test]
fn the_matrix_has_class_less_catalog_rows() {
    let text =
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("authz_matrix.yaml"))
            .unwrap();
    // The price catalog resource carries no data class.
    assert!(text.matches("\"data_class\": null").count() >= 7);
}

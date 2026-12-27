//! Base ADR-0009 authorization of A/B tests entities (`org`, no data class), before the
//! service's reviewer, flag-writer and agent rules.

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
    assert!(report.rows >= 9, "{report:?}");
    assert_eq!(report.checks, report.rows * actions.len());
}

#[test]
fn the_matrix_names_the_ab_module_and_its_roles() {
    let text =
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("authz_matrix.yaml"))
            .unwrap();
    assert!(text.contains("\"module\": \"ab\""));
    assert!(!text.contains("\"module\": \"crm\""));
    for role in ["admin", "member", "guest"] {
        assert!(text.contains(&format!("\"role\": \"{role}\"")), "{role}");
    }
}

//! The authorization matrix of the base rule (plan task 6): role x visibility x ACL membership x
//! action, run through `wrapt_testkit::authz::run_matrix`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::Path;

use wrapt_files::owner::{BaseAction, base_decision};
use wrapt_testkit::authz::run_matrix;

#[test]
fn the_base_rule_matches_authz_matrix_yaml() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("authz_matrix.yaml");
    let report = run_matrix(&path, &["read", "upload", "delete"], |p, action, r| {
        let action = match action {
            "read" => BaseAction::Read,
            "upload" => BaseAction::Upload,
            "delete" => BaseAction::Delete,
            other => panic!("unknown action {other}"),
        };
        base_decision(p, action, r)
    })
    .unwrap();
    assert!(report.rows >= 10, "{report:?}");
}

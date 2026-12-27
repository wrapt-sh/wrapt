//! Runs `authz_matrix.yaml` through the testkit runner with `decide`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::Path;

use wrapt_authz::{Action, decide};
use wrapt_testkit::authz::run_matrix;

#[test]
fn the_matrix_holds_and_covers_every_action() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("authz_matrix.yaml");
    let actions: Vec<&str> = Action::ALL.iter().map(|a| a.as_str()).collect();
    let report = run_matrix(&path, &actions, |p, action, r| {
        decide(p, action.parse::<Action>().unwrap(), r)
    })
    .unwrap_or_else(|e| panic!("{e}"));
    assert!(report.rows >= 40, "{report:?}");
    assert_eq!(report.checks, report.rows * actions.len());
}

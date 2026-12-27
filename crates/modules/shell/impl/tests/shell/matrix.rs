//! Runs `authz_matrix.yaml` through the testkit runner with the platform rule (`decide`): the
//! shell's `read` and `comment` actions on its resources (ADR-0009, ADR-0010), and the `ask` action
//! of Home's Ask with `ask_decision` (ADR-0129): browser sessions of members and admins only.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::Path;

use wrapt_authz::{Action, decide};
use wrapt_shell::ask_decision;
use wrapt_testkit::authz::run_matrix;

/// The rows of the `ask` action: each expects only that action.
const ASK_ROWS: usize = 5;

#[test]
fn the_shell_matrix_holds_for_read_comment_and_ask() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("authz_matrix.yaml");
    let actions = ["read", "comment", "ask"];
    let report = run_matrix(&path, &actions, |p, action, r| match action {
        "ask" => ask_decision(p),
        _ => decide(p, action.parse::<Action>().unwrap(), r),
    })
    .unwrap_or_else(|e| panic!("{e}"));
    assert!(report.rows >= 15 + ASK_ROWS, "{report:?}");
    let decided = report.rows - ASK_ROWS;
    assert_eq!(report.checks, decided * 2 + ASK_ROWS);
}

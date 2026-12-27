//! The authorization matrix runner: each failure kind, and a passing run.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::Path;

use wrapt_authz::{Decision, Principal, Resource, decide};
use wrapt_testkit::authz::{
    Expect, MatrixError, MatrixProblem, MatrixReport, run_matrix, run_matrix_str,
};

const ACTIONS: &[&str] = &["read", "write"];

fn rule(p: &Principal, action: &str, r: &Resource<'_>) -> Decision {
    decide(p, action.parse().unwrap(), r)
}

fn row(name: &str, expect: &str) -> String {
    format!(
        "  - name: {name}\n    principal: {{ role: member, kind: session, data_classes: [], scopes: null, agent: false, in_acl: false, groups: 0 }}\n    resource: {{ module: tasks, visibility: org, data_class: null }}\n    expect: {{ {expect} }}\n"
    )
}

fn problems(r: Result<MatrixReport, MatrixError>) -> Vec<MatrixProblem> {
    match r.unwrap_err() {
        MatrixError::Failed(p) => p,
        other => panic!("not a Failed: {other}"),
    }
}

#[test]
fn a_matching_matrix_passes_and_counts() {
    let y = format!(
        "actions: [read, write]\nrows:\n{}{}",
        row("a", "read: allow, write: allow"),
        row("b", "read: allow")
    );
    let report = run_matrix_str(&y, ACTIONS, rule).unwrap();
    assert_eq!(report, MatrixReport { rows: 2, checks: 3 });
}

#[test]
fn every_mismatch_is_listed() {
    let y = format!(
        "actions: [read, write]\nrows:\n{}{}",
        row("first", "read: not_found, write: allow"),
        row("second", "read: allow, write: forbidden")
    );
    let p = problems(run_matrix_str(&y, ACTIONS, rule));
    assert_eq!(p.len(), 2);
    assert!(p.contains(&MatrixProblem::Mismatch {
        row: "first".into(),
        action: "read".into(),
        expected: Expect::NotFound,
        actual: Expect::Allow,
    }));
    assert!(p.contains(&MatrixProblem::Mismatch {
        row: "second".into(),
        action: "write".into(),
        expected: Expect::Forbidden,
        actual: Expect::Allow,
    }));
    let text = MatrixError::Failed(p).to_string();
    assert!(text.contains("row `first`, action `read`: expected not_found, got allow"));
    assert!(text.contains("2 authorization matrix problem(s)"));
}

#[test]
fn an_action_without_rows_fails() {
    let y = format!("actions: [read, write]\nrows:\n{}", row("a", "read: allow"));
    let p = problems(run_matrix_str(&y, ACTIONS, rule));
    assert_eq!(p, vec![MatrixProblem::ActionWithoutRows("write".into())]);
    // An action only the file's list names also needs rows (and is unknown to the caller).
    let y = format!(
        "actions: [read, write, share]\nrows:\n{}",
        row("a", "read: allow, write: allow")
    );
    let p = problems(run_matrix_str(&y, ACTIONS, rule));
    assert!(p.contains(&MatrixProblem::UnknownAction {
        row: "actions:".into(),
        action: "share".into()
    }));
    assert!(p.contains(&MatrixProblem::ActionWithoutRows("share".into())));
}

#[test]
fn an_unknown_action_in_a_row_fails() {
    let y = format!(
        "actions: [read, write]\nrows:\n{}",
        row("a", "read: allow, write: allow, share: allow")
    );
    let p = problems(run_matrix_str(&y, ACTIONS, rule));
    assert_eq!(
        p,
        vec![MatrixProblem::UnknownAction {
            row: "a".into(),
            action: "share".into()
        }]
    );
}

#[test]
fn unknown_fields_and_bad_values_fail_to_parse() {
    let base = row("a", "read: allow, write: allow");
    for y in [
        format!("actions: [read, write]\nextra: 1\nrows:\n{base}"),
        format!(
            "actions: [read, write]\nrows:\n{}",
            base.replace("groups: 0", "groups: 0, surprise: 1")
        ),
        format!(
            "actions: [read, write]\nrows:\n{}",
            base.replace("role: member", "role: owner")
        ),
        format!(
            "actions: [read, write]\nrows:\n{}",
            base.replace("read: allow", "read: maybe")
        ),
        "not: [valid".to_owned(),
    ] {
        assert!(
            matches!(
                run_matrix_str(&y, ACTIONS, rule),
                Err(MatrixError::Parse(_))
            ),
            "{y}"
        );
    }
}

#[test]
fn inconsistent_rows_are_reported() {
    let base = row("a", "read: allow, write: allow");
    let y = format!(
        "actions: [read, write]\nrows:\n{}",
        base.replace("agent: false", "agent: true")
    );
    let p = problems(run_matrix_str(&y, ACTIONS, rule));
    assert!(
        p.iter()
            .any(|p| matches!(p, MatrixProblem::InvalidRow { row, .. } if row == "a"))
    );
    let y = format!(
        "actions: [read, write]\nrows:\n{}",
        base.replace("visibility: org", "visibility: secret")
    );
    let p = problems(run_matrix_str(&y, ACTIONS, rule));
    assert!(
        p.iter()
            .any(|p| matches!(p, MatrixProblem::InvalidRow { .. }))
    );
}

#[test]
fn acl_membership_and_agents_are_built() {
    let y = "actions: [read, delete]
rows:
  - name: guest in the acl reads
    principal: { role: guest, kind: session, in_acl: true }
    resource: { module: tasks, visibility: restricted }
    expect: { read: allow, delete: forbidden }
  - name: guest out of the acl
    principal: { role: guest, kind: session }
    resource: { module: tasks, visibility: org }
    expect: { read: not_found, delete: not_found }
  - name: guest in a group acl
    principal: { role: guest, kind: session, groups: 2, acl_group: true }
    resource: { module: tasks, visibility: restricted }
    expect: { read: allow, delete: forbidden }
  - name: agent hits the ceiling
    principal: { role: admin, kind: agent, agent: true }
    resource: { module: tasks, visibility: org }
    expect: { read: allow, delete: forbidden }
";
    run_matrix_str(y, &["read", "delete"], rule).unwrap();
}

#[test]
fn a_missing_file_is_a_read_error() {
    let e = run_matrix(Path::new("/nonexistent/authz_matrix.yaml"), ACTIONS, rule).unwrap_err();
    assert!(matches!(e, MatrixError::Read { .. }));
}

fn agent_row(name: &str, limit: &str, expect: &str) -> String {
    format!(
        "  - name: {name}\n    principal: {{ role: member, kind: agent, scopes: [tasks:write], agent: true{limit} }}\n    resource: {{ module: tasks, visibility: org }}\n    expect: {{ {expect} }}\n"
    )
}

#[test]
fn the_limit_column_lists_or_excludes_the_resource() {
    let y = format!(
        "actions: [read, write]\nrows:\n{}{}{}",
        agent_row("none", "", "read: allow, write: allow"),
        agent_row("in", ", limit: in", "read: allow, write: allow"),
        agent_row("out", ", limit: out", "read: not_found, write: not_found"),
    );
    let report = run_matrix_str(&y, ACTIONS, rule).unwrap();
    assert_eq!(report.rows, 3);
}

#[test]
fn a_limit_needs_an_agent_and_a_known_value() {
    let base = row("a", "read: allow, write: allow");
    let y = format!(
        "actions: [read, write]\nrows:\n{}",
        base.replace("groups: 0", "groups: 0, limit: in")
    );
    let p = problems(run_matrix_str(&y, ACTIONS, rule));
    assert!(
        p.iter()
            .any(|p| matches!(p, MatrixProblem::InvalidRow { row, .. } if row == "a"))
    );
    let y = format!(
        "actions: [read, write]\nrows:\n{}",
        base.replace("groups: 0", "groups: 0, limit: some")
    );
    assert!(matches!(
        run_matrix_str(&y, ACTIONS, rule),
        Err(MatrixError::Parse(_))
    ));
}

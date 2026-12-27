//! The authorization matrix runner (ADR-0009, ADR-0010).
//!
//! A crate keeps an `authz_matrix.yaml`: rows of a fictional principal, a resource and the
//! expected outcome per action. [`run_matrix`] runs every expectation through the crate's rule
//! (for the platform, `wrapt_authz::decide`) and fails listing every mismatch, every action
//! without a row and every row naming an unknown action.
//!
//! ```yaml
//! actions: [read, comment, write, delete, share, admin]
//! rows:
//!   - name: member reads an org task
//!     principal: { role: member, kind: session, data_classes: [], scopes: null, agent: false,
//!                  in_acl: false, groups: 0 }
//!     resource: { module: tasks, visibility: org, data_class: null }
//!     expect: { read: allow, comment: allow, write: allow, delete: allow, share: allow, admin: forbidden }
//! ```
//!
//! `in_acl: true` puts the principal's user id in the resource's ACL; `acl_group: true` (default
//! false) puts the first of its `groups` there instead; otherwise the ACL holds an unrelated id.
//! `agent: true` needs `kind: agent` and the other way round.
//!
//! `limit: none | in | out` (default `none`) gives an agent a `resource_limit` over the row's
//! resource module: `in` lists the resource's own entity, `out` lists only another entity of the
//! same module (the resource is not reachable). `in` and `out` need `agent: true`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::Path;

use serde::Deserialize;
use uuid::Uuid;
use wrapt_authz::{
    AgentScope, DataClass, Decision, LimitedEntity, Principal, PrincipalKind, Resource,
    ResourceLimit, Role, Scope, Visibility,
};
use wrapt_core::id::{GrantId, UserId};

/// The user id of every matrix principal.
const MATRIX_USER: u128 = 0x0191_0000_0000_7000_8000_0000_0000_0a01;
const MATRIX_GROUP_BASE: u128 = 0x0191_0000_0000_7000_8000_0000_0000_0b00;
const OTHER_ID: u128 = 0x0191_0000_0000_7000_8000_0000_0000_0c01;
/// The id of every matrix resource.
const RESOURCE_ID: u128 = 0x0191_0000_0000_7000_8000_0000_0000_0d01;

/// What a row expects of one action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Expect {
    /// [`Decision::Allow`].
    Allow,
    /// [`Decision::NotFound`].
    NotFound,
    /// [`Decision::Forbidden`] for any reason.
    Forbidden,
}

impl Expect {
    const fn of(d: Decision) -> Self {
        match d {
            Decision::Allow => Self::Allow,
            Decision::NotFound => Self::NotFound,
            Decision::Forbidden(_) => Self::Forbidden,
        }
    }

    const fn as_str(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::NotFound => "not_found",
            Self::Forbidden => "forbidden",
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct MatrixFile {
    actions: Vec<String>,
    rows: Vec<RowSpec>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RowSpec {
    name: String,
    principal: PrincipalSpec,
    resource: ResourceSpec,
    expect: BTreeMap<String, Expect>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PrincipalSpec {
    role: Role,
    kind: PrincipalKind,
    #[serde(default)]
    data_classes: Vec<DataClass>,
    #[serde(default)]
    scopes: Option<Vec<Scope>>,
    #[serde(default)]
    agent: bool,
    #[serde(default)]
    in_acl: bool,
    #[serde(default)]
    acl_group: bool,
    #[serde(default)]
    groups: u8,
    #[serde(default)]
    limit: LimitSpec,
}

/// The `limit` column of a matrix row.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum LimitSpec {
    /// No resource limit.
    #[default]
    None,
    /// The row's resource is listed.
    In,
    /// Another entity of the row's module is listed.
    Out,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ResourceSpec {
    module: String,
    visibility: String,
    #[serde(default)]
    data_class: Option<DataClass>,
}

/// One thing wrong with a matrix.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MatrixProblem {
    /// The rule returned something else than the row expects.
    Mismatch {
        /// The row.
        row: String,
        /// The action.
        action: String,
        /// What the row expects.
        expected: Expect,
        /// What the rule returned.
        actual: Expect,
    },
    /// An action of `actions` (or of the file's list) has no row.
    ActionWithoutRows(String),
    /// An expectation, or the file's `actions:` list, names an action that is not in `actions`.
    UnknownAction {
        /// The row, or `actions:` for the file's list.
        row: String,
        /// The action.
        action: String,
    },
    /// A row cannot be built (bad visibility, inconsistent agent flag).
    InvalidRow {
        /// The row.
        row: String,
        /// Why.
        why: String,
    },
}

impl fmt::Display for MatrixProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Mismatch {
                row,
                action,
                expected,
                actual,
            } => write!(
                f,
                "row `{row}`, action `{action}`: expected {}, got {}",
                expected.as_str(),
                actual.as_str()
            ),
            Self::ActionWithoutRows(a) => write!(f, "action `{a}` has no row"),
            Self::UnknownAction { row, action } => {
                write!(f, "`{row}` names unknown action `{action}`")
            }
            Self::InvalidRow { row, why } => write!(f, "row `{row}` is invalid: {why}"),
        }
    }
}

/// A matrix that cannot be read or does not hold.
#[derive(Debug, thiserror::Error)]
pub enum MatrixError {
    /// The file could not be read.
    #[error("cannot read the matrix {path}: {source}")]
    Read {
        /// The path.
        path: String,
        /// The cause.
        source: std::io::Error,
    },
    /// The YAML is malformed or has unknown fields.
    #[error("invalid matrix: {0}")]
    Parse(String),
    /// The matrix does not hold; every problem is listed.
    #[error("{} authorization matrix problem(s):\n{}", .0.len(), list(.0))]
    Failed(Vec<MatrixProblem>),
}

fn list(problems: &[MatrixProblem]) -> String {
    problems
        .iter()
        .map(|p| format!("  - {p}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// What a passing run covered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MatrixReport {
    /// Rows run.
    pub rows: usize,
    /// Expectations checked.
    pub checks: usize,
}

/// Runs the matrix file at `path` through `rule`.
///
/// `actions` is every action the crate decides; each needs at least one row and no row may expect
/// another. `rule` gets the principal, the action name and the resource.
///
/// # Errors
/// [`MatrixError`]: unreadable or malformed file, or [`MatrixError::Failed`] listing every problem.
pub fn run_matrix(
    path: &Path,
    actions: &[&str],
    rule: impl Fn(&Principal, &str, &Resource<'_>) -> Decision,
) -> Result<MatrixReport, MatrixError> {
    let text = std::fs::read_to_string(path).map_err(|source| MatrixError::Read {
        path: path.display().to_string(),
        source,
    })?;
    run_matrix_str(&text, actions, rule)
}

/// [`run_matrix`] over the YAML text.
///
/// # Errors
/// As [`run_matrix`], except for reading.
pub fn run_matrix_str(
    yaml: &str,
    actions: &[&str],
    rule: impl Fn(&Principal, &str, &Resource<'_>) -> Decision,
) -> Result<MatrixReport, MatrixError> {
    let file: MatrixFile =
        serde_norway::from_str(yaml).map_err(|e| MatrixError::Parse(e.to_string()))?;
    let known: BTreeSet<&str> = actions.iter().copied().collect();
    let mut problems = Vec::new();
    let mut covered: BTreeSet<&str> = BTreeSet::new();
    let mut checks = 0;

    for a in &file.actions {
        if !known.contains(a.as_str()) {
            problems.push(MatrixProblem::UnknownAction {
                row: "actions:".to_owned(),
                action: a.clone(),
            });
        }
    }
    for row in &file.rows {
        let (principal, acl) = match build(row) {
            Ok(built) => built,
            Err(why) => {
                problems.push(MatrixProblem::InvalidRow {
                    row: row.name.clone(),
                    why,
                });
                continue;
            }
        };
        let resource = Resource {
            id: Uuid::from_u128(RESOURCE_ID),
            module: &row.resource.module,
            visibility: Visibility::parse(&row.resource.visibility).unwrap_or(Visibility::Org),
            acl_principals: &acl,
            data_class: row.resource.data_class,
        };
        for (action, expected) in &row.expect {
            if !known.contains(action.as_str()) {
                problems.push(MatrixProblem::UnknownAction {
                    row: row.name.clone(),
                    action: action.clone(),
                });
                continue;
            }
            covered.insert(action);
            checks += 1;
            let actual = Expect::of(rule(&principal, action, &resource));
            if actual != *expected {
                problems.push(MatrixProblem::Mismatch {
                    row: row.name.clone(),
                    action: action.clone(),
                    expected: *expected,
                    actual,
                });
            }
        }
    }
    let wanted: BTreeSet<&str> = known
        .iter()
        .copied()
        .chain(file.actions.iter().map(String::as_str))
        .collect();
    for a in wanted {
        if !covered.contains(a) {
            problems.push(MatrixProblem::ActionWithoutRows(a.to_owned()));
        }
    }
    if problems.is_empty() {
        Ok(MatrixReport {
            rows: file.rows.len(),
            checks,
        })
    } else {
        Err(MatrixError::Failed(problems))
    }
}

/// The fictional principal of a row and the ACL of its resource.
fn build(row: &RowSpec) -> Result<(Principal, Vec<Uuid>), String> {
    let spec = &row.principal;
    if Visibility::parse(&row.resource.visibility).is_none() {
        return Err(format!(
            "visibility `{}` is not org or restricted",
            row.resource.visibility
        ));
    }
    if spec.agent != (spec.kind == PrincipalKind::Agent) {
        return Err("`agent: true` needs `kind: agent` and the other way round".to_owned());
    }
    if spec.limit != LimitSpec::None && !spec.agent {
        return Err("`limit: in|out` needs `agent: true`".to_owned());
    }
    if spec.acl_group && spec.groups == 0 {
        return Err("`acl_group` needs `groups` of at least 1".to_owned());
    }
    let user = UserId::from_uuid(Uuid::from_u128(MATRIX_USER));
    let groups: Vec<Uuid> = (0..u128::from(spec.groups))
        .map(|i| Uuid::from_u128(MATRIX_GROUP_BASE + i))
        .collect();
    let mut p = Principal::new(user, spec.role, spec.kind)
        .with_groups(groups.clone())
        .with_data_classes(spec.data_classes.iter().copied().collect());
    if let Some(scopes) = &spec.scopes {
        p = p.with_scopes(scopes.iter().copied().collect());
    }
    if spec.agent {
        let subject = "TH-1".parse().map_err(|_| "internal ref".to_owned())?;
        let mut scope = AgentScope::new(
            GrantId::from_uuid(Uuid::from_u128(MATRIX_USER + 1)),
            subject,
            "2026-10-24T10:00:00Z"
                .parse()
                .map_err(|_| "internal time".to_owned())?,
        );
        let listed = |id: u128, reference: &str| -> Result<LimitedEntity, String> {
            Ok(LimitedEntity {
                module: row.resource.module.clone(),
                id: Uuid::from_u128(id),
                reference: reference.parse().map_err(|_| "internal ref".to_owned())?,
            })
        };
        match spec.limit {
            LimitSpec::None => {}
            LimitSpec::In => {
                scope = scope.with_resource_limit(ResourceLimit::new([
                    listed(RESOURCE_ID, "T-1")?,
                    listed(OTHER_ID, "T-2")?,
                ]));
            }
            LimitSpec::Out => {
                scope = scope.with_resource_limit(ResourceLimit::new([listed(OTHER_ID, "T-2")?]));
            }
        }
        p = p.with_agent(scope);
    }
    let mut acl = vec![Uuid::from_u128(OTHER_ID)];
    if spec.in_acl {
        acl.push(user.as_uuid());
    }
    if spec.acl_group {
        acl.extend(groups.first().copied());
    }
    Ok((p, acl))
}

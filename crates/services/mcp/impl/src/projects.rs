//! Projects at the gateway (ADR-0112 "Agents and tokens", PJ1b plan decisions 7 and 14b): the
//! project a bound grant works in is filled into every tool that declares a `project` argument,
//! another value is refused, and a tool of a module switched off in that project is not listed.

use async_trait::async_trait;
use serde_json::{Map, Value};
use uuid::Uuid;
use wrapt_core::principal::Principal;
use wrapt_core::{Ctx, ErrorCode};
use wrapt_mcp_api::ToolError;

use crate::call::Failure;
use crate::registry::RegisteredTool;

/// One project the caller reaches, as `wrapt.whoami` shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectBrief {
    /// The project id.
    pub id: Uuid,
    /// The slug.
    pub slug: String,
    /// The display name.
    pub name: String,
    /// The caller's role in it: `admin` or `member`.
    pub role: String,
}

/// What the gateway asks the projects registry. The composition root implements it over the
/// registry (agents are refused by the registry's own service, so it reads as the person the
/// caller acts for).
#[async_trait]
pub trait ProjectsInfo: Send + Sync {
    /// The projects the caller reaches, with its role in each.
    ///
    /// # Errors
    /// `unavailable` when the registry cannot answer.
    async fn briefs(&self, cx: &Ctx) -> Result<Vec<ProjectBrief>, ToolError>;

    /// The id of the project a slug (or old slug) names, `None` when there is none.
    async fn id_of(&self, key: &str) -> Option<Uuid>;
}

fn mismatch(bound: Uuid) -> Failure {
    Failure {
        error: ToolError::new(ErrorCode::Forbidden, "project.mismatch").with_hint(format!(
            "this grant works in project {bound} only; omit `project` or name that project"
        )),
        fields: Vec::new(),
    }
}

/// Whether the tool's input schema has a `project` property.
fn declares_project(input: &Map<String, Value>) -> bool {
    input
        .get("properties")
        .and_then(Value::as_object)
        .is_some_and(|p| p.contains_key("project"))
}

/// The arguments of a call by an agent bound to a project, for a tool whose input schema declares
/// `project`:
/// absent (or null, or blank) becomes the grant's project, the same project passes (by id or by
/// slug), any other value is `project.mismatch`. Everything else, personal access tokens and
/// unbound agents included, passes unchanged.
///
/// # Errors
/// [`Failure`] `forbidden` / `project.mismatch`.
pub(crate) async fn bind_project(
    input: &Map<String, Value>,
    principal: &Principal,
    mut args: Value,
    info: Option<&dyn ProjectsInfo>,
) -> Result<Value, Failure> {
    let Some(bound) = principal.agent.as_ref().and_then(|a| a.project) else {
        return Ok(args);
    };
    if !declares_project(input) {
        return Ok(args);
    }
    let Some(object) = args.as_object_mut() else {
        return Ok(args);
    };
    match object.get("project") {
        None | Some(Value::Null) => {}
        Some(Value::String(given)) if given.trim().is_empty() => {}
        Some(Value::String(given)) => {
            let given = given.trim().to_owned();
            let same = match Uuid::parse_str(&given) {
                Ok(id) => id == bound,
                Err(_) => match info {
                    Some(info) => info.id_of(&given).await == Some(bound),
                    None => false,
                },
            };
            return if same { Ok(args) } else { Err(mismatch(bound)) };
        }
        // a value of another type is the schema's to refuse
        Some(_) => return Ok(args),
    }
    object.insert("project".to_owned(), Value::String(bound.to_string()));
    Ok(args)
}

/// Whether the tool's module is switched off in the grant's project, so the agent does not see
/// the tool (ADR-0112 "Disabled modules"). Only a bound grant is judged; a personal access token
/// sees what its scopes reach.
pub(crate) fn module_is_off(tool: &RegisteredTool, principal: &Principal) -> bool {
    let Some(project) = principal.agent.as_ref().and_then(|a| a.project) else {
        return false;
    };
    if principal.modules_off.is_empty() {
        return false;
    }
    let module = tool.spec().toolset.module();
    let scoped = tool.module_scopes();
    principal.modules_off.iter().any(|off| {
        off.project == project
            && (module == Some(off.module.as_str())
                || scoped.iter().any(|(m, _)| m.as_str() == off.module))
    })
}

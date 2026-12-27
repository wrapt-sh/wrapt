//! The run's worker-held grant (AG7 D3): issued by `prepare` for the `workflow` and `agent`
//! classes, revoked by every way the run ends.

use std::collections::BTreeSet;

use serde_json::{Value, json};
use wrapt_authz::effective_classes;
use wrapt_core::Ctx;
use wrapt_core::id::{GrantId, UserId};
use wrapt_core::principal::Principal;
use wrapt_core::principal::{DataClass, Scope};
use wrapt_core::refs::Ref;
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;
use wrapt_identity::{Binding, IdentityError, NewAgentGrant};
use wrapt_loops_api::{LoopDefinition, RunMode};

use super::access;
use super::error::RunError;
use crate::LoopsDeps;
use crate::definition::COMPANY_MODULES;

/// How long a grant outlives the run's deadline (ADR-0009's table).
const GRACE_SECS: i64 = 10 * 60;

/// The scopes a run's grant carries (D9): read on every company module, write on each written
/// module, and `internet` when declared. What the run can actually read is the owner's
/// permission, intersected with these scopes.
pub(crate) fn scopes(def: &LoopDefinition) -> Vec<Scope> {
    let writes = access::written_modules(def);
    let mut wanted: BTreeSet<String> = COMPANY_MODULES
        .iter()
        .filter(|m| !writes.contains(**m))
        .map(|m| format!("{m}:read"))
        .collect();
    // A write scope implies read.
    for m in &writes {
        wanted.insert(format!("{m}:write"));
    }
    // A write held back by a `review` policy becomes a proposal, and a proposal is submitted
    // under the agent's own scopes: the real Tasks and Notes write tools fail `forbidden`
    // without `review:write` (found when AG6d met MCP2). The scope opens no review tool, since
    // the `review` toolset is never granted.
    if !writes.is_empty() {
        wanted.insert("review:write".to_owned());
    }
    // A plugin write is filed as a proposal in the plugins module (PL8-4 D4); the scope parses
    // once the module is registered (idempotent, the app registers it at start).
    if writes.contains(wrapt_plugins_api::MODULE) {
        let _ = wrapt_core::principal::register_plugin_module(wrapt_plugins_api::MODULE);
    }
    if def.reads.internet.search || def.reads.internet.fetch {
        wanted.insert("internet:read".to_owned());
    }
    wanted.iter().filter_map(|s| s.parse().ok()).collect()
}

/// The data classes a run holds (D9): its owner's, without `secrets`, and none when the loop
/// declares `internet.search` or `internet.fetch` (a run that can reach the open web never holds
/// restricted data).
pub(crate) fn run_classes(owner: &Principal, def: &LoopDefinition) -> Vec<DataClass> {
    if def.reads.internet.search || def.reads.internet.fetch {
        return Vec::new();
    }
    let held = effective_classes(owner);
    DataClass::ALL
        .iter()
        .copied()
        .filter(|c| held.contains(*c) && *c != DataClass::Secrets)
        .collect()
}

/// The toolset the gateway lists write tool `tool` (`<module>.<verb>`) in: the module's
/// `<module>-write`, except the Campaigns partner-pipeline tools, which live in
/// `campaigns-partners`.
fn write_toolset(tool: &str) -> String {
    match tool {
        "campaigns.link_lead"
        | "campaigns.unlink_lead"
        | "campaigns.upsert_partner"
        | "campaigns.log_feedback"
        | "campaigns.propose_access"
        | "campaigns.import_attendees" => "campaigns-partners".to_owned(),
        _ => format!("{}-write", tool.split_once('.').map_or(tool, |(m, _)| m)),
    }
}

/// The toolsets of the frozen tool list: the `toolset:<id>` entries, the `<m>-write` toolset of
/// each write tool, `internet` when a tool of it is allowed and `loops-write` (`report_run`).
pub(crate) fn toolsets(allowed_tools: &[String]) -> Vec<String> {
    let mut out: BTreeSet<String> = BTreeSet::new();
    for entry in allowed_tools {
        if let Some(id) = entry.strip_prefix("toolset:") {
            out.insert(id.to_owned());
        } else if let Some(tool) = entry.strip_prefix("tool:")
            && let Some((module, _)) = tool.split_once('.')
        {
            // A plugin tool's toolset comes from the definition (`toolsets_of`).
            if !wrapt_core::principal::MODULES.contains(&module) {
                continue;
            }
            if module == "internet" {
                out.insert("internet".to_owned());
            } else if module != "loops" {
                out.insert(write_toolset(tool));
                // A run that drafts mail reads its own drafts (`outreach.drafts`, in the read
                // toolset; the write scope implies `outreach:read`).
                if module == "outreach" {
                    out.insert("outreach".to_owned());
                }
            }
        }
    }
    out.insert("loops-write".to_owned());
    out.into_iter()
        .filter(|t| wrapt_core::agent::is_known_toolset(t))
        .collect()
}

/// The toolsets of a run's grant: [`toolsets`] plus `<plugin>.read` for each plugin read tool and
/// `<plugin>.write` for each plugin write tool the definition names (PL8-4 D4). Plugin toolsets
/// are registered here, so the grant lists them even before the gateway built its catalog in
/// this process. The frozen list still admits only the named tools.
pub(crate) fn toolsets_of(def: &LoopDefinition, allowed_tools: &[String]) -> Vec<String> {
    let mut out: BTreeSet<String> = toolsets(allowed_tools).into_iter().collect();
    for (kind, name) in crate::definition::plugin_refs(def) {
        let Some((plugin, _)) = name.split_once('.') else {
            continue;
        };
        let id = format!(
            "{plugin}.{}",
            if kind == crate::definition::PluginRefKind::Read {
                "read"
            } else {
                "write"
            }
        );
        if wrapt_core::agent::register_plugin_toolset(&id).is_ok() {
            out.insert(id);
        }
    }
    out.into_iter().collect()
}

/// The policies document of the grant: the version's, or `record_only` for a test run (a second
/// line of defence, D6).
pub(crate) fn policies(mode: RunMode, version_policies: &Value) -> Value {
    match mode {
        RunMode::Test => json!({"*": {"mode": "record_only"}}),
        RunMode::Normal => version_policies.clone(),
    }
}

/// What `prepare` puts in a run's grant, for tests that go through the real gateway: the scopes
/// (as strings), the toolsets and the policies document.
#[doc(hidden)]
#[must_use]
pub fn grant_parts(
    def: &LoopDefinition,
    allowed_tools: &[String],
    mode: RunMode,
    version_policies: &Value,
) -> (Vec<String>, Vec<String>, Value) {
    (
        scopes(def).iter().map(ToString::to_string).collect(),
        toolsets_of(def, allowed_tools),
        policies(mode, version_policies),
    )
}

/// What a grant for a run holds.
pub(crate) struct GrantRequest<'a> {
    pub(crate) owner: UserId,
    pub(crate) owner_principal: &'a Principal,
    pub(crate) run_ref: &'a str,
    pub(crate) definition: &'a LoopDefinition,
    pub(crate) allowed_tools: &'a [String],
    pub(crate) version_policies: &'a Value,
    pub(crate) mode: RunMode,
    pub(crate) deadline: Timestamp,
    /// The loop's platform project: the grant reads that project's data and no other (ADR-0112
    /// "Agents and tokens"); `None` only for a loop the backfill has not reached.
    pub(crate) project_id: Option<uuid::Uuid>,
}

/// Issues the grant in an identity transaction of its own (the step's transaction belongs to
/// Loops). The grant is recorded on the run by the caller; one that never gets recorded is
/// unusable (no token) and expires.
pub(crate) async fn issue(
    deps: &LoopsDeps,
    cx: &Ctx,
    req: GrantRequest<'_>,
) -> Result<GrantId, RunError> {
    let data_classes = run_classes(req.owner_principal, req.definition);
    let subject: Ref = req.run_ref.parse().map_err(RunError::store)?;
    let expires_at = Timestamp::from_jiff(
        req.deadline
            .as_jiff()
            .checked_add(jiff::SignedDuration::from_secs(GRACE_SECS))
            .map_err(RunError::store)?,
    );
    let new = NewAgentGrant {
        tools: None,
        on_behalf_of: req.owner,
        subject,
        scopes: scopes(req.definition),
        data_classes,
        resource_limit: None,
        toolsets: toolsets_of(req.definition, req.allowed_tools),
        policies: policies(req.mode, req.version_policies),
        binding: Binding::Worker,
        sandbox_id: None,
        expires_at,
        project_id: req.project_id,
    };
    let mut tx = Tx::begin(&deps.db, wrapt_identity::SCHEMA, cx)
        .await
        .map_err(RunError::store)?;
    match deps.identity.agent_grants().issue(&mut tx, cx, new).await {
        Ok(grant) => {
            tx.commit().await.map_err(RunError::store)?;
            Ok(grant.id)
        }
        Err(error) => {
            let _ = tx.rollback().await;
            Err(match error {
                IdentityError::Forbidden(_) | IdentityError::NotFound => {
                    RunError::PermissionRevoked("the owner cannot hold an agent grant".to_owned())
                }
                IdentityError::Conflict(_) => {
                    RunError::PermissionRevoked("agent access is frozen".to_owned())
                }
                IdentityError::Invalid(_) => {
                    RunError::InvalidDefinition("the declared access cannot be granted".to_owned())
                }
                other => RunError::store(other),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toolsets_follow_the_frozen_tool_list() {
        let tools: Vec<String> = [
            "toolset:core",
            "toolset:tasks",
            "tool:notes.create",
            "tool:internet.search",
            "tool:loops.report_run",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        assert_eq!(
            toolsets(&tools),
            ["core", "internet", "loops-write", "notes-write", "tasks"]
        );
    }

    #[test]
    fn a_loop_that_writes_may_submit_proposals() {
        let def = LoopDefinition {
            writes: vec!["notes.create".to_owned()],
            ..LoopDefinition::default()
        };
        let got: Vec<String> = scopes(&def).iter().map(ToString::to_string).collect();
        assert!(got.contains(&"notes:write".to_owned()));
        assert!(got.contains(&"review:write".to_owned()));
        assert!(!got.contains(&"notes:read".to_owned()));
        let reader = LoopDefinition::default();
        assert!(
            !scopes(&reader)
                .iter()
                .any(|s| s.to_string() == "review:write")
        );
    }

    #[test]
    fn campaigns_writes_use_their_own_toolsets_and_the_downstream_tasks_write() {
        let tools: Vec<String> = [
            "toolset:campaigns",
            "tool:campaigns.add_task",
            "tool:campaigns.link_lead",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        // The lead tools live in `campaigns-partners`, the rest of the writes in `campaigns-write`.
        assert_eq!(
            toolsets(&tools),
            [
                "campaigns",
                "campaigns-partners",
                "campaigns-write",
                "loops-write"
            ]
        );
        let def = LoopDefinition {
            writes: vec![
                "campaigns.add_task".to_owned(),
                "campaigns.link_lead".to_owned(),
            ],
            ..LoopDefinition::default()
        };
        // `add_task` makes the task through Tasks as the run, so the run holds `tasks:write`.
        let got: Vec<String> = scopes(&def).iter().map(ToString::to_string).collect();
        assert!(got.contains(&"campaigns:write".to_owned()), "{got:?}");
        assert!(got.contains(&"tasks:write".to_owned()), "{got:?}");
        assert!(!got.contains(&"tasks:read".to_owned()), "{got:?}");
    }

    #[test]
    fn outreach_draft_resolves_to_the_outreach_write_toolset_and_is_never_direct() {
        let tools = vec!["tool:outreach.draft".to_owned()];
        assert_eq!(
            toolsets(&tools),
            ["loops-write", "outreach", "outreach-write"]
        );
        let def = LoopDefinition {
            writes: vec!["outreach.draft".to_owned()],
            output: wrapt_loops_api::OutputDecl {
                policy: wrapt_loops_api::OutputPolicyMode::Direct,
                ..Default::default()
            },
            ..LoopDefinition::default()
        };
        let got: Vec<String> = scopes(&def).iter().map(ToString::to_string).collect();
        assert!(got.contains(&"outreach:write".to_owned()), "{got:?}");
        let policies = crate::definition::frozen_policies(&def);
        assert_eq!(policies["outreach:write"], json!({"mode": "review"}));
    }

    #[test]
    fn the_partner_tools_live_in_campaigns_partners_and_write_downstream() {
        let tools: Vec<String> = [
            "tool:campaigns.upsert_partner",
            "tool:campaigns.log_feedback",
            "tool:campaigns.propose_access",
            "tool:campaigns.import_attendees",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        assert_eq!(toolsets(&tools), ["campaigns-partners", "loops-write"]);
        let def = LoopDefinition {
            writes: vec![
                "campaigns.upsert_partner".to_owned(),
                "campaigns.log_feedback".to_owned(),
            ],
            ..LoopDefinition::default()
        };
        // `new_person` creates in the CRM and routing writes Tasks or Notes, as the run.
        let got: Vec<String> = scopes(&def).iter().map(ToString::to_string).collect();
        for scope in ["campaigns:write", "crm:write", "tasks:write", "notes:write"] {
            assert!(got.contains(&scope.to_owned()), "{scope} in {got:?}");
        }
    }

    #[test]
    fn test_runs_record_only() {
        let policies = policies(RunMode::Test, &json!({"notes:write": {"mode": "direct"}}));
        assert_eq!(policies, json!({"*": {"mode": "record_only"}}));
    }

    fn with_plugins() -> (LoopDefinition, Vec<String>) {
        let def = LoopDefinition {
            class: Some(wrapt_loops_api::LoopClass::Agent),
            reads: wrapt_loops_api::ReadsDecl {
                plugin_tools: vec!["acme-sync.lookup".to_owned()],
                ..Default::default()
            },
            writes: vec!["acme-sync.push".to_owned()],
            output: wrapt_loops_api::OutputDecl {
                policy: wrapt_loops_api::OutputPolicyMode::Direct,
                ..Default::default()
            },
            ..LoopDefinition::default()
        };
        let allowed = crate::definition::allowed_tools(&def);
        (def, allowed)
    }

    #[test]
    fn plugin_tools_are_frozen_by_name() {
        let (_, allowed) = with_plugins();
        assert!(allowed.contains(&"tool:acme-sync.lookup".to_owned()));
        assert!(allowed.contains(&"tool:acme-sync.push".to_owned()));
    }

    #[test]
    fn plugin_tools_add_their_plugin_toolsets_and_nothing_else() {
        let (def, allowed) = with_plugins();
        let got = toolsets_of(&def, &allowed);
        assert!(got.contains(&"acme-sync.read".to_owned()), "{got:?}");
        assert!(got.contains(&"acme-sync.write".to_owned()), "{got:?}");
        assert!(!got.iter().any(|t| t == "acme-sync-write"), "{got:?}");
        // The plain list never invents a toolset from a plugin name.
        assert!(!toolsets(&allowed).iter().any(|t| t.starts_with("acme")));
        // A definition without plugin tools has the plain list.
        let plain = LoopDefinition::default();
        let plain_allowed = crate::definition::allowed_tools(&plain);
        assert_eq!(
            toolsets_of(&plain, &plain_allowed),
            toolsets(&plain_allowed)
        );
    }

    #[test]
    fn a_plugin_write_asks_for_plugins_and_review_scopes_and_is_always_held_for_review() {
        let (def, _) = with_plugins();
        let got: Vec<String> = scopes(&def).iter().map(ToString::to_string).collect();
        assert!(got.contains(&"plugins:write".to_owned()), "{got:?}");
        assert!(got.contains(&"review:write".to_owned()), "{got:?}");
        // The read tool adds no write scope of its own.
        assert!(!got.contains(&"acme-sync:write".to_owned()), "{got:?}");
        let version = crate::definition::frozen_policies(&def);
        assert_eq!(version["plugins:write"], json!({"mode": "review"}));
        assert_eq!(
            policies(RunMode::Normal, &version)["plugins:write"]["mode"],
            "review"
        );
        assert_eq!(
            policies(RunMode::Test, &version),
            json!({"*": {"mode": "record_only"}})
        );
    }
}

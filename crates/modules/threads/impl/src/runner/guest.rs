//! The guest capabilities a runner's new threads can use (threads-composer E6).
//!
//! A guest (threadd in the thread image) announces its capabilities in its `hello`; the control
//! plane reports them with the machine state, and the core keeps them in `threads.sandbox.machine`.
//! Nothing announces them for a runner as a whole, so a runner's capabilities are what its guests
//! announced most recently: the newest machine record of a sandbox on that runner that carries a
//! capabilities list. The control plane reports a machine with no list after claim and attach,
//! before its guest announced anything; such a record says nothing about the runner.
//!
//! - A **host** runner is the server's own code (ADR-0117 section 4): it has every capability this
//!   server knows.
//! - A runner **no guest has announced capabilities on yet** is assumed to boot the current image,
//!   so it has every capability too. A current control plane always adds its own marker to the
//!   list at bring-up, so only an old one leaves a ready machine with no list. The start-time
//!   guard in `sandbox/state.rs` still fails a thread whose machine turns out not to announce a
//!   capability the thread needs, so an old image is never silently given a feature it ignores.
//!
//! The same answer feeds `RunnerOption.guest_capabilities` (the composer disables an option a
//! runner lacks) and the create path's up-front refusal.

use std::collections::BTreeMap;

use serde_json::Value;
use sqlx::Row;
use wrapt_db::Tx;
use wrapt_threads_api::internal::{
    CAPABILITY_ATTACHMENTS_V1, CAPABILITY_CONTEXT_V1, CAPABILITY_EFFORT_DEFAULT_V1,
    CAPABILITY_HARNESS_V1, CAPABILITY_MODEL_CONTROLS_V1, CAPABILITY_OPENCODE_CONSOLE_V1,
    CAPABILITY_OPENCODE_V1, CAPABILITY_PLAN_MODE_V1, CAPABILITY_REFRESH_CREDENTIALS_V1,
    CAPABILITY_RELAY_OPENCODE_V1, CAPABILITY_SKILLS_V1, CAPABILITY_START_FROM_V1,
};

use super::repo;
use crate::service::Failure;

/// Every guest capability this server knows, in a stable order.
pub(crate) const KNOWN: &[&str] = &[
    CAPABILITY_SKILLS_V1,
    CAPABILITY_HARNESS_V1,
    CAPABILITY_REFRESH_CREDENTIALS_V1,
    CAPABILITY_START_FROM_V1,
    CAPABILITY_MODEL_CONTROLS_V1,
    CAPABILITY_PLAN_MODE_V1,
    CAPABILITY_ATTACHMENTS_V1,
    CAPABILITY_CONTEXT_V1,
    CAPABILITY_OPENCODE_V1,
    CAPABILITY_RELAY_OPENCODE_V1,
    CAPABILITY_OPENCODE_CONSOLE_V1,
    CAPABILITY_EFFORT_DEFAULT_V1,
];

fn known() -> Vec<String> {
    KNOWN.iter().map(|c| (*c).to_owned()).collect()
}

/// The capabilities of one stored machine record: its `capabilities` list.
fn of_machine(machine: &Value) -> Vec<String> {
    machine
        .get("capabilities")
        .and_then(Value::as_array)
        .map(|caps| {
            caps.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// What each runner's guests announced most recently, by runner name. A runner with no machine
/// record that carries a capabilities list is absent.
pub(crate) async fn last_reported(tx: &mut Tx) -> Result<BTreeMap<String, Vec<String>>, Failure> {
    let rows = sqlx::query(
        "SELECT DISTINCT ON (runner) runner, machine FROM threads.sandbox
         WHERE machine ? 'capabilities'
         ORDER BY runner, last_report_at DESC NULLS LAST, updated_at DESC",
    )
    .fetch_all(&mut **tx)
    .await?;
    let mut out = BTreeMap::new();
    for r in rows {
        let runner: String = r.try_get("runner")?;
        let machine: Value = r.try_get("machine")?;
        out.insert(runner, of_machine(&machine));
    }
    Ok(out)
}

/// The capabilities a new thread on a runner of `kind` can use, given what its guests last
/// reported (`None`: never).
pub(crate) fn effective(kind: &str, reported: Option<&Vec<String>>) -> Vec<String> {
    match reported {
        _ if kind == "host" => known(),
        Some(caps) => caps.clone(),
        None => known(),
    }
}

/// Whether a new thread on the runner `name` can use `capability`. An unknown profile name
/// answers as a runner nothing reported on.
pub(crate) async fn supports(tx: &mut Tx, name: &str, capability: &str) -> Result<bool, Failure> {
    let kind = repo::get(tx, name, false)
        .await?
        .map(|p| p.kind)
        .unwrap_or_default();
    if kind == "host" {
        return Ok(true);
    }
    let machine: Option<Value> = sqlx::query_scalar(
        "SELECT machine FROM threads.sandbox
         WHERE runner = $1 AND machine ? 'capabilities'
         ORDER BY last_report_at DESC NULLS LAST, updated_at DESC LIMIT 1",
    )
    .bind(name)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(effective(&kind, machine.map(|m| of_machine(&m)).as_ref())
        .iter()
        .any(|c| c == capability))
}

/// Whether the thread's agent has a console on its machine (OS5c-2 D8): Claude Code and Codex
/// always, OpenCode where the guest announced it. Before the thread's own machine announced
/// anything, its runner's newest guest answers, as for a new thread.
pub(crate) async fn agent_console(
    tx: &mut Tx,
    thread: uuid::Uuid,
    agent: wrapt_threads_api::ThreadAgent,
) -> Result<bool, Failure> {
    if agent != wrapt_threads_api::ThreadAgent::Opencode {
        return Ok(true);
    }
    let Some(r) = sqlx::query("SELECT runner, machine FROM threads.sandbox WHERE thread_id = $1")
        .bind(thread)
        .fetch_optional(&mut **tx)
        .await?
    else {
        return Ok(false);
    };
    let machine: Option<Value> = r.try_get("machine")?;
    if let Some(machine) = machine.filter(|m| m.get("capabilities").is_some()) {
        return Ok(of_machine(&machine)
            .iter()
            .any(|c| c == CAPABILITY_OPENCODE_CONSOLE_V1));
    }
    let runner: String = r.try_get("runner")?;
    supports(tx, &runner, CAPABILITY_OPENCODE_CONSOLE_V1).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_host_runner_has_every_known_capability_whatever_was_reported() {
        assert_eq!(effective("host", Some(&Vec::new())), known());
    }

    #[test]
    fn a_runner_nothing_reported_on_has_every_known_capability() {
        assert_eq!(effective("docker", None), known());
    }

    #[test]
    fn a_reported_runner_has_exactly_what_its_guest_announced() {
        let caps = vec![CAPABILITY_SKILLS_V1.to_owned()];
        assert_eq!(effective("docker", Some(&caps)), caps);
        assert!(of_machine(&serde_json::json!({"cpus": 2})).is_empty());
        assert_eq!(
            of_machine(&serde_json::json!({"capabilities": ["start_from_v1", 3]})),
            vec!["start_from_v1".to_owned()]
        );
    }
}

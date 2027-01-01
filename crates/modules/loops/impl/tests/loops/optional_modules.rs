//! Tasks and Notes are optional neighbours of Loops (PL7-0, ADR-0115): a module that is not
//! enabled turns its writes into typed permanent failures, makes the weekly digest skip Tasks,
//! and makes the templates that need it unavailable and unpublishable.

use serde_json::json;
use wrapt_loops_api::{LoopDefinition, LoopsError};

use super::support::fixture_body::{Act, Op};
use super::support::runs::{col, digest, outputs, published, run_and_drain, run_now, status};
use super::support::{Fx, TRIAGE, member, real_digest_def};

const SPACE: &str = "019a0000-0000-7000-8000-0000000000a1";

async fn template_info(f: &Fx, id: &str) -> wrapt_loops_api::TemplateInfo {
    f.service
        .templates(&f.cx(member(1)))
        .await
        .unwrap()
        .into_iter()
        .find(|t| t.id == id)
        .unwrap()
}

fn change(key: &str, kind: &str) -> serde_json::Value {
    let now = "2026-10-20T11:00:00Z";
    match kind {
        "task" => json!({
            "key": key, "title": "x", "status": "in_progress", "status_category": "started",
            "visibility": "org", "data_class": null, "assignee_id": null,
            "created_at": now, "updated_at": now, "completed_at": null,
        }),
        _ => json!({
            "key": key, "title": "x", "space_id": SPACE, "visibility": "org", "data_class": null,
            "created_at": now, "updated_at": now,
        }),
    }
}

#[tokio::test]
async fn a_task_write_with_tasks_off_fails_the_run_tasks_unavailable_without_retry() {
    let f = Fx::new().await;
    let key = digest(&f).await;
    f.script.then([Act::Writes(vec![Op::task("a")])]);
    let run = run_now(&f, &key).await;
    f.probe.set("tasks", false);
    f.drain().await;
    let n = run.number;
    assert_eq!(status(&f, &key, n).await, "failed");
    assert_eq!(col(&f, &key, n, "error_class").await, "executor_error");
    let message = col(&f, &key, n, "error_message").await;
    assert!(
        message.as_str().unwrap().starts_with("tasks_unavailable"),
        "{message}"
    );
    assert!(message.as_str().unwrap().contains("Tasks is not enabled."));
    assert_eq!(f.tasks.call_count(), 0);
    assert_eq!(f.script.call_count(), 1, "no retry");
    let _ = outputs(&f, &key, n).await;
}

#[tokio::test]
async fn a_digest_with_notes_off_fails_notes_unavailable_without_retry() {
    let f = Fx::new().await;
    let key = published(&f, real_digest_def(SPACE)).await;
    f.tasks
        .script_change(serde_json::from_value(change("T-1", "task")).unwrap(), None);
    // The run is accepted while Notes is on and Notes is disabled before it executes.
    let run = run_now(&f, &key).await;
    f.probe.set("notes", false);
    f.drain().await;
    let n = run.number;
    assert_eq!(status(&f, &key, n).await, "failed");
    assert_eq!(col(&f, &key, n, "error_class").await, "executor_error");
    let message = col(&f, &key, n, "error_message").await;
    assert_eq!(f.script.call_count(), 0);
    assert!(
        message.as_str().unwrap().starts_with("notes_unavailable"),
        "{message}"
    );
    assert_eq!(f.notes.call_count(), 0);
}

#[tokio::test]
async fn a_digest_with_tasks_off_completes_with_the_tasks_sections_omitted() {
    let f = Fx::new().await;
    let key = published(&f, real_digest_def(SPACE)).await;
    f.tasks
        .script_change(serde_json::from_value(change("T-1", "task")).unwrap(), None);
    f.notes
        .script_change(serde_json::from_value(change("N-1", "note")).unwrap(), None);
    f.probe.set("tasks", false);
    let n = run_and_drain(&f, &key).await;
    assert_eq!(status(&f, &key, n).await, "succeeded");
    assert_eq!(f.tasks.call_count(), 0, "Tasks was never called");
    let (input, _) = f.notes.calls.lock().unwrap()[0].clone();
    let md = input.markdown.unwrap();
    assert!(md.contains("## New notes (1)"), "{md}");
    for gone in ["Tasks done", "Tasks in progress", "New tasks", "T-1"] {
        assert!(!md.contains(gone), "{gone} in\n{md}");
    }
    assert!(md.contains("Notes"), "{md}");
}

#[tokio::test]
async fn a_digest_with_tasks_off_and_no_notes_changes_is_skipped() {
    let f = Fx::new().await;
    let key = published(&f, real_digest_def(SPACE)).await;
    f.probe.set("tasks", false);
    let n = run_and_drain(&f, &key).await;
    assert_eq!(status(&f, &key, n).await, "skipped");
}

#[tokio::test]
async fn templates_that_need_a_module_are_unavailable_while_it_is_off() {
    let f = Fx::new().await;
    assert!(template_info(&f, "weekly_digest").await.available);
    assert!(template_info(&f, TRIAGE).await.available);

    f.probe.set("notes", false);
    let digest = template_info(&f, "weekly_digest").await;
    assert!(!digest.available);
    assert!(
        digest.missing.iter().any(|m| m == "module notes"),
        "{:?}",
        digest.missing
    );
    // Tasks is still on, and the digest does not list it among its needs.
    assert!(template_info(&f, TRIAGE).await.available);

    f.probe.set("notes", true);
    f.probe.set("tasks", false);
    assert!(
        template_info(&f, "weekly_digest").await.available,
        "the digest needs Notes only"
    );
    let triage = template_info(&f, TRIAGE).await;
    assert!(!triage.available);
    assert!(
        triage.missing.iter().any(|m| m == "module tasks"),
        "{:?}",
        triage.missing
    );
}

#[tokio::test]
async fn publishing_a_template_loop_is_refused_while_its_module_is_off() {
    let f = Fx::new().await;
    let created = f.create("Fictional digest", real_digest_def(SPACE)).await;
    f.probe.set("notes", false);
    let refused = f
        .publish_as(&f.cx(member(1)), &created.loop_.key)
        .await
        .unwrap_err();
    assert!(
        matches!(refused, LoopsError::ClassUnavailable(_)),
        "{refused:?}"
    );
    f.probe.set("notes", true);
    f.publish(&created.loop_.key).await;

    // Tasks off does not stop the digest from publishing.
    f.probe.set("tasks", false);
    let again = f.create("Fictional digest 2", real_digest_def(SPACE)).await;
    f.publish(&again.loop_.key).await;
    let _ = LoopDefinition::default();
}

#[tokio::test]
async fn starting_a_run_of_a_template_whose_module_is_off_is_refused() {
    let f = Fx::new().await;
    let key = published(&f, real_digest_def(SPACE)).await;
    f.probe.set("notes", false);
    let refused = f
        .service
        .run(
            &f.cx(member(1)),
            &key,
            wrapt_loops_api::RunLoop {
                mode: wrapt_loops_api::RunMode::Normal,
                version: wrapt_loops_api::RunVersion::Current,
            },
        )
        .await
        .unwrap_err();
    assert!(
        matches!(refused, LoopsError::ClassUnavailable(_)),
        "{refused:?}"
    );
}

// ----- A server that does not contain a plugin ---------------------------------------------------

/// The server of the core alone: Tasks, Notes, Campaigns and Mail are not on it.
async fn core_alone() -> Fx {
    let modules = ["tasks", "notes", "campaigns", "outreach"];
    let f = Fx::with_caps(wrapt_loops::Capabilities {
        not_installed: modules.map(str::to_owned).into(),
        ..super::support::all_caps()
    })
    .await;
    for module in modules {
        f.probe.set(module, false);
    }
    f
}

#[tokio::test]
async fn templates_that_need_a_plugin_that_is_not_on_the_server_are_not_listed() {
    let f = core_alone().await;
    let listed = f.service.templates(&f.cx(member(1))).await.unwrap();
    // Every shipped template needs one of the four. The template of a plugin that somebody
    // installed stays, and says what it lacks.
    let ids: Vec<&str> = listed.iter().map(|t| t.id.as_str()).collect();
    assert_eq!(ids, [TRIAGE]);
    assert!(!listed[0].available);
    assert_eq!(listed[0].missing, ["module tasks"]);
}

#[tokio::test]
async fn a_loop_whose_plugin_is_not_on_the_server_is_refused_with_the_reason() {
    let f = core_alone().await;
    let created = f.create("Fictional digest", real_digest_def(SPACE)).await;
    let refused = f
        .publish_as(&f.cx(member(1)), &created.loop_.key)
        .await
        .unwrap_err();
    assert!(
        matches!(&refused, LoopsError::ClassUnavailable(reason)
            if reason.contains("not installed on this server: notes")),
        "{refused:?}"
    );
}

/// The server was built without them, and an administrator installed two of them.
#[tokio::test]
async fn a_plugin_that_was_installed_later_is_there() {
    let f = core_alone().await;
    let offered = || async {
        let listed = f.service.templates(&f.cx(member(1))).await.unwrap();
        let mut ids: Vec<_> = listed.into_iter().map(|t| (t.id, t.available)).collect();
        ids.sort();
        ids
    };
    let before = offered().await;
    f.probe.set("tasks", true);
    f.probe.set("notes", true);
    let after = offered().await;
    assert!(after.len() > before.len(), "{before:?} {after:?}");
    assert!(after.contains(&(TRIAGE.to_owned(), true)), "{after:?}");
    // No restart, and a loop from such a template can be published.
    let created = f.create("Fictional digest", real_digest_def(SPACE)).await;
    let published = f.publish_as(&f.cx(member(1)), &created.loop_.key).await;
    published.unwrap();
}

#[tokio::test]
async fn a_run_that_needs_a_plugin_that_is_not_on_the_server_says_so() {
    let f = core_alone().await;
    // The loop and its run come from a server that had the plugins.
    f.probe.set("tasks", true);
    f.probe.set("notes", true);
    let key = digest(&f).await;
    f.script.then([Act::Writes(vec![Op::task("a")])]);
    let n = run_now(&f, &key).await.number;
    f.probe.set("tasks", false);
    f.probe.set("notes", false);
    f.drain().await;
    assert_eq!(status(&f, &key, n).await, "failed");
    assert_eq!(
        col(&f, &key, n, "error_message").await,
        "tasks_unavailable: Tasks is not installed on this server."
    );
}

// ----- Mail (PL7 Mail, M2) ---------------------------------------------------------------------

mod mail {
    use std::sync::{Arc, Mutex};

    use serde_json::{Value, json};
    use uuid::Uuid;
    use wrapt_ai_api::AgentStop;
    use wrapt_core::id::GrantId;
    use wrapt_loops_api::{LoopClass, LoopDefinition};

    use super::super::support::agent::{Act, outcome};
    use super::super::support::runs::{published, run_and_drain, status};
    use super::{Fx, template_info};

    fn drafting_def() -> LoopDefinition {
        LoopDefinition {
            class: Some(LoopClass::Agent),
            instructions: "Draft a follow-up for the partner.".to_owned(),
            writes: vec!["outreach.draft".to_owned()],
            ..LoopDefinition::default()
        }
    }

    /// What a loop run saw in its live grant: the scopes and the toolsets.
    type Seen = (Vec<String>, Vec<String>);

    /// Runs a loop that drafts mail and returns the scopes and toolsets its live grant held.
    async fn grant_during_run(f: &Fx) -> (String, i64, Vec<String>, Vec<String>) {
        let key = published(f, drafting_def()).await;
        let seen: Arc<Mutex<Option<Seen>>> = Arc::default();
        let (identity, pool, clock, sink) = (
            f.deps.identity.clone(),
            f.test.admin().clone(),
            f.clock.clone(),
            seen.clone(),
        );
        f.ai.push(
            vec![Act::Hook(Arc::new(move |run_ref: String| {
                let (identity, pool, clock, sink) =
                    (identity.clone(), pool.clone(), clock.clone(), sink.clone());
                Box::pin(async move {
                    let id: Uuid = sqlx::query_scalar(
                        "SELECT r.grant_id FROM loops.run r JOIN loops.loop l ON l.id = r.loop_id
                         WHERE 'L-' || l.number || '/run-' || r.number = $1",
                    )
                    .bind(&run_ref)
                    .fetch_one(&pool)
                    .await
                    .unwrap();
                    let grant = identity
                        .agent_grants()
                        .get(
                            &wrapt_core::Ctx::system("loops.tests", clock),
                            GrantId::from_uuid(id),
                        )
                        .await
                        .unwrap();
                    *sink.lock().unwrap() = Some((
                        grant.scopes.iter().map(ToString::to_string).collect(),
                        grant.toolsets.clone(),
                    ));
                })
            }))],
            Ok(outcome(AgentStop::Completed, "done")),
        );
        let n = run_and_drain(f, &key).await;
        let (scopes, toolsets) = seen.lock().unwrap().take().expect("the hook ran");
        (key, n, scopes, toolsets)
    }

    async fn notes(f: &Fx, key: &str, n: i64) -> Vec<Value> {
        sqlx::query_scalar(
            "SELECT e.payload FROM loops.run_event e
             JOIN loops.run r ON r.id = e.run_id JOIN loops.loop l ON l.id = r.loop_id
             WHERE 'L-' || l.number = $1 AND r.number = $2 AND e.kind = 'note' ORDER BY e.seq",
        )
        .bind(key)
        .bind(n)
        .fetch_all(f.test.admin())
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn with_mail_on_a_drafting_run_holds_the_outreach_access_and_no_note() {
        let f = Fx::new().await;
        let (key, n, scopes, toolsets) = grant_during_run(&f).await;
        assert_eq!(status(&f, &key, n).await, "succeeded");
        assert!(scopes.contains(&"outreach:write".to_owned()), "{scopes:?}");
        assert!(toolsets.contains(&"outreach".to_owned()), "{toolsets:?}");
        assert!(
            toolsets.contains(&"outreach-write".to_owned()),
            "{toolsets:?}"
        );
        assert!(notes(&f, &key, n).await.is_empty());
    }

    #[tokio::test]
    async fn with_mail_off_a_drafting_run_gets_no_outreach_access_and_a_typed_note() {
        let f = Fx::new().await;
        f.probe.set("outreach", false);
        let (key, n, scopes, toolsets) = grant_during_run(&f).await;
        assert_eq!(status(&f, &key, n).await, "succeeded", "it still runs");
        assert!(
            !scopes.iter().any(|s| s.starts_with("outreach")),
            "{scopes:?}"
        );
        assert!(
            !toolsets.iter().any(|t| t.starts_with("outreach")),
            "{toolsets:?}"
        );
        let found = notes(&f, &key, n).await;
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0]["code"], json!("mail_unavailable"), "{found:?}");
    }

    #[tokio::test]
    async fn the_partner_pipeline_template_is_unavailable_while_mail_is_off() {
        let f = Fx::new().await;
        let on = template_info(&f, "campaigns_partner_pipeline").await;
        assert!(!on.missing.iter().any(|m| m == "module outreach"), "{on:?}");
        f.probe.set("outreach", false);
        let off = template_info(&f, "campaigns_partner_pipeline").await;
        assert!(!off.available);
        assert!(
            off.missing.iter().any(|m| m == "module outreach"),
            "{:?}",
            off.missing
        );
    }
}

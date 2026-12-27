//! OS7d-1 T7 (row P11): the integrations a loop can declare come from a registry, not from a
//! constant naming a vendor, and the coded precondition of a template that needs an integration
//! is read from the template, not from its id.

use wrapt_loops_api::{LoopDefinition, LoopsError, ReadsDecl};

use super::support::{Fx, member, sandbox_def};

fn reading(provider: &str) -> LoopDefinition {
    LoopDefinition {
        reads: ReadsDecl {
            integrations: vec![provider.to_owned()],
            ..ReadsDecl::default()
        },
        ..sandbox_def("Look at the pager.")
    }
}

async fn refused(f: &Fx, provider: &str) -> bool {
    match f
        .create_as(&f.cx(member(1)), "Pager", reading(provider))
        .await
    {
        Ok(_) => false,
        Err(e) => messages(&e).contains("Not an integration"),
    }
}

fn messages(e: &LoopsError) -> String {
    e.field_errors()
        .iter()
        .map(|f| format!("{}: {}", f.code, f.message))
        .collect::<Vec<_>>()
        .join("; ")
}

#[tokio::test]
async fn a_registered_provider_is_accepted_and_an_unregistered_one_is_not() {
    let f = Fx::new().await;
    assert!(refused(&f, "t7-pager").await);
    wrapt_loops::register_integrations("t7-owner", &["t7-pager".to_owned()]);
    assert!(!refused(&f, "t7-pager").await);
    wrapt_loops::unregister_integrations("t7-owner");
    assert!(refused(&f, "t7-pager").await);
    // Idempotent.
    wrapt_loops::unregister_integrations("t7-owner");
}

#[tokio::test]
async fn github_stays_a_known_integration_and_the_message_lists_the_registered_ones() {
    let f = Fx::new().await;
    assert!(!refused(&f, "github").await);
    wrapt_loops::register_integrations("t7-list", &["t7-zeta".to_owned()]);
    let err = f
        .create_as(&f.cx(member(1)), "Nope", reading("t7-missing"))
        .await
        .unwrap_err();
    let err = messages(&err);
    assert!(err.contains("t7-zeta") && err.contains("github"), "{err}");
    wrapt_loops::unregister_integrations("t7-list");
}

#[test]
fn a_plugin_template_may_only_name_registered_providers() {
    let source = |provider: &str| {
        format!(
            r#"id = "pager_probe"
rev = 1
name = "Pager probe"
description = "Reads the pager."
class = "sandbox"
agent = "claude"

[reads]
integrations = ["{provider}"]

[output]
policy = "review"
task_mode = "suggest"

[requires]
integrations = ["{provider}"]
host = "sandbox"
"#
        )
    };
    assert!(wrapt_loops::check_template(&source("t7-probe")).is_err());
    wrapt_loops::register_integrations("t7-tpl", &["t7-probe".to_owned()]);
    wrapt_loops::check_template(&source("t7-probe")).unwrap();
    wrapt_loops::unregister_integrations("t7-tpl");
}

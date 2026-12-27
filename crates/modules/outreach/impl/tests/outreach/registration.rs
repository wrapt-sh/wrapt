//! The module's registration items: prefix, graph, settings, schema, empty-but-registered parts.

use crate::support::Fx;
use wrapt_core::refs::Prefix;

#[test]
fn the_names_are_fixed() {
    assert_eq!(wrapt_outreach::SCHEMA.name(), "outreach");
    assert_eq!(wrapt_outreach_api::PREFIX, Prefix::new("MD"));
    assert_eq!(wrapt_outreach_api::MODULE, "outreach");
    let spec = wrapt_outreach::migrator_spec();
    assert_eq!(spec.schema().name(), "outreach");
}

#[test]
fn the_graph_declares_the_draft_prefix_and_no_autodetect() {
    let g = wrapt_outreach::module_graph();
    assert_eq!(g.module, "outreach");
    assert_eq!(g.prefixes.len(), 1);
    let p = &g.prefixes[0];
    assert_eq!(p.prefix, Prefix::new("MD"));
    assert_eq!(p.entity_type, "draft");
    assert_eq!(p.route, "/outreach/drafts/{key}");
    assert!(!p.autodetect);
    assert!(g.link_kinds.is_empty());
}

#[tokio::test]
async fn the_prefix_is_synced_and_its_key_sequence_exists() {
    let fx = Fx::new().await;
    let prefix: Option<String> =
        sqlx::query_scalar("SELECT prefix::text FROM graph.prefix WHERE prefix = 'MD'")
            .fetch_optional(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(prefix.as_deref(), Some("MD"));
    let n: i64 = sqlx::query_scalar("SELECT nextval('graph.key_seq_md')")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(n, 1);
}

#[tokio::test]
async fn the_kill_switch_is_a_registered_gate_on_by_default() {
    let specs = wrapt_outreach::settings();
    assert_eq!(specs.len(), 1);
    assert_eq!(wrapt_outreach::ENABLED.name(), "outreach.enabled");
    let fx = Fx::new().await;
    let p = wrapt_core::principal::Principal::new(
        crate::support::user(1),
        wrapt_core::principal::Role::Member,
        wrapt_core::principal::PrincipalKind::Session,
    );
    assert!(fx.settings.is_on(&wrapt_outreach::ENABLED, &p));
}

#[test]
fn the_send_handler_and_the_two_draft_tools_are_registered() {
    let late = wrapt_outreach::LateOutreach::new();
    let handlers = wrapt_outreach::apply_handlers(&late);
    assert_eq!(handlers.len(), 1);
    assert_eq!(handlers[0].kind(), "outreach.send");
    assert_eq!(
        handlers[0].class(),
        wrapt_shell_api::ProposalClass::OutboundAction
    );
    assert!(handlers[0].editable());
    // The two tools; no tool can send.
    let names: Vec<_> = wrapt_outreach::mcp_tools(late)
        .iter()
        .map(|t| t.name)
        .collect();
    assert_eq!(names, ["outreach.draft", "outreach.drafts"]);
}

#[tokio::test]
async fn the_registry_source_lists_every_draft_with_its_status_and_acl() {
    use futures_util::TryStreamExt;
    let fx = Fx::new().await;
    let id = uuid::Uuid::now_v7();
    sqlx::query(
        "INSERT INTO outreach.draft \
         (id, number, on_behalf_of_user_id, acl_principals, status, to_addrs, subject, body_md, \
          submit_key, request_fingerprint, created_at, updated_at, project_id) \
         VALUES ($1, 7, $2, ARRAY[$2], 'proposed', '{a@x.example}', 'Intro to the beta', 'b', 'draft:1:k', 'f', now(), now(), '01930000-0000-7000-8000-00000000de01')",
    )
    .bind(id)
    .bind(crate::support::user(1).as_uuid())
    .execute(fx.test.admin())
    .await
    .unwrap();
    let rows: Vec<_> = wrapt_outreach::registry_source(fx.test.db().clone())
        .registry_rows(None)
        .try_collect()
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, id);
    assert_eq!(rows[0].title, "Intro to the beta");
    assert_eq!(rows[0].chip_state.as_deref(), Some("proposed"));
    assert_eq!(rows[0].acl.principals, [crate::support::user(1).as_uuid()]);
    assert_eq!(rows[0].state, wrapt_graph::EntityState::Active);
}

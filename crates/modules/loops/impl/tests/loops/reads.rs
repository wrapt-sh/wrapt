//! Loops read everything their owner can (D9; LOOP-FR-02, 05, 06, 26; ADR-0056, 2026-10-26):
//! the legacy `modules` and `data_classes` members, the run's grant and content classes, the
//! effective access, and the migration `reads_everything`.

use std::time::Duration;

use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
use wrapt_ai_api::AgentStop;
use wrapt_core::Ctx;
use wrapt_core::id::GrantId;
use wrapt_loops_api::{InternetDecl, LoopClass, LoopDefinition, ReadsDecl};

use super::support::agent::outcome;
use super::support::fixture_body::Act;
use super::support::runs::{col, digest, published, run_and_drain, run_now};
use super::support::{Fx, digest_def, member, sandbox_def, user};

const LEGACY: [&str; 2] = ["modules", "data_classes"];

/// Gives `user(1)` the restricted data class `class` through the identity table.
async fn hold(f: &Fx, class: &str) {
    sqlx::query(
        r#"INSERT INTO identity."grant"
             (id, principal_kind, principal_id, data_class, reason, granted_by, granted_at)
           VALUES ($1, 'user', $2, $3, 'test', $2, now())"#,
    )
    .bind(Uuid::now_v7())
    .bind(user(1).as_uuid())
    .bind(class)
    .execute(f.test.admin())
    .await
    .unwrap();
}

async fn grant_of(f: &Fx, key: &str) -> wrapt_identity::AgentGrant {
    let id: Uuid = serde_json::from_value(col(f, key, 1, "grant_id").await).unwrap();
    f.deps
        .identity
        .agent_grants()
        .get(
            &Ctx::system("loops.tests", f.clock.clone()),
            GrantId::from_uuid(id),
        )
        .await
        .unwrap()
}

/// Runs the loop `key` until its step sleeps, so that its grant is live.
async fn started(f: &Fx, key: &str) {
    f.script.then([Act::Sleep(Duration::from_secs(300))]);
    run_now(f, key).await;
    f.drain_now().await;
}

fn with_internet(search: bool, fetch: bool) -> LoopDefinition {
    // A coded template binds its reads, so the declaration goes on an `agent` loop.
    LoopDefinition {
        class: Some(LoopClass::Agent),
        reads: ReadsDecl {
            internet: InternetDecl { search, fetch },
            ..ReadsDecl::default()
        },
        ..sandbox_def("Look around.")
    }
}

#[test]
fn the_legacy_members_are_refused_in_a_request() {
    for key in LEGACY {
        let body = json!({"instructions": "x", "reads": {key: []}});
        let err = serde_json::from_value::<LoopDefinition>(body).unwrap_err();
        assert!(err.to_string().contains(key), "{err}");
    }
    assert!(
        serde_json::from_value::<LoopDefinition>(
            json!({"instructions": "x", "reads": {"integrations": ["github"]}})
        )
        .is_ok()
    );
}

#[tokio::test]
async fn the_legacy_members_are_tolerated_in_a_stored_version() {
    let f = Fx::new().await;
    let key = digest(&f).await;
    sqlx::query(
        "UPDATE loops.loop_version SET reads =
         '{\"modules\": [\"tasks\"], \"data_classes\": [\"crm.pii\"], \"integrations\": [\"github\"]}'",
    )
    .execute(f.test.admin())
    .await
    .unwrap();
    let v = f
        .service
        .get_version(&f.cx(member(1)), &key, 1)
        .await
        .unwrap();
    assert_eq!(v.definition.reads.integrations, ["github"]);
    // The API shows the new shape only.
    let shown = serde_json::to_value(&v.definition.reads).unwrap();
    for key in LEGACY {
        assert!(shown.get(key).is_none(), "{shown}");
    }
    f.script.then([Act::Sleep(Duration::from_secs(1))]);
    run_now(&f, &key).await;
    f.drain().await;
    assert_eq!(super::support::runs::status(&f, &key, 1).await, "succeeded");
}

#[tokio::test]
async fn a_run_grant_has_every_read_scope_and_the_owners_classes_minus_secrets() {
    let f = Fx::new().await;
    hold(&f, "revenue").await;
    hold(&f, "secrets").await;
    let key = published(&f, digest_def()).await;
    started(&f, &key).await;
    let grant = grant_of(&f, &key).await;
    let scopes: Vec<String> = grant.scopes.iter().map(ToString::to_string).collect();
    assert_eq!(
        scopes,
        [
            "ab:read",
            "campaigns:read",
            "crm:read",
            "meetings:read",
            "notes:write",
            "product:read",
            "revenue:read",
            "review:write",
            "tasks:read",
            "threads:read",
            "web:read"
        ]
    );
    let classes: Vec<&str> = grant.data_classes.iter().map(|c| c.as_str()).collect();
    assert_eq!(classes, ["revenue"]);
    // The run's content is held under what it was issued.
    assert_eq!(
        col(&f, &key, 1, "content_classes").await,
        json!(["revenue"])
    );
}

#[tokio::test]
async fn a_loop_with_internet_holds_no_class() {
    for (search, fetch) in [(true, false), (false, true), (true, true)] {
        let f = Fx::new().await;
        hold(&f, "revenue").await;
        let key = published(&f, with_internet(search, fetch)).await;
        f.ai.push(vec![], Ok(outcome(AgentStop::Completed, "ok")));
        run_and_drain(&f, &key).await;
        let grant = grant_of(&f, &key).await;
        assert!(grant.data_classes.is_empty(), "{search} {fetch}");
        assert!(
            grant
                .scopes
                .iter()
                .any(|s| s.to_string() == "internet:read"),
            "{search} {fetch}"
        );
        assert_eq!(col(&f, &key, 1, "content_classes").await, json!([]));
    }
}

#[tokio::test]
async fn the_effective_access_shows_the_classes_a_run_would_hold_now() {
    let f = Fx::new().await;
    f.create("Fictional", sandbox_def("x")).await;
    let me = f.cx(member(1));
    assert!(
        f.service
            .effective_access(&me, "L-1")
            .await
            .unwrap()
            .classes
            .is_empty()
    );
    hold(&f, "revenue").await;
    hold(&f, "secrets").await;
    let a = f.service.effective_access(&me, "L-1").await.unwrap();
    assert_eq!(
        a.classes.iter().map(|c| c.as_str()).collect::<Vec<_>>(),
        ["revenue"]
    );
    // Declaring internet takes them away.
    f.service
        .save_draft(
            &me,
            "L-1",
            wrapt_loops_api::SaveDraft {
                definition: LoopDefinition {
                    reads: ReadsDecl {
                        internet: InternetDecl {
                            search: true,
                            fetch: false,
                        },
                        ..ReadsDecl::default()
                    },
                    ..sandbox_def("x")
                },
                keep_unavailable_plugin_tools: false,
            },
            None,
        )
        .await
        .unwrap();
    let a = f.service.effective_access(&me, "L-1").await.unwrap();
    assert!(a.classes.is_empty());
}

#[tokio::test]
async fn a_class_the_owner_lacks_is_no_gap_and_the_run_starts() {
    let f = Fx::new().await;
    let key = digest(&f).await;
    f.script.then([Act::Sleep(Duration::from_secs(1))]);
    run_now(&f, &key).await;
    f.drain().await;
    assert_eq!(super::support::runs::status(&f, &key, 1).await, "succeeded");
}

// ----- the migration -------------------------------------------------------------------------------

const MIGRATION: &str = include_str!("../../migrations/20261026122234_reads_everything.sql");

#[tokio::test]
async fn the_migration_strips_the_legacy_members_and_recomputes_the_tools_like_the_rust_rule() {
    let f = Fx::new().await;
    let a = f.create("Digest", digest_def()).await.loop_.key;
    let b = f
        .create(
            "Agent",
            LoopDefinition {
                class: Some(wrapt_loops_api::LoopClass::Agent),
                writes: vec!["tasks.create".into(), "notes.create".into()],
                reads: ReadsDecl {
                    internet: InternetDecl {
                        search: true,
                        fetch: true,
                    },
                    ..ReadsDecl::default()
                },
                ..sandbox_def("Look around.")
            },
        )
        .await
        .loop_
        .key;
    // Legacy rows: the old modules, classes and the old tool list.
    sqlx::query(
        "UPDATE loops.loop_version SET
           reads = reads || '{\"modules\": [\"tasks\"], \"data_classes\": [\"crm.pii\"]}'::jsonb,
           allowed_tools = ARRAY['toolset:core', 'toolset:tasks', 'tool:loops.report_run']",
    )
    .execute(f.test.admin())
    .await
    .unwrap();
    sqlx::query("UPDATE loops.loop SET data_class = 'crm.pii'")
        .execute(f.test.admin())
        .await
        .unwrap();

    sqlx::raw_sql(MIGRATION)
        .execute(f.test.admin())
        .await
        .unwrap();

    let me = f.cx(member(1));
    for key in [&a, &b] {
        let v = f.service.get_version(&me, key, 1).await.unwrap();
        // The migration predates Campaigns (CM5), so the Rust rule's `toolset:campaigns` is
        // the one entry it cannot produce.
        let rule: Vec<String> = wrapt_loops::frozen_allowed_tools(&v.definition)
            .into_iter()
            .filter(|t| t != "toolset:campaigns")
            .collect();
        assert_eq!(v.allowed_tools, rule, "{key}");
    }
    let stored: Vec<Value> = sqlx::query("SELECT reads FROM loops.loop_version")
        .fetch_all(f.test.admin())
        .await
        .unwrap()
        .iter()
        .map(|r| r.get("reads"))
        .collect();
    assert_eq!(stored.len(), 2);
    for reads in stored {
        for key in LEGACY {
            assert!(reads.get(key).is_none(), "{reads}");
        }
    }
    let classes: i64 =
        sqlx::query_scalar("SELECT count(*) FROM loops.loop WHERE data_class IS NOT NULL")
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(classes, 0);
    let functions: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace WHERE n.nspname = 'loops'",
    )
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert_eq!(functions, 0);
}

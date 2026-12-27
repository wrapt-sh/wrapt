//! Context refs and `CONTEXT.md` (plan D9, G8): chips, mirrored `attached` links, invisible refs,
//! and the golden text served in the binding.

use serde_json::json;
use wrapt_threads::sandbox;
use wrapt_threads_api::{AddContext, ThreadsError};

use crate::support::{Fx, input, member};

async fn attached(fx: &Fx, number: i64) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM graph.link l JOIN graph.entity t ON t.id = l.from_id
         WHERE t.prefix = 'TH' AND t.number = $1 AND l.kind = 'attached'",
    )
    .bind(number)
    .fetch_one(fx.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn attaching_a_ref_mirrors_an_attached_link_and_detaching_removes_it() {
    let fx = Fx::new().await;
    fx.entity("N", 9, "Auth notes", "org", &[], None).await;
    let t = fx.start("work").await;
    let key = t.summary.key.clone();
    let ann = fx.cx(member(1));
    assert_eq!(attached(&fx, 1).await, 0);
    let added = fx
        .service
        .add_context(
            &ann,
            &key,
            AddContext {
                reference: "N-9".into(),
                note: Some("read first".into()),
            },
        )
        .await
        .unwrap();
    // The ref is resolved as a chip with the entity's title.
    assert_eq!(added.entity.reference, "N-9");
    assert_eq!(added.entity.title.as_deref(), Some("Auth notes"));
    assert_eq!(attached(&fx, 1).await, 1);
    fx.service
        .remove_context(&ann, &key, added.id)
        .await
        .unwrap();
    assert_eq!(attached(&fx, 1).await, 0);
    assert!(fx.service.context(&ann, &key).await.unwrap().is_empty());
    // Removing it twice is a 404.
    assert_eq!(
        fx.service
            .remove_context(&ann, &key, added.id)
            .await
            .unwrap_err(),
        ThreadsError::NotFound
    );
}

#[tokio::test]
async fn a_ref_the_caller_cannot_read_is_not_found() {
    let fx = Fx::new().await;
    // Restricted to two other people; Ann is not among them.
    fx.entity(
        "M",
        77,
        "Board call",
        "restricted",
        &[crate::support::user(2), crate::support::user(5)],
        None,
    )
    .await;
    let t = fx.start("work").await;
    let err = fx
        .service
        .add_context(
            &fx.cx(member(1)),
            &t.summary.key,
            AddContext {
                reference: "M-77".into(),
                note: None,
            },
        )
        .await
        .unwrap_err();
    assert!(
        matches!(err, ThreadsError::Invalid(_) | ThreadsError::NotFound),
        "{err:?}"
    );
    assert_eq!(attached(&fx, 1).await, 0);
    // An entity that does not exist answers the same way.
    assert!(
        fx.service
            .add_context(
                &fx.cx(member(1)),
                &t.summary.key,
                AddContext {
                    reference: "M-9999".into(),
                    note: None
                }
            )
            .await
            .is_err()
    );
}

#[tokio::test]
async fn context_md_is_rendered_from_the_goal_the_task_and_the_refs() {
    let fx = Fx::new().await;
    fx.entity("T", 205, "Fix the login redirect", "org", &[], None)
        .await;
    fx.entity("N", 9, "Auth notes", "org", &[], None).await;
    let t = fx
        .service
        .create(
            &fx.cx(member(1)),
            input(json!({"goal": "Make the redirect keep the query string", "task": "T-205"})),
        )
        .await
        .unwrap();
    fx.service
        .add_context(
            &fx.cx(member(1)),
            &t.summary.key,
            AddContext {
                reference: "N-9".into(),
                note: Some("read first".into()),
            },
        )
        .await
        .unwrap();
    let binding = sandbox::binding(&fx.deps, "th-1").await.unwrap();
    let title = t.summary.title.clone();
    let golden = format!(
        "# {title}\n\n## Goal\n\nMake the redirect keep the query string\n\n## Task\n\nT-205: Fix the login redirect\n\n## Attached\n\n- N-9: Auth notes (read first)\n"
    );
    assert_eq!(binding.context_md, golden);
}

#[tokio::test]
async fn context_md_without_a_task_or_refs_is_the_goal_only() {
    let fx = Fx::new().await;
    let t = fx.start("Tidy the docs").await;
    let binding = sandbox::binding(&fx.deps, "th-1").await.unwrap();
    assert_eq!(
        binding.context_md,
        format!("# {}\n\n## Goal\n\nTidy the docs\n", t.summary.title)
    );
}

fn agent_cx(fx: &Fx) -> wrapt_core::Ctx {
    let (actor, principal) = crate::support::agent(1);
    wrapt_core::Ctx::builder(actor, principal, fx.clock.clone())
        .build()
        .unwrap()
}

#[tokio::test]
async fn a_ref_made_private_after_attaching_shows_no_title_in_the_context() {
    let fx = Fx::new().await;
    let note = fx.entity("N", 9, "Auth notes", "org", &[], None).await;
    let t = fx.start("fix the login").await;
    fx.service
        .add_context(
            &fx.cx(member(1)),
            &t.summary.key,
            AddContext {
                reference: "N-9".into(),
                note: Some("read first".into()),
            },
        )
        .await
        .unwrap();
    // The note becomes private to someone else and is renamed.
    sqlx::query(
        "UPDATE graph.entity SET visibility = 'restricted', acl_principals = $2, title = 'Renamed secret' WHERE id = $1",
    )
    .bind(note)
    .bind(vec![crate::support::user(2).as_uuid()])
    .execute(fx.test.admin())
    .await
    .unwrap();
    let binding = sandbox::binding(&fx.deps, "th-1").await.unwrap();
    assert!(
        !binding.context_md.contains("Renamed secret")
            && !binding.context_md.contains("Auth notes"),
        "{}",
        binding.context_md
    );
    let tools = wrapt_threads::mcp_tools(fx.deps.clone());
    let tool = tools
        .iter()
        .find(|t| t.name == "threads.get_context")
        .unwrap();
    let out = (tool.handler)(wrapt_mcp_api::ToolCall {
        cx: agent_cx(&fx),
        args: json!({}),
    })
    .await
    .unwrap()
    .value;
    let md = out["context_md"].as_str().unwrap();
    assert!(!md.contains("Renamed secret"), "{md}");
    assert!(out["refs"][0].get("title").is_none(), "{out}");
}

#[tokio::test]
async fn the_task_filter_does_not_match_a_task_the_viewer_cannot_read() {
    let fx = Fx::new().await;
    let task = fx
        .entity("T", 205, "Fix the login redirect", "org", &[], None)
        .await;
    fx.service
        .create(
            &fx.cx(member(1)),
            input(json!({"goal": "redirect", "task": "T-205"})),
        )
        .await
        .unwrap();
    let list = |who: u128| {
        let fx = &fx;
        async move {
            fx.service
                .list(
                    &fx.cx(member(who)),
                    wrapt_threads_api::ListThreads {
                        task: Some("T-205".into()),
                        ..Default::default()
                    },
                )
                .await
                .unwrap()
                .items
                .len()
        }
    };
    assert_eq!(list(2).await, 1);
    sqlx::query(
        "UPDATE graph.entity SET visibility = 'restricted', acl_principals = $2 WHERE id = $1",
    )
    .bind(task)
    .bind(vec![crate::support::user(1).as_uuid()])
    .execute(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(list(2).await, 0);
    assert_eq!(list(1).await, 1);
}

#[test]
fn threads_reads_no_graph_table_directly() {
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut offenders = Vec::new();
    let mut stack = vec![src];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|e| e == "rs") {
                let text = std::fs::read_to_string(&path).unwrap();
                for (n, line) in text.lines().enumerate() {
                    let code = line.split("//").next().unwrap_or("");
                    // A table name: followed by a space, a quote or the end of the line (not by
                    // `(`, `s` or `_`, which are Rust method names such as `graph.link(`).
                    let hit = ["graph.entity", "graph.link", "graph.alias"]
                        .iter()
                        .any(|t| {
                            code.match_indices(t).any(|(i, _)| {
                                code[i + t.len()..]
                                    .chars()
                                    .next()
                                    .is_none_or(|c| c.is_whitespace() || c == '"' || c == ')')
                            })
                        });
                    if hit {
                        offenders.push(format!("{}:{}", path.display(), n + 1));
                    }
                }
            }
        }
    }
    assert!(offenders.is_empty(), "direct graph SQL: {offenders:?}");
}

#[tokio::test]
async fn a_collaborator_cannot_attach_a_ref_the_owner_cannot_read() {
    let fx = Fx::new().await;
    // Private to the collaborator (user 2) and a third person; the owner (user 1) cannot read it.
    fx.entity(
        "N",
        31,
        "Bob's private notes",
        "restricted",
        &[crate::support::user(2), crate::support::user(5)],
        None,
    )
    .await;
    let t = fx.start("shared work").await;
    let key = t.summary.key.clone();
    fx.service
        .add_member(
            &fx.cx(member(1)),
            &key,
            wrapt_threads_api::AddMember {
                user_id: crate::support::user(2),
                role: wrapt_threads_api::MemberRole::Collaborator,
            },
        )
        .await
        .unwrap();
    let acl = |fx: &Fx| {
        let fx = fx.test.admin().clone();
        async move {
            sqlx::query_as::<_, (String, Vec<uuid::Uuid>)>(
                "SELECT visibility, acl_principals FROM graph.entity WHERE prefix = 'TH' AND number = 1",
            )
            .fetch_one(&fx)
            .await
            .unwrap()
        }
    };
    let before = acl(&fx).await;
    let err = fx
        .service
        .add_context(
            &fx.cx(member(2)),
            &key,
            AddContext {
                reference: "N-31".into(),
                note: None,
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(err, ThreadsError::Invalid(_)), "{err:?}");
    assert_eq!(attached(&fx, 1).await, 0);
    assert_eq!(acl(&fx).await, before);
    // The owner still reads the thread.
    assert!(fx.service.get(&fx.cx(member(1)), &key).await.is_ok());
}

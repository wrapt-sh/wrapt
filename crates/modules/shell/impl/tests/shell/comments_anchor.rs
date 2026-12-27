//! Comment anchors, the resolved state of a thread (`:close` and `:reopen`) and their events
//! (Boards BD4b T1; ADR-0090 note of 2026-11-01).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::{Value, json};
use support::http::Api;
use support::{Entity, Fx, user};
use wrapt_core::Version;
use wrapt_mcp_api::ToolCall;
use wrapt_shell::mcp_tools;
use wrapt_shell_api::{CommentAnchor, CommentId, NewComment, ShellError};

fn new(subject: &Entity, body: &str, anchor: Option<CommentAnchor>) -> NewComment {
    NewComment {
        subject: subject.reference.clone(),
        parent_id: None,
        body_md: body.to_owned(),
        anchor,
    }
}

fn reply(subject: &Entity, parent: CommentId, body: &str) -> NewComment {
    NewComment {
        parent_id: Some(parent),
        ..new(subject, body, None)
    }
}

async fn listed(fx: &Fx, subject: &Entity) -> Vec<wrapt_shell_api::Comment> {
    fx.comments_svc()
        .list(&fx.ctx(1), &subject.reference, None, 200)
        .await
        .unwrap()
        .comments
}

#[tokio::test]
async fn an_item_anchor_round_trips_as_an_item_object() {
    let fx = Fx::comments().await;
    let t = fx.entity("T-1").await;
    let svc = fx.comments_svc();
    let made = svc
        .create(
            &fx.ctx(1),
            new(&t, "on an item", Some(CommentAnchor::Item("it_9-A".into()))),
        )
        .await
        .unwrap();
    assert_eq!(made.anchor, Some(json!({"item": "it_9-A"})));
    let comments = listed(&fx, &t).await;
    assert_eq!(comments[0].anchor, Some(json!({"item": "it_9-A"})));
    let none = svc
        .create(&fx.ctx(1), new(&t, "no anchor", None))
        .await
        .unwrap();
    assert_eq!(none.anchor, None);
}

#[tokio::test]
async fn a_point_anchor_round_trips_as_an_object() {
    let fx = Fx::comments().await;
    let t = fx.entity("T-2").await;
    fx.comments_svc()
        .create(
            &fx.ctx(1),
            new(&t, "here", Some(CommentAnchor::Point { x: 10.5, y: -3.0 })),
        )
        .await
        .unwrap();
    let comments = listed(&fx, &t).await;
    assert_eq!(comments[0].anchor, Some(json!({"x": 10.5, "y": -3.0})));
}

#[tokio::test]
async fn invalid_anchors_are_refused_and_nothing_is_written() {
    let fx = Fx::comments().await;
    let t = fx.entity("T-3").await;
    let svc = fx.comments_svc();
    let bad = [
        CommentAnchor::Item(String::new()),
        CommentAnchor::Item("has space".into()),
        CommentAnchor::Item("a".repeat(33)),
        CommentAnchor::Item("#nested".into()),
        CommentAnchor::Point {
            x: f64::NAN,
            y: 0.0,
        },
        CommentAnchor::Point {
            x: 0.0,
            y: f64::INFINITY,
        },
    ];
    for anchor in bad {
        let e = svc
            .create(&fx.ctx(1), new(&t, "x", Some(anchor.clone())))
            .await
            .unwrap_err();
        assert!(matches!(e, ShellError::Invalid(_)), "{anchor:?}: {e:?}");
    }
    assert_eq!(fx.comment_rows().await, 0);
    // the longest valid id
    svc.create(
        &fx.ctx(1),
        new(&t, "x", Some(CommentAnchor::Item("a".repeat(32)))),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn a_reply_carries_no_anchor() {
    let fx = Fx::comments().await;
    let t = fx.entity("T-4").await;
    let svc = fx.comments_svc();
    let root = svc
        .create(
            &fx.ctx(1),
            new(&t, "root", Some(CommentAnchor::Item("i1".into()))),
        )
        .await
        .unwrap();
    let e = svc
        .create(
            &fx.ctx(2),
            NewComment {
                anchor: Some(CommentAnchor::Item("i1".into())),
                ..reply(&t, root.id, "reply")
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(e, ShellError::Invalid(_)), "{e:?}");
    let ok = svc
        .create(&fx.ctx(2), reply(&t, root.id, "reply"))
        .await
        .unwrap();
    assert_eq!(ok.anchor, None);
}

#[tokio::test]
async fn closing_and_reopening_a_thread_sets_and_clears_the_resolved_state() {
    let fx = Fx::comments().await;
    let t = fx.entity("T-5").await;
    let svc = fx.comments_svc();
    let root = svc.create(&fx.ctx(1), new(&t, "root", None)).await.unwrap();
    assert!(root.resolved_at.is_none() && root.resolved_by.is_none());
    fx.clock.advance(jiff::SignedDuration::from_secs(5));
    let closed = svc.resolve(&fx.ctx(2), root.id, true).await.unwrap();
    assert_eq!(closed.resolved_by, Some(user(2)));
    assert_eq!(closed.resolved_at, Some(fx.now()));
    assert_eq!(
        closed.version,
        Version::INITIAL,
        "no new version for a close"
    );
    // idempotent: a second close keeps who and when
    fx.clock.advance(jiff::SignedDuration::from_secs(5));
    let again = svc.resolve(&fx.ctx(3), root.id, true).await.unwrap();
    assert_eq!(again.resolved_by, Some(user(2)));
    assert_eq!(again.resolved_at, closed.resolved_at);
    let comments = listed(&fx, &t).await;
    assert_eq!(comments[0].resolved_by, Some(user(2)));
    let open = svc.resolve(&fx.ctx(1), root.id, false).await.unwrap();
    assert!(open.resolved_at.is_none() && open.resolved_by.is_none());
    let open_again = svc.resolve(&fx.ctx(1), root.id, false).await.unwrap();
    assert!(open_again.resolved_at.is_none());
}

#[tokio::test]
async fn replies_and_deleted_comments_cannot_be_closed() {
    let fx = Fx::comments().await;
    let t = fx.entity("T-6").await;
    let svc = fx.comments_svc();
    let root = svc.create(&fx.ctx(1), new(&t, "root", None)).await.unwrap();
    let r = svc
        .create(&fx.ctx(2), reply(&t, root.id, "reply"))
        .await
        .unwrap();
    for resolved in [true, false] {
        let e = svc.resolve(&fx.ctx(1), r.id, resolved).await.unwrap_err();
        assert!(matches!(e, ShellError::Invalid(_)), "{e:?}");
    }
    let gone = svc
        .create(&fx.ctx(1), new(&t, "to delete", None))
        .await
        .unwrap();
    svc.delete(&fx.ctx(1), gone.id).await.unwrap();
    let e = svc.resolve(&fx.ctx(1), gone.id, true).await.unwrap_err();
    assert_eq!(e, ShellError::NotFound);
    // an unknown comment, and a comment on a subject the caller cannot read
    let e = svc
        .resolve(&fx.ctx(1), CommentId::new(), true)
        .await
        .unwrap_err();
    assert_eq!(e, ShellError::NotFound);
    let secret = fx.restricted_entity("T-7", &[user(1)]).await;
    let c = svc
        .create(&fx.ctx(1), new(&secret, "private", None))
        .await
        .unwrap();
    let e = svc.resolve(&fx.ctx(2), c.id, true).await.unwrap_err();
    assert_eq!(e, ShellError::NotFound);
}

#[tokio::test]
async fn closing_needs_the_right_to_comment() {
    let fx = Fx::comments().await;
    let t = fx.entity("T-8").await;
    let svc = fx.comments_svc();
    let root = svc.create(&fx.ctx(1), new(&t, "root", None)).await.unwrap();
    // a token without `comments:write` may read the thread and not close it
    let e = svc
        .resolve(&fx.token_ctx(2, &["comments:read"]), root.id, true)
        .await
        .unwrap_err();
    assert!(
        matches!(e, ShellError::Forbidden | ShellError::NotFound),
        "{e:?}"
    );
    assert!(listed(&fx, &t).await[0].resolved_at.is_none());
    // an agent needs a direct write policy, as for any comment write
    let agent = fx.agent_ctx_with(2, "TH-1", &["comments:write", "tasks:read"], None);
    assert!(matches!(
        svc.resolve(&agent, root.id, true).await,
        Err(ShellError::PolicyRefused(_))
    ));
    let direct = fx.agent_ctx(2, "TH-1", &["comments:write", "tasks:read"]);
    svc.resolve(&direct, root.id, true).await.unwrap();
}

#[tokio::test]
async fn a_change_emits_one_event_a_repeat_none_and_nothing_reaches_the_inbox_or_activity() {
    let fx = Fx::comments().await;
    let t = fx.entity("T-9").await;
    let svc = fx.comments_svc();
    let root = svc.create(&fx.ctx(1), new(&t, "root", None)).await.unwrap();
    svc.resolve(&fx.ctx(2), root.id, true).await.unwrap();
    svc.resolve(&fx.ctx(2), root.id, true).await.unwrap();
    svc.resolve(&fx.ctx(2), root.id, false).await.unwrap();
    svc.resolve(&fx.ctx(2), root.id, false).await.unwrap();
    let types = fx.event_types().await;
    assert_eq!(
        types
            .iter()
            .filter(|t| t.starts_with("comments."))
            .collect::<Vec<_>>(),
        [
            "comments.comment.created",
            "comments.comment.closed",
            "comments.comment.reopened"
        ]
    );
    let payload: Value = sqlx::query_scalar(
        "SELECT payload FROM events.outbox WHERE type = 'comments.comment.closed'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(payload["id"], root.id.to_string());
    assert_eq!(payload["author_user_id"], user(1).to_string());
    fx.drain().await;
    assert_eq!(fx.item_count().await, 0);
    let entries = fx.activity_summaries().await;
    assert_eq!(
        entries.iter().filter(|e| e.0 == "commented").count(),
        1,
        "{entries:?}"
    );
    assert_eq!(entries.len(), 1, "{entries:?}");
}

// ------------------------------------------------------------------ HTTP

const COLLECTION: &str = "/api/v1/comments";
const CLOSE: &str = "/api/v1/comments/{id}:close";
const REOPEN: &str = "/api/v1/comments/{id}:reopen";

async fn setup() -> (Fx, Api) {
    let fx = Fx::comments().await;
    let api = Api::new(fx.deps.clone(), fx.clock.clone());
    (fx, api)
}

#[tokio::test]
async fn rest_creates_with_an_anchor_and_returns_it() {
    let (fx, api) = setup().await;
    let t = fx.entity("T-10").await;
    let subject = t.reference.to_string();
    let item = api
        .call(
            "u1",
            "POST",
            COLLECTION,
            COLLECTION,
            Some(json!({"subject": subject, "body_md": "a", "anchor": {"item": "it_1"}})),
        )
        .await;
    assert_eq!(item.status, 201, "{:?}", item.body);
    assert_eq!(item.body["anchor"], json!({"item": "it_1"}));
    assert!(item.body["resolved_at"].is_null() && item.body["resolved_by"].is_null());
    let point = api
        .call(
            "u1",
            "POST",
            COLLECTION,
            COLLECTION,
            Some(json!({"subject": subject, "body_md": "b", "anchor": {"x": 1.5, "y": 2}})),
        )
        .await;
    assert_eq!(point.status, 201, "{:?}", point.body);
    assert_eq!(point.body["anchor"], json!({"x": 1.5, "y": 2.0}));
    let listed = api
        .call(
            "u1",
            "GET",
            COLLECTION,
            &format!("{COLLECTION}?subject={subject}"),
            None,
        )
        .await;
    assert_eq!(listed.body["items"][0]["anchor"], json!({"item": "it_1"}));
}

#[tokio::test]
async fn rest_refuses_a_bad_anchor_with_422() {
    let (fx, api) = setup().await;
    let t = fx.entity("T-11").await;
    let subject = t.reference.to_string();
    for anchor in [
        json!({"item": "has space"}),
        json!({"item": ""}),
        json!({"item": "a".repeat(33)}),
    ] {
        let r = api
            .call(
                "u1",
                "POST",
                COLLECTION,
                COLLECTION,
                Some(json!({"subject": subject, "body_md": "a", "anchor": anchor})),
            )
            .await;
        assert_eq!(r.status, 422, "{anchor}: {:?}", r.body);
    }
    // the old string form and malformed objects are not an anchor at all
    for anchor in [
        json!("#legacy-string"),
        json!({"item": 5}),
        json!({"item": "a", "x": 1}),
        json!({"x": 1}),
    ] {
        let r = api
            .call(
                "u1",
                "POST",
                COLLECTION,
                COLLECTION,
                Some(json!({"subject": subject, "body_md": "a", "anchor": anchor})),
            )
            .await;
        assert_eq!(r.status, 400, "{anchor}: {:?}", r.body);
    }
    // a reply with an anchor
    let root = api
        .call(
            "u1",
            "POST",
            COLLECTION,
            COLLECTION,
            Some(json!({"subject": subject, "body_md": "root"})),
        )
        .await;
    let r = api
        .call(
            "u1",
            "POST",
            COLLECTION,
            COLLECTION,
            Some(
                json!({"subject": subject, "body_md": "r", "parent_id": root.body["id"],
                        "anchor": {"item": "i1"}}),
            ),
        )
        .await;
    assert_eq!(r.status, 422, "{:?}", r.body);
}

#[tokio::test]
async fn rest_close_and_reopen_are_idempotent_and_refuse_replies() {
    let (fx, api) = setup().await;
    let t = fx.entity("T-12").await;
    let subject = t.reference.to_string();
    let root = api
        .call(
            "u1",
            "POST",
            COLLECTION,
            COLLECTION,
            Some(json!({"subject": subject, "body_md": "root", "anchor": {"item": "i1"}})),
        )
        .await;
    let id = root.body["id"].as_str().unwrap().to_owned();
    let uri = |op: &str| format!("{COLLECTION}/{id}:{op}");
    let closed = api.call("u2", "POST", CLOSE, &uri("close"), None).await;
    assert_eq!(closed.status, 200, "{:?}", closed.body);
    assert_eq!(closed.body["resolved_by"], user(2).to_string());
    assert!(closed.body["resolved_at"].is_string());
    let again = api.call("u3", "POST", CLOSE, &uri("close"), None).await;
    assert_eq!(again.status, 200);
    assert_eq!(again.body["resolved_at"], closed.body["resolved_at"]);
    assert_eq!(again.body["resolved_by"], user(2).to_string());
    let open = api.call("u1", "POST", REOPEN, &uri("reopen"), None).await;
    assert_eq!(open.status, 200, "{:?}", open.body);
    assert!(open.body["resolved_at"].is_null() && open.body["resolved_by"].is_null());
    assert_eq!(
        api.call("u1", "POST", REOPEN, &uri("reopen"), None)
            .await
            .status,
        200
    );
    let r = api
        .call(
            "u1",
            "POST",
            COLLECTION,
            COLLECTION,
            Some(json!({"subject": subject, "body_md": "r", "parent_id": id})),
        )
        .await;
    let rid = r.body["id"].as_str().unwrap();
    let e = api
        .call(
            "u1",
            "POST",
            CLOSE,
            &format!("{COLLECTION}/{rid}:close"),
            None,
        )
        .await;
    assert_eq!(e.status, 422, "{:?}", e.body);
    let missing = api
        .call(
            "u1",
            "POST",
            CLOSE,
            &format!("{COLLECTION}/{}:close", uuid::Uuid::now_v7()),
            None,
        )
        .await;
    assert_eq!(missing.status, 404);
}

#[tokio::test]
async fn the_close_and_reopen_routes_are_write_class() {
    let (_fx, api) = setup().await;
    let ids = api.spec.operation_ids();
    for id in ["comments_close", "comments_reopen"] {
        assert!(ids.contains(&id.to_owned()), "{id} in {ids:?}");
    }
    // not `:resolve`, which the platform treats as a read (no idempotency, rate limit or
    // maintenance guard)
    for template in [CLOSE, REOPEN] {
        assert!(
            !wrapt_http::is_read_class(&axum::http::Method::POST, template),
            "{template}"
        );
    }
}

// ------------------------------------------------------------------ MCP

async fn call(fx: &Fx, cx: &wrapt_core::Ctx, name: &str, args: Value) -> Value {
    let tool = mcp_tools(fx.late.clone())
        .into_iter()
        .find(|t| t.name == name)
        .unwrap();
    (tool.handler)(ToolCall {
        cx: cx.clone(),
        args,
    })
    .await
    .unwrap()
    .value
}

#[tokio::test]
async fn the_mcp_tools_take_an_anchor_and_list_the_real_one_and_the_resolved_state() {
    let fx = Fx::comments().await;
    let t = fx.entity("T-13").await;
    let cx = fx.agent_ctx(1, "TH-1", &["comments:write", "tasks:read"]);
    let subject = t.reference.to_string();
    let item = call(
        &fx,
        &cx,
        "comments.create",
        json!({"subject": subject, "body_md": "on an item", "anchor": {"item": "it_1"},
               "idempotency_key": "k1"}),
    )
    .await;
    assert_eq!(item["status"], "applied");
    call(
        &fx,
        &cx,
        "comments.create",
        json!({"subject": subject, "body_md": "at a point", "anchor": {"x": 3, "y": 4},
               "idempotency_key": "k2"}),
    )
    .await;
    call(
        &fx,
        &cx,
        "comments.create",
        json!({"subject": subject, "body_md": "plain", "idempotency_key": "k3"}),
    )
    .await;
    let comment = listed(&fx, &t).await[0].id;
    fx.comments_svc()
        .resolve(&fx.ctx(1), comment, true)
        .await
        .unwrap();
    let page = call(&fx, &cx, "comments.list", json!({"subject": subject})).await;
    let comments = page["comments"].as_array().unwrap();
    assert_eq!(comments[0]["anchor"], json!({"item": "it_1"}));
    assert_eq!(comments[0]["resolved"], true);
    assert!(comments[0]["resolved_at"].is_string());
    assert_eq!(comments[1]["anchor"], json!({"x": 3.0, "y": 4.0}));
    assert_eq!(comments[1]["resolved"], false);
    assert!(comments[2]["anchor"].is_null());
    // a bad anchor is a validation error, not a write
    let tool = mcp_tools(fx.late.clone())
        .into_iter()
        .find(|t| t.name == "comments.create")
        .unwrap();
    let e = (tool.handler)(ToolCall {
        cx: cx.clone(),
        args: json!({"subject": subject, "body_md": "x", "anchor": "no-object",
                     "idempotency_key": "k4"}),
    })
    .await
    .unwrap_err();
    assert_eq!(e.code, wrapt_core::ErrorCode::ValidationFailed);
}

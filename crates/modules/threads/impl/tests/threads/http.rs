//! REST (plan D20, ADR-0004): shapes, ETag/If-Match, Idempotency-Key, problem+json reasons,
//! 404 for invisible threads and the kill switch. Responses are validated against the generated
//! OpenAPI document by the support wrapt.

use serde_json::json;

use crate::support::http::{Api, THREADS};
use crate::support::{FakeProjects, Fx, member};

#[tokio::test]
async fn create_answers_201_with_location_etag_and_the_detail_shape() {
    let api = Api::new().await;
    let project = api.fx.pproject("App", &[("acme/app", "main")]).await;
    let r = api
        .create(
            "tok-ann",
            &[],
            json!({"goal": "Fix login", "project": project}),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.body);
    assert_eq!(r.header("location"), "/api/v1/threads/TH-1");
    // Admission saved the row once after the insert.
    assert_eq!(r.header("etag"), "\"2\"");
    assert_eq!(r.body["key"], "TH-1");
    assert_eq!(r.body["status"], "provisioning");
    assert_eq!(r.body["pill"], "starting");
    assert_eq!(r.body["title"], "Fix login");
    assert_eq!(r.body["repos"][0]["branch"], "th-1/fix-login");
    assert_eq!(r.body["project"]["name"], "App");
    assert_eq!(r.body["members"][0]["role"], "owner");
    assert_eq!(r.body["steps"][0]["key"], "reserve_capacity");
    // The data sources, the open-web toggle and the inherited class are gone; the classes replace them.
    for gone in ["sources", "open_web", "inherited_class"] {
        assert!(
            r.body.get(gone).is_none(),
            "{gone} is not in the thread any more"
        );
    }
    assert_eq!(r.body["classes"], json!([]));
    let got = api.get("tok-ann", "TH-1").await;
    assert_eq!(got.status, 200);
    assert_eq!(got.body["id"], r.body["id"]);
}

#[tokio::test]
async fn an_invisible_thread_is_404_like_a_missing_one() {
    let api = Api::new().await;
    let r = api
        .create("tok-ann", &[], json!({"goal": "secret", "private": true}))
        .await;
    assert_eq!(r.status, 201);
    assert_eq!(api.get("tok-bob", "TH-1").await.status, 404);
    assert_eq!(api.get("tok-bob", "TH-99").await.status, 404);
    assert_eq!(
        api.get("tok-admin", "TH-1").await.status,
        404,
        "no administrator bypass"
    );
    assert_eq!(api.get("tok-bob", "not-a-key").await.status, 404);
    let list = api.list("tok-bob", "").await;
    assert_eq!(list.status, 200);
    assert!(list.body["items"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn validation_and_domain_errors_carry_a_reason() {
    let api = Api::new().await;
    api.fx.set("threads.codex_enabled", json!(false)).await;
    let r = api
        .create("tok-ann", &[], json!({"goal": "x", "agent": "codex"}))
        .await;
    assert_eq!(
        (r.status, r.code(), r.reason()),
        (422, "validation_failed", "agent_unavailable")
    );
    let r = api
        .create("tok-ann", &[], json!({"goal": "x", "title": ""}))
        .await;
    assert_eq!(r.status, 422);
    assert_eq!(r.body["errors"][0]["pointer"], "/title");
    let r = api
        .create("tok-ann", &[], json!({"goal": "x", "surprise": 1}))
        .await;
    assert_eq!(r.status, 400, "unknown fields are refused");
    api.create_ok("work").await;
    api.fx
        .exec(
            "UPDATE threads.sandbox SET dirty = true WHERE thread_id = $1",
            "TH-1",
        )
        .await;
    let r = api
        .act("tok-ann", "TH-1", "finish", &[], Some(json!({})))
        .await;
    assert_eq!(
        (r.status, r.code(), r.reason()),
        (409, "conflict", "uncommitted_changes")
    );
    let r = api
        .act(
            "tok-ann",
            "TH-1",
            "finish",
            &[],
            Some(json!({"force": true, "result": "Done."})),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["status"], "done");
}

#[tokio::test]
async fn removed_inputs_are_refused_and_handover_has_its_conflict_reasons() {
    let api = Api::new().await;
    // The data sources and the repos are no longer inputs (threads-ux-v2 D1).
    let r = api
        .create("tok-ann", &[], json!({"goal": "x", "sources": ["revenue"]}))
        .await;
    assert_eq!(r.status, 400, "{}", r.body);
    // A repo choice or group is a 422 naming the field (ADR-0112: a thread checks out the
    // project's repos).
    for (body, pointer) in [
        (
            json!({"goal": "x", "repos": [{"repo": "acme/app"}]}),
            "/repos",
        ),
        (json!({"goal": "x", "repo_group": "web"}), "/repo_group"),
    ] {
        let r = api.create("tok-ann", &[], body).await;
        assert_eq!(r.status, 422, "{}", r.body);
        assert_eq!(r.body["errors"][0]["pointer"], pointer);
    }
    api.create_ok("work").await;
    for body in [
        json!({"sources": {"revenue": true}}),
        json!({"open_web": true}),
    ] {
        let r = api.patch("tok-ann", "TH-1", &[], body).await;
        assert_eq!(r.status, 400, "{}", r.body);
    }
    // Handover to someone with no eligible seat.
    api.act("tok-ann", "TH-1", "suspend", &[], None).await;
    api.fx.report_sandbox("TH-1", "suspended_hot").await;
    let r = api
        .act(
            "tok-ann",
            "TH-1",
            "handover",
            &[],
            Some(json!({"to": api.fx.deps_user(2)})),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["handover"]["phase"], "requested");
    api.fx.leases.set_eligible(false);
    let r = api
        .act("tok-bob", "TH-1", "handoverAccept", &[], None)
        .await;
    assert_eq!(
        (r.status, r.code(), r.reason()),
        (409, "conflict", "no_eligible_seat")
    );
    api.fx.leases.set_eligible(true);
    let r = api
        .act("tok-bob", "TH-1", "handoverAccept", &[], None)
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["owner_id"], api.fx.deps_user(2));
    let r = api
        .act("tok-ann", "TH-1", "handoverDecline", &[], None)
        .await;
    assert_eq!(r.status, 409, "nothing pending any more");
}

#[tokio::test]
async fn patch_uses_if_match_and_returns_the_new_etag() {
    let api = Api::new().await;
    api.create_ok("work").await;
    let r = api
        .patch(
            "tok-ann",
            "TH-1",
            &[("If-Match", "\"2\"")],
            json!({"title": "Renamed"}),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.header("etag"), "\"3\"");
    assert_eq!(r.body["title"], "Renamed");
    let stale = api
        .patch(
            "tok-ann",
            "TH-1",
            &[("If-Match", "\"2\"")],
            json!({"title": "Again"}),
        )
        .await;
    assert_eq!((stale.status, stale.code()), (412, "version_conflict"));
    let forbidden = api
        .patch("tok-bob", "TH-1", &[], json!({"title": "Mine now"}))
        .await;
    assert_eq!(
        forbidden.status, 403,
        "Bob reads the open thread but is not a member"
    );
}

#[tokio::test]
async fn an_idempotency_key_replays_the_create() {
    let api = Api::with_idempotency().await;
    let body = json!({"goal": "once"});
    let a = api
        .create("tok-ann", &[("Idempotency-Key", "k-1")], body.clone())
        .await;
    let b = api
        .create("tok-ann", &[("Idempotency-Key", "k-1")], body)
        .await;
    assert_eq!((a.status, b.status), (201, 201));
    assert_eq!(a.body["key"], b.body["key"]);
    assert_eq!(api.fx.thread_count().await, 1);
    let reused = api
        .create(
            "tok-ann",
            &[("Idempotency-Key", "k-1")],
            json!({"goal": "different"}),
        )
        .await;
    assert_eq!(
        (reused.status, reused.code()),
        (422, "idempotency_key_reused")
    );
}

#[tokio::test]
async fn the_kill_switch_answers_503() {
    let api = Api::new().await;
    api.create_ok("work").await;
    api.fx.gate(false).await;
    for r in [
        api.get("tok-ann", "TH-1").await,
        api.list("tok-ann", "").await,
        api.create("tok-ann", &[], json!({"goal": "x"})).await,
    ] {
        assert_eq!((r.status, r.code()), (503, "service_unavailable"));
    }
}

#[tokio::test]
async fn scopes_and_agents_are_enforced() {
    let api = Api::new().await;
    api.create_ok("work").await;
    assert_eq!(api.get("tok-ann-threads-read", "TH-1").await.status, 200);
    assert_eq!(
        api.create("tok-ann-threads-read", &[], json!({"goal": "x"}))
            .await
            .status,
        403
    );
    assert_eq!(
        api.act("tok-ann-threads-read", "TH-1", "suspend", &[], None)
            .await
            .status,
        403
    );
    assert_eq!(
        api.create(
            "tok-agent",
            &[("Idempotency-Key", "a-1")],
            json!({"goal": "x"})
        )
        .await
        .status,
        403
    );
}

#[tokio::test]
async fn commands_move_the_thread() {
    let api = Api::new().await;
    api.create_ok("work").await;
    let s = api.act("tok-ann", "TH-1", "suspend", &[], None).await;
    assert_eq!(
        (s.status, s.body["status"].as_str()),
        (200, Some("suspended"))
    );
    api.fx.report_sandbox("TH-1", "suspended_hot").await;
    let r = api.act("tok-ann", "TH-1", "resume", &[], None).await;
    assert_eq!(
        (r.status, r.body["status"].as_str()),
        (200, Some("resuming"))
    );
    let r = api.act("tok-ann", "TH-1", "stop", &[], None).await;
    assert_eq!(
        (r.status, r.body["status"].as_str()),
        (200, Some("suspended"))
    );
    let miss = api.act("tok-ann", "TH-1", "retry", &[], None).await;
    assert_eq!(miss.status, 409);
    let unknown = api
        .call(
            "tok-ann",
            "POST",
            "/api/v1/threads/{key}:suspend",
            "/api/v1/threads/TH-1:explode",
            &[],
            None,
        )
        .await;
    assert!(matches!(unknown.status, 404 | 405), "{}", unknown.status);
    let hidden = api.act("tok-bob", "TH-77", "suspend", &[], None).await;
    assert_eq!(hidden.status, 404);
}

#[tokio::test]
async fn list_filters_and_pages() {
    let api = Api::new().await;
    for goal in ["alpha", "beta", "gamma"] {
        api.create_ok(goal).await;
    }
    api.act(
        "tok-ann",
        "TH-1",
        "finish",
        &[],
        Some(json!({"force": true})),
    )
    .await;
    let all = api.list("tok-ann", "").await;
    assert_eq!(all.body["items"].as_array().unwrap().len(), 3);
    assert_eq!(all.body["items"][0]["key"], "TH-3");
    let open = api.list("tok-ann", "group=open").await;
    assert_eq!(open.body["items"].as_array().unwrap().len(), 2);
    let finished = api.list("tok-ann", "group=finished").await;
    assert_eq!(finished.body["items"][0]["key"], "TH-1");
    let page = api.list("tok-ann", "limit=2").await;
    let cursor = page.body["next_cursor"].as_str().unwrap().to_owned();
    let next = api
        .list("tok-ann", &format!("limit=2&cursor={cursor}"))
        .await;
    assert_eq!(next.body["items"].as_array().unwrap().len(), 1);
    assert!(next.body["next_cursor"].is_null());
    assert_eq!(
        api.list("tok-ann", "q=amm").await.body["items"][0]["key"],
        "TH-3"
    );
    assert_eq!(api.list("tok-ann", "group=sideways").await.status, 400);
    assert_eq!(api.list("tok-ann", "limit=0").await.status, 400);
    assert_eq!(api.list("tok-ann", "cursor=garbage").await.status, 400);
}

#[tokio::test]
async fn options_is_not_taken_for_a_thread_key() {
    let api = Api::new().await;
    let r = api
        .call(
            "tok-ann",
            "GET",
            &format!("{THREADS}/options"),
            &format!("{THREADS}/options"),
            &[],
            None,
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["agents"][0]["agent"], "claude");
    // The first project is the only one while isolation is off.
    let projects = r.body["projects"].as_array().unwrap();
    assert_eq!(projects.len(), 1);
    assert_eq!(projects[0]["slug"], "default");
    assert!(r.body.get("repos").is_none());
}

#[tokio::test]
async fn members_and_context_round_trip() {
    let api = Api::new().await;
    api.create_ok("work").await;
    let base = format!("{THREADS}/TH-1");
    let tpl = format!("{THREADS}/{{key}}");
    let added = api
        .call(
            "tok-ann",
            "POST",
            &format!("{tpl}/members"),
            &format!("{base}/members"),
            &[],
            Some(json!({"user_id": api.fx.deps_user(2), "role": "collaborator"})),
        )
        .await;
    assert_eq!(added.status, 200, "{}", added.body);
    assert_eq!(added.body.as_array().unwrap().len(), 2);
    let list = api
        .call(
            "tok-ann",
            "GET",
            &format!("{tpl}/members"),
            &format!("{base}/members"),
            &[],
            None,
        )
        .await;
    assert_eq!(list.body.as_array().unwrap().len(), 2);
    let gone = api
        .call(
            "tok-ann",
            "DELETE",
            &format!("{tpl}/members/{{user_id}}"),
            &format!("{base}/members/{}", api.fx.deps_user(2)),
            &[],
            None,
        )
        .await;
    assert_eq!(gone.status, 204);
    api.fx.entity("N", 9, "Auth notes", "org", &[], None).await;
    let ctx = api
        .call(
            "tok-ann",
            "POST",
            &format!("{tpl}/context"),
            &format!("{base}/context"),
            &[],
            Some(json!({"ref": "N-9", "note": "read"})),
        )
        .await;
    assert_eq!(ctx.status, 201, "{}", ctx.body);
    let id = ctx.body["id"].as_str().unwrap().to_owned();
    let list = api
        .call(
            "tok-ann",
            "GET",
            &format!("{tpl}/context"),
            &format!("{base}/context"),
            &[],
            None,
        )
        .await;
    assert_eq!(list.body[0]["entity"]["ref"], "N-9");
    let del = api
        .call(
            "tok-ann",
            "DELETE",
            &format!("{tpl}/context/{{id}}"),
            &format!("{base}/context/{id}"),
            &[],
            None,
        )
        .await;
    assert_eq!(del.status, 204);
}

#[tokio::test]
async fn counts_split_the_visible_threads_into_open_and_finished() {
    const COUNTS: &str = "/api/v1/threads/counts";
    let api = Api::new().await;
    api.create_ok("one").await;
    api.create_ok("two").await;
    api.create_ok("three").await;
    let private = api
        .create("tok-ann", &[], json!({"goal": "secret", "private": true}))
        .await;
    assert_eq!(private.status, 201);
    sqlx::query("UPDATE threads.thread SET status = 'done' WHERE number IN (1, 2)")
        .execute(api.fx.test.admin())
        .await
        .unwrap();
    // `running` counts the threads at work (running, provisioning, resuming), not the queued ones.
    sqlx::query(
        "UPDATE threads.thread SET status = CASE number WHEN 3 THEN 'running' ELSE 'queued' END \
         WHERE number IN (3, 4)",
    )
    .execute(api.fx.test.admin())
    .await
    .unwrap();
    let ann = api.call("tok-ann", "GET", COUNTS, COUNTS, &[], None).await;
    assert_eq!(ann.status, 200, "{}", ann.body);
    assert_eq!(ann.body["open"], 2, "{}", ann.body);
    assert_eq!(ann.body["finished"], 2, "{}", ann.body);
    assert_eq!(ann.body["running"], 1, "{}", ann.body);
    assert_eq!(ann.body["mine"], 4, "{}", ann.body);
    // Bob cannot see the private thread.
    let bob = api.call("tok-bob", "GET", COUNTS, COUNTS, &[], None).await;
    assert_eq!(bob.body["open"], 1, "{}", bob.body);
    assert_eq!(bob.body["running"], 1, "{}", bob.body);
    // The owner filter narrows like the list's.
    let owner = api
        .fx
        .cx(crate::support::member(2))
        .principal()
        .user_id
        .as_uuid();
    let uri = format!("{COUNTS}?owner={owner}");
    let none = api.call("tok-ann", "GET", COUNTS, &uri, &[], None).await;
    assert_eq!(none.body["open"], 0, "{}", none.body);
    assert_eq!(none.body["finished"], 0, "{}", none.body);
    assert_eq!(none.body["running"], 0, "{}", none.body);
    assert_eq!(none.body["mine"], 0, "{}", none.body);
    let bad = api
        .call(
            "tok-ann",
            "GET",
            COUNTS,
            &format!("{COUNTS}?task=nope"),
            &[],
            None,
        )
        .await;
    assert_eq!(bad.status, 422, "{}", bad.body);
}

#[tokio::test]
async fn freeze_user_is_an_admin_route_with_step_up() {
    let api = Api::new().await;
    api.create_ok("work").await;
    let path = "/api/v1/admin/threads:freezeUser";
    let body = json!({"user_id": api.fx.deps_user(1), "reason": "laptop lost"});
    // A member is refused; the static admin token has no recent sign-in, so step-up refuses.
    assert_eq!(
        api.call("tok-bob", "POST", path, path, &[], Some(body.clone()))
            .await
            .status,
        403
    );
    let r = api
        .call("tok-admin", "POST", path, path, &[], Some(body))
        .await;
    assert_eq!(r.status, 403, "{}", r.body);
    assert_eq!(r.code(), "step_up_required");
}

async fn seed_agents(api: &Api) {
    api.create_ok("claude one").await;
    let r = api
        .create(
            "tok-ann",
            &[],
            json!({"goal": "codex one", "agent": "codex"}),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.body);
    let r = api
        .create(
            "tok-bob",
            &[],
            json!({"goal": "codex two", "agent": "codex"}),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.body);
}

fn titles(r: &crate::support::http::Reply) -> Vec<String> {
    let mut t: Vec<String> = r.body["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["title"].as_str().unwrap().to_owned())
        .collect();
    t.sort();
    t
}

#[tokio::test]
async fn the_agent_filter_lists_only_the_named_agents_and_refuses_an_unknown_one() {
    let api = Api::new().await;
    seed_agents(&api).await;
    let codex = api.list("tok-ann", "agent=codex").await;
    assert_eq!(codex.status, 200, "{}", codex.body);
    assert_eq!(titles(&codex), ["codex one", "codex two"]);
    let claude = api.list("tok-ann", "agent=claude").await;
    assert_eq!(titles(&claude), ["claude one"]);
    let both = api.list("tok-ann", "agent=claude&agent=codex").await;
    assert_eq!(titles(&both), ["claude one", "codex one", "codex two"]);
    let none = api.list("tok-ann", "").await;
    assert_eq!(titles(&none).len(), 3);
    let bad = api.list("tok-ann", "agent=nope").await;
    assert_eq!(bad.status, 422, "{}", bad.body);
    assert_eq!(bad.body["errors"][0]["pointer"], "/agent");
    let bad = api.list("tok-ann", "agent=codex&agent=nope").await;
    assert_eq!(bad.status, 422, "{}", bad.body);
}

#[tokio::test]
async fn the_agent_filter_reads_url_encoded_keys_and_values() {
    // Minor: the raw query was split without decoding, so an encoded value was refused and
    // an encoded key was ignored.
    let api = Api::new().await;
    seed_agents(&api).await;
    let value = api.list("tok-ann", "agent=%63odex").await;
    assert_eq!(value.status, 200, "{}", value.body);
    assert_eq!(titles(&value), ["codex one", "codex two"]);
    let key = api.list("tok-ann", "%61gent=codex").await;
    assert_eq!(key.status, 200, "{}", key.body);
    assert_eq!(titles(&key), ["codex one", "codex two"]);
}

#[tokio::test]
async fn counts_give_mine_and_every_agent_and_respect_owner_and_agent() {
    const COUNTS: &str = "/api/v1/threads/counts";
    let api = Api::new().await;
    seed_agents(&api).await;
    let get = |uri: String| {
        let api = &api;
        async move { api.call("tok-ann", "GET", COUNTS, &uri, &[], None).await }
    };
    let all = get(COUNTS.to_owned()).await;
    assert_eq!(all.status, 200, "{}", all.body);
    assert_eq!(
        all.body["by_agent"],
        json!({"claude": 1, "codex": 2, "opencode": 0}),
        "{}",
        all.body
    );
    assert_eq!(all.body["mine"], 2, "{}", all.body);
    assert_eq!(all.body["open"], 3, "{}", all.body);
    // The agent filter narrows every count, but by_agent still lists every agent (zero included).
    let codex = get(format!("{COUNTS}?agent=codex")).await;
    assert_eq!(codex.body["open"], 2, "{}", codex.body);
    assert_eq!(codex.body["mine"], 1, "{}", codex.body);
    assert_eq!(
        codex.body["by_agent"],
        json!({"claude": 0, "codex": 2, "opencode": 0}),
        "{}",
        codex.body
    );
    // The owner filter narrows the per-agent counts too.
    let bob = api
        .fx
        .cx(crate::support::member(2))
        .principal()
        .user_id
        .as_uuid();
    let owned = get(format!("{COUNTS}?owner={bob}")).await;
    assert_eq!(owned.body["open"], 1, "{}", owned.body);
    assert_eq!(
        owned.body["by_agent"],
        json!({"claude": 0, "codex": 1, "opencode": 0}),
        "{}",
        owned.body
    );
    let bad = get(format!("{COUNTS}?agent=nope")).await;
    assert_eq!(bad.status, 422, "{}", bad.body);
    assert_eq!(bad.body["errors"][0]["pointer"], "/agent");
}

// ---- GET /threads/branches (threads-composer TC3) ----------------------------------------

const BRANCHES: &str = "/api/v1/threads/branches";

async fn branches(api: &Api, token: &str, query: &str) -> crate::support::http::Reply {
    let uri = if query.is_empty() {
        BRANCHES.to_owned()
    } else {
        format!("{BRANCHES}?{query}")
    };
    api.call(token, "GET", BRANCHES, &uri, &[], None).await
}

fn names(v: &serde_json::Value) -> Vec<String> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|n| n.as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn branches_lists_the_bases_and_the_branches_of_readable_threads() {
    let api = Api::new().await;
    // Two repos with different bases, plus a third repo with the first one's base again.
    let project = api
        .fx
        .pproject(
            "App",
            &[
                ("acme/app", "main"),
                ("acme/docs", "trunk"),
                ("acme/infra", "main"),
            ],
        )
        .await;
    for goal in ["Fix login", "Add search"] {
        let r = api
            .create("tok-ann", &[], json!({"goal": goal, "project": project}))
            .await;
        assert_eq!(r.status, 201, "{}", r.body);
    }
    let r = branches(&api, "tok-bob", "project=app").await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(
        names(&r.body["bases"]),
        ["main", "trunk"],
        "once each, in order"
    );
    // Newest thread first; each branch once although three repos carry it.
    assert_eq!(
        names(&r.body["branches"]),
        ["th-2/add-search", "th-1/fix-login"]
    );
    // A filter on both lists, case-insensitively.
    let r = branches(&api, "tok-bob", "project=app&q=LOGIN").await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(names(&r.body["bases"]), Vec::<String>::new());
    assert_eq!(names(&r.body["branches"]), ["th-1/fix-login"]);
    let r = branches(&api, "tok-bob", "project=app&q=Tru").await;
    assert_eq!(names(&r.body["bases"]), ["trunk"]);
    assert_eq!(names(&r.body["branches"]), Vec::<String>::new());
    // A `%` is a character, not a wildcard.
    let r = branches(&api, "tok-bob", "project=app&q=%25").await;
    assert_eq!(names(&r.body["bases"]), Vec::<String>::new());
    assert_eq!(names(&r.body["branches"]), Vec::<String>::new());
    // The default project answers with no `project` (isolation is off), and has no bases.
    let r = branches(&api, "tok-bob", "").await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(names(&r.body["bases"]), Vec::<String>::new());
}

#[tokio::test]
async fn a_private_threads_branch_is_hidden_from_a_member_outside_it() {
    let api = Api::new().await;
    let project = api.fx.pproject("App", &[("acme/app", "main")]).await;
    let r = api
        .create(
            "tok-ann",
            &[],
            json!({"goal": "Secret plan", "private": true, "project": project}),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.body);
    let r = api
        .create(
            "tok-ann",
            &[],
            json!({"goal": "Open work", "project": project}),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.body);
    let bob = branches(&api, "tok-bob", "project=app").await;
    assert_eq!(bob.status, 200, "{}", bob.body);
    assert_eq!(names(&bob.body["branches"]), ["th-2/open-work"]);
    let ann = branches(&api, "tok-ann", "project=app").await;
    assert_eq!(
        names(&ann.body["branches"]),
        ["th-2/open-work", "th-1/secret-plan"]
    );
}

#[tokio::test]
async fn branches_is_403_for_a_member_without_the_project() {
    let api = Api::new().await;
    let project = api.fx.pproject("Alpha", &[("acme/app", "main")]).await;
    // Ann is scoped to the default project only (isolation on): Alpha is not hers.
    let scoped = FakeProjects::scoped(member(1), &[wrapt_projects_api::DEFAULT_PROJECT_ID]);
    let err = api
        .fx
        .service
        .branches(&api.fx.cx(scoped), Some("alpha"), None)
        .await
        .unwrap_err();
    assert_eq!(err, wrapt_threads_api::ThreadsError::Forbidden);
    // Over HTTP, a project nobody can read answers the same, and leaks nothing.
    let r = branches(&api, "tok-ann", "project=nope").await;
    assert_eq!(r.status, 403, "{}", r.body);
    // The member who belongs to it reads it.
    let inside = FakeProjects::scoped(member(1), &[project]);
    let ok = api
        .fx
        .service
        .branches(&api.fx.cx(inside), Some("alpha"), None)
        .await
        .unwrap();
    assert_eq!(ok.bases, ["main"]);
}

#[tokio::test]
async fn branches_names_nothing_to_a_guest_and_refuses_an_agent() {
    let api = Api::new().await;
    let project = api.fx.pproject("App", &[("acme/app", "main")]).await;
    let r = api
        .create(
            "tok-ann",
            &[],
            json!({"goal": "Fix login", "project": project}),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.body);
    // A guest gets no repos or base branches from `/threads/options`, and none here.
    let guest = branches(&api, "tok-guest", "project=app").await;
    assert_eq!(guest.status, 200, "{}", guest.body);
    assert_eq!(names(&guest.body["bases"]), Vec::<String>::new());
    assert_eq!(names(&guest.body["branches"]), Vec::<String>::new());
    // `/threads/runners` refuses agents; so does this route.
    let agent = branches(&api, "tok-agent", "project=app").await;
    assert_eq!(agent.status, 403, "{}", agent.body);
}

#[tokio::test]
async fn runner_option_local_is_true_only_for_the_managed_profile() {
    let mut fx = Fx::new().await;
    // The server file enables the host runner, so a host profile can exist.
    fx.deps.host_runner_enabled = true;
    for (name, kind, identity) in [
        ("managed-local", "host", "host:fx/managed"),
        ("other-host", "host", "host:fx/other"),
        ("a-docker", "docker", "docker:fx/a"),
    ] {
        let config = if kind == "host" {
            json!({"root": "/srv/wp-host"})
        } else {
            json!({})
        };
        wrapt_threads::runner::create_profile(
            &fx.deps,
            &wrapt_threads::runner::NewProfile {
                name: name.to_owned(),
                kind: kind.to_owned(),
                config,
                secret_refs: json!({}),
                capabilities: json!({"docker_in_thread": "none", "isolation": "process"}),
                backend_identity: Some(identity.to_owned()),
                allowed_for: wrapt_threads_api::AllowedFor::default(),
                enabled: true,
                by: None,
            },
        )
        .await
        .unwrap();
        // A host profile on a multi-person instance is created disabled: enable it directly.
        sqlx::query("UPDATE threads.runner_profile SET enabled = true WHERE name = $1")
            .bind(name)
            .execute(fx.test.admin())
            .await
            .unwrap();
        fx.live(name).await;
    }
    let api = Api::over(fx).await;
    let r = api
        .call(
            "tok-ann",
            "GET",
            "/api/v1/threads/options",
            "/api/v1/threads/options",
            &[],
            None,
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let runners = r.body["runners"].as_array().unwrap();
    let local = |name: &str| {
        runners
            .iter()
            .find(|x| x["name"] == name)
            .unwrap_or_else(|| panic!("{name} is listed: {runners:?}"))["local"]
            .clone()
    };
    assert_eq!(local("managed-local"), true);
    assert_eq!(local("other-host"), false);
    assert_eq!(local("a-docker"), false);
}

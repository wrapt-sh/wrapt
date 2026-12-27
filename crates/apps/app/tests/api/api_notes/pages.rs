//! The pages API through browser sessions (plan D4, D16): create, read, patch with preconditions,
//! list and query, tree, move, trash, restore, attach and the replay of an idempotent create.

use serde_json::{Value, json};

use crate::api_notes::client::{ANN, Api, Browser, MEMBER, Reply, SPACES, show};

const NOTES: &str = "/api/v1/notes";
const QUERY: &str = "/api/v1/notes:query";
const NOTE: &str = "/api/v1/notes/{key}";
const MOVE: &str = "/api/v1/notes/{key}:move";
const RESTORE: &str = "/api/v1/notes/{key}:restore";
const ATTACH: &str = "/api/v1/notes/{key}:attach";
const DETACH: &str = "/api/v1/notes/{key}:detach";
const TRASH: &str = "/api/v1/notes/trash";
const TREE: &str = "/api/v1/notes/spaces/{id}/tree";

impl Api {
    async fn notes(
        &self,
        who: &Browser,
        method: &str,
        template: &str,
        uri: &str,
        headers: &[(&str, &str)],
        body: Option<Value>,
    ) -> Reply {
        self.call(who, method, template, uri, headers, body).await
    }

    /// Creates a workspace space as Maya and returns its id.
    async fn workspace(&self, name: &str) -> String {
        let reply = self.create(&self.maya, name, "workspace").await;
        assert_eq!(reply.status, 201, "{}", show(&reply));
        reply.body["id"].as_str().unwrap().to_owned()
    }

    async fn page(&self, who: &Browser, space: &str, title: &str, extra: Value) -> Reply {
        let mut body = json!({"space_id": space, "title": title});
        body.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        self.notes(who, "POST", NOTES, NOTES, &[], Some(body)).await
    }

    async fn get(&self, who: &Browser, key: &str) -> Reply {
        self.notes(who, "GET", NOTE, &format!("{NOTES}/{key}"), &[], None)
            .await
    }
}

fn keys(reply: &Reply) -> Vec<String> {
    reply.body["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["title"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn create_read_and_patch_with_preconditions() {
    let api = Api::new().await;
    let space = api.workspace("Product").await;
    let created = api
        .page(
            &api.tom,
            &space,
            "Roadmap",
            json!({"markdown": "# Plan\n\nText\n"}),
        )
        .await;
    assert_eq!(created.status, 201, "{}", show(&created));
    assert_eq!(created.header("etag"), "\"1\"");
    let key = created.body["key"].as_str().unwrap().to_owned();
    assert_eq!(created.header("location"), format!("/api/v1/notes/{key}"));
    assert_eq!(created.body["ref"], key);
    assert_eq!(created.body["space"]["name"], "Product");
    assert_eq!(created.body["effective_agent_policy"], "direct");
    assert!(created.body["doc_version"].as_i64().unwrap() > 0);

    // The representation shows other pages, so a matching If-None-Match is still a 200.
    let got = api.get(&api.ann, &key).await;
    assert_eq!(got.status, 200, "{}", show(&got));
    assert_eq!(got.header("etag"), "\"1\"");
    let again = api
        .notes(
            &api.ann,
            "GET",
            NOTE,
            &format!("{NOTES}/{key}"),
            &[("if-none-match", "\"1\"")],
            None,
        )
        .await;
    assert_eq!(again.status, 200);
    let by_id = api
        .get(&api.ann, created.body["id"].as_str().unwrap())
        .await;
    assert_eq!(by_id.body["key"], key);

    let patch = |body: Value, headers: Vec<(&'static str, &'static str)>| {
        let uri = format!("{NOTES}/{key}");
        let api = &api;
        async move {
            api.notes(&api.tom, "PATCH", NOTE, &uri, &headers, Some(body))
                .await
        }
    };
    let renamed = patch(
        json!({"title": "Plan", "icon": "🧭"}),
        vec![("if-match", "\"1\"")],
    )
    .await;
    assert_eq!(renamed.status, 200, "{}", show(&renamed));
    assert_eq!(renamed.header("etag"), "\"2\"");
    assert_eq!(renamed.body["title"], "Plan");
    // Stale: 412 with the page as it is now.
    let stale = patch(json!({"title": "Late"}), vec![("if-match", "\"1\"")]).await;
    assert_eq!(
        (stale.status, stale.code()),
        (412, "version_conflict"),
        "{}",
        show(&stale)
    );
    assert_eq!(stale.body["current"]["title"], "Plan");
    // People may omit it; null clears the icon.
    let cleared = patch(json!({"icon": null}), vec![]).await;
    assert_eq!(cleared.status, 200, "{}", show(&cleared));
    assert_eq!(cleared.body["icon"], Value::Null);
    // A body version works; unknown members and null titles are refused.
    let by_body = patch(json!({"title": "Plan v2", "expected_version": 3}), vec![]).await;
    assert_eq!(by_body.status, 200, "{}", show(&by_body));
    let unknown = patch(json!({"colour": "red"}), vec![]).await;
    assert_eq!(unknown.status, 400, "{}", show(&unknown));
    let null_title = patch(json!({"title": null}), vec![]).await;
    assert_eq!(null_title.status, 400, "{}", show(&null_title));
    // The agent policy needs the space admin or the owner: Ann (neither) is refused.
    let denied = api
        .notes(
            &api.ann,
            "PATCH",
            NOTE,
            &format!("{NOTES}/{key}"),
            &[],
            Some(json!({"agent_policy": "read_only"})),
        )
        .await;
    assert_eq!(
        (denied.status, denied.code()),
        (403, "forbidden"),
        "{}",
        show(&denied)
    );
}

#[tokio::test]
async fn unreadable_and_unknown_pages_are_the_same_404() {
    let api = Api::new().await;
    let team = api.create(&api.tom, "Team", "restricted").await;
    let team_id = team.body["id"].as_str().unwrap().to_owned();
    let secret = api.page(&api.tom, &team_id, "Secret", json!({})).await;
    assert_eq!(secret.status, 201, "{}", show(&secret));
    let key = secret.body["key"].as_str().unwrap();
    let hidden = api.get(&api.ann, key).await;
    let unknown = api.get(&api.ann, "N-99999").await;
    assert_eq!((hidden.status, hidden.code()), (404, "not_found"));
    assert_eq!(hidden.body["code"], unknown.body["code"]);
    assert_eq!(hidden.status, unknown.status);
    let junk = api.get(&api.ann, "junk").await;
    assert_eq!(junk.status, 404);
    // And creating in a space one cannot see.
    let nope = api.page(&api.ann, &team_id, "Nope", json!({})).await;
    assert_eq!(nope.status, 404, "{}", show(&nope));
    // A guest reads nothing.
    let open = api.workspace("Open").await;
    let page = api.page(&api.tom, &open, "Open page", json!({})).await;
    let guest = api.get(&api.gus, page.body["key"].as_str().unwrap()).await;
    assert_eq!(guest.status, 404);
}

#[tokio::test]
async fn list_and_query_search_title_and_body_and_skip_trash_and_hidden_pages() {
    let api = Api::new().await;
    let space = api.workspace("Product").await;
    let team = api.create(&api.tom, "Team", "restricted").await;
    let team_id = team.body["id"].as_str().unwrap().to_owned();
    let a = api
        .page(
            &api.tom,
            &space,
            "Alpha plan",
            json!({"markdown": "Nothing here.\n"}),
        )
        .await;
    api.t.clock.advance(jiff::SignedDuration::from_secs(60));
    let b = api
        .page(
            &api.tom,
            &space,
            "Beta",
            json!({"markdown": "The zebra crossing.\n"}),
        )
        .await;
    api.page(&api.tom, &team_id, "Alpha secret", json!({}))
        .await;
    let gone = api.page(&api.tom, &space, "Alpha gone", json!({})).await;
    let trashed = api
        .notes(
            &api.tom,
            "DELETE",
            NOTE,
            &format!("{NOTES}/{}", gone.body["key"].as_str().unwrap()),
            &[],
            None,
        )
        .await;
    assert_eq!(trashed.status, 204, "{}", show(&trashed));

    // Default order: most recently updated first; Ann cannot see the team space's page.
    let all = api.notes(&api.ann, "GET", NOTES, NOTES, &[], None).await;
    assert_eq!(all.status, 200, "{}", show(&all));
    assert_eq!(keys(&all), ["Beta", "Alpha plan"]);
    // Title search and body search through the free-text part of `q`.
    let by_title = api
        .notes(
            &api.ann,
            "GET",
            NOTES,
            &format!("{NOTES}?q=alpha"),
            &[],
            None,
        )
        .await;
    assert_eq!(keys(&by_title), ["Alpha plan"]);
    let by_body = api
        .notes(
            &api.ann,
            "GET",
            NOTES,
            &format!("{NOTES}?q=zebra"),
            &[],
            None,
        )
        .await;
    assert_eq!(keys(&by_body), ["Beta"]);
    // Field filters.
    let by_space = api
        .notes(
            &api.ann,
            "GET",
            NOTES,
            &format!("{NOTES}?q=space:{space}&sort=title&include_total=true"),
            &[],
            None,
        )
        .await;
    assert_eq!(keys(&by_space), ["Alpha plan", "Beta"]);
    assert_eq!(by_space.body["total"], 2);
    // The structured query, sorted and limited, with a cursor.
    let page_one = api
        .notes(
            &api.ann,
            "POST",
            QUERY,
            QUERY,
            &[],
            Some(json!({"sort": [{"field": "title", "dir": "asc"}], "limit": 1})),
        )
        .await;
    assert_eq!(page_one.status, 200, "{}", show(&page_one));
    assert_eq!(keys(&page_one), ["Alpha plan"]);
    let cursor = page_one.body["next_cursor"].as_str().unwrap().to_owned();
    let page_two = api
        .notes(
            &api.ann,
            "POST",
            QUERY,
            QUERY,
            &[],
            Some(json!({"sort": [{"field": "title", "dir": "asc"}], "limit": 1, "cursor": cursor})),
        )
        .await;
    assert_eq!(keys(&page_two), ["Beta"]);
    let bad = api
        .notes(
            &api.ann,
            "GET",
            NOTES,
            &format!("{NOTES}?q=nonsense_field:1"),
            &[],
            None,
        )
        .await;
    assert_eq!(bad.status, 400, "{}", show(&bad));
    let _ = (a, b);
}

/// `q=ref:N-1,N-2`, the read behind Recents: the pages the caller holds refs of, under her access.
/// A page she cannot read, another person's private page, a trashed page and a key that does not
/// exist are all just absent, and a page leaves the answer when she leaves its space.
#[tokio::test]
async fn a_list_by_ref_returns_only_the_pages_the_caller_can_read() {
    let api = Api::new().await;
    let key = |r: &Reply| r.body["key"].as_str().unwrap().to_owned();
    let space = api.workspace("Product").await;
    let team = api.create(&api.tom, "Team", "restricted").await;
    let team = team.body["id"].as_str().unwrap().to_owned();
    let toms = api
        .call(&api.tom, "GET", SPACES, SPACES, &[], None)
        .await
        .body["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["kind"] == "private")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let open = key(&api.page(&api.tom, &space, "Open", json!({})).await);
    let other = key(&api.page(&api.tom, &space, "Not asked for", json!({})).await);
    let gone = key(&api.page(&api.tom, &space, "Gone", json!({})).await);
    let secret = key(&api.page(&api.tom, &team, "Secret", json!({})).await);
    let diary = key(&api.page(&api.tom, &toms, "Diary", json!({})).await);
    let trashed = api
        .notes(
            &api.tom,
            "DELETE",
            NOTE,
            &format!("{NOTES}/{gone}"),
            &[],
            None,
        )
        .await;
    assert_eq!(trashed.status, 204, "{}", show(&trashed));

    let uri = format!("{NOTES}?q=ref:{open},{gone},{secret},{diary},N-99999&limit=50");
    let by_ref = async |who: &Browser| {
        let reply = api.notes(who, "GET", NOTES, &uri, &[], None).await;
        assert_eq!(reply.status, 200, "{}", show(&reply));
        let mut titles = keys(&reply);
        titles.sort();
        titles
    };
    assert_eq!(by_ref(&api.tom).await, ["Diary", "Open", "Secret"]);
    assert_eq!(by_ref(&api.ann).await, ["Open"]);

    // Ann joins the team and leaves it again.
    let joined = api.add_member(&api.tom, &team, ANN, "viewer").await;
    assert_eq!(joined.status, 201, "{}", show(&joined));
    assert_eq!(by_ref(&api.ann).await, ["Open", "Secret"]);
    let left = api
        .call(
            &api.tom,
            "DELETE",
            MEMBER,
            &format!("{SPACES}/{team}/members/{}", ANN.as_uuid()),
            &[],
            None,
        )
        .await;
    assert_eq!(left.status, 204, "{}", show(&left));
    assert_eq!(by_ref(&api.ann).await, ["Open"]);

    // One ref, and a ref of another kind.
    let one = api
        .notes(
            &api.ann,
            "GET",
            NOTES,
            &format!("{NOTES}?q=ref:{other}"),
            &[],
            None,
        )
        .await;
    assert_eq!(keys(&one), ["Not asked for"]);
    let wrong = api
        .notes(
            &api.ann,
            "GET",
            NOTES,
            &format!("{NOTES}?q=ref:T-1"),
            &[],
            None,
        )
        .await;
    assert_eq!(wrong.status, 400, "{}", show(&wrong));
}

#[tokio::test]
async fn tree_move_trash_and_restore_over_http() {
    let api = Api::new().await;
    let space = api.workspace("Product").await;
    let one = api.workspace("Second").await;
    let root = api.page(&api.tom, &space, "Root", json!({})).await;
    let rk = root.body["key"].as_str().unwrap().to_owned();
    let child = api
        .page(&api.tom, &space, "Child", json!({"parent": rk}))
        .await;
    let ck = child.body["key"].as_str().unwrap().to_owned();

    let tree = api
        .notes(
            &api.ann,
            "GET",
            TREE,
            &format!("{NOTES}/spaces/{space}/tree"),
            &[],
            None,
        )
        .await;
    assert_eq!(tree.status, 200, "{}", show(&tree));
    let items = tree.body["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["key"], rk);
    assert_eq!(items[0]["child_count"], 1);
    assert_eq!(items[1]["parent"], rk);

    // Move to another space (workspace to workspace needs no confirmation).
    let moved = api
        .notes(
            &api.tom,
            "POST",
            MOVE,
            &format!("{NOTES}/{rk}:move"),
            &[],
            Some(json!({"space_id": one, "parent": null})),
        )
        .await;
    assert_eq!(moved.status, 200, "{}", show(&moved));
    assert_eq!(moved.body["space"]["id"], one);
    // A cycle is a 422.
    let cycle = api
        .notes(
            &api.tom,
            "POST",
            MOVE,
            &format!("{NOTES}/{rk}:move"),
            &[],
            Some(json!({"parent": ck})),
        )
        .await;
    assert_eq!(
        (cycle.status, cycle.code()),
        (422, "validation_failed"),
        "{}",
        show(&cycle)
    );

    // Restricted target: 409 until confirmed.
    let team = api.create(&api.tom, "Team", "restricted").await;
    let team_id = team.body["id"].as_str().unwrap().to_owned();
    let conflict = api
        .notes(
            &api.tom,
            "POST",
            MOVE,
            &format!("{NOTES}/{rk}:move"),
            &[],
            Some(json!({"space_id": team_id})),
        )
        .await;
    assert_eq!(
        (conflict.status, conflict.code()),
        (409, "conflict"),
        "{}",
        show(&conflict)
    );
    let confirmed = api
        .notes(
            &api.tom,
            "POST",
            MOVE,
            &format!("{NOTES}/{rk}:move"),
            &[],
            Some(json!({"space_id": team_id, "confirm_visibility_change": true})),
        )
        .await;
    assert_eq!(confirmed.status, 200, "{}", show(&confirmed));
    assert_eq!(api.get(&api.ann, &ck).await.status, 404);

    // Trash, list the trash, restore.
    let trashed = api
        .notes(
            &api.tom,
            "DELETE",
            NOTE,
            &format!("{NOTES}/{rk}"),
            &[],
            None,
        )
        .await;
    assert_eq!(trashed.status, 204, "{}", show(&trashed));
    assert_eq!(api.get(&api.tom, &rk).await.status, 404);
    let list = api.notes(&api.tom, "GET", TRASH, TRASH, &[], None).await;
    assert_eq!(list.status, 200, "{}", show(&list));
    assert_eq!(list.body["items"][0]["key"], rk);
    assert_eq!(list.body["items"][0]["pages"], 2);
    let restored = api
        .notes(
            &api.tom,
            "POST",
            RESTORE,
            &format!("{NOTES}/{rk}:restore"),
            &[],
            None,
        )
        .await;
    assert_eq!(restored.status, 200, "{}", show(&restored));
    assert_eq!(restored.body["key"], rk);
    assert_eq!(api.get(&api.tom, &ck).await.status, 200);
    // A viewer-less outsider cannot trash it.
    let outsider = api
        .notes(
            &api.ann,
            "DELETE",
            NOTE,
            &format!("{NOTES}/{rk}"),
            &[],
            None,
        )
        .await;
    assert_eq!(outsider.status, 404, "{}", show(&outsider));
}

#[tokio::test]
async fn attach_and_detach_over_http() {
    let api = Api::new().await;
    let space = api.workspace("Product").await;
    let page = api.page(&api.tom, &space, "Page", json!({})).await;
    let target = api.page(&api.tom, &space, "Target", json!({})).await;
    let (pk, tk) = (
        page.body["key"].as_str().unwrap().to_owned(),
        target.body["key"].as_str().unwrap().to_owned(),
    );
    let attached = api
        .notes(
            &api.tom,
            "POST",
            ATTACH,
            &format!("{NOTES}/{pk}:attach"),
            &[],
            Some(json!({"target": tk})),
        )
        .await;
    assert_eq!(attached.status, 200, "{}", show(&attached));
    assert_eq!(attached.body["attached"][0]["ref"], tk);
    assert_eq!(attached.body["attached"][0]["title"], "Target");
    let bad = api
        .notes(
            &api.tom,
            "POST",
            ATTACH,
            &format!("{NOTES}/{pk}:attach"),
            &[],
            Some(json!({"target": "N-99999"})),
        )
        .await;
    assert_eq!(
        (bad.status, bad.code()),
        (422, "validation_failed"),
        "{}",
        show(&bad)
    );
    let detached = api
        .notes(
            &api.tom,
            "POST",
            DETACH,
            &format!("{NOTES}/{pk}:detach"),
            &[],
            Some(json!({"target": tk})),
        )
        .await;
    assert_eq!(detached.status, 200, "{}", show(&detached));
    assert!(detached.body["attached"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn a_replayed_create_with_the_same_idempotency_key_returns_the_original() {
    let api = Api::new().await;
    let space = api.workspace("Product").await;
    let send = || {
        api.notes(
            &api.tom,
            "POST",
            NOTES,
            NOTES,
            &[("idempotency-key", "fictional-page-1")],
            Some(json!({"space_id": space, "title": "Once"})),
        )
    };
    let first = send().await;
    let second = send().await;
    assert_eq!(first.status, 201, "{}", show(&first));
    assert_eq!(second.status, 201, "{}", show(&second));
    assert_eq!(second.body["key"], first.body["key"]);
    assert_eq!(second.body["id"], first.body["id"]);
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM notes.note WHERE title = 'Once'")
        .fetch_one(api.t.test.admin())
        .await
        .unwrap();
    assert_eq!(count, 1);
}

#[tokio::test]
async fn a_retry_with_the_same_key_replays_patch_move_restore_attach_and_detach() {
    let api = Api::new().await;
    let space = api.workspace("Product").await;
    let page = api.page(&api.tom, &space, "Moving", json!({})).await;
    let other = api.page(&api.tom, &space, "Other", json!({})).await;
    let key = page.body["key"].as_str().unwrap().to_owned();
    let other_key = other.body["key"].as_str().unwrap().to_owned();
    let version = page.body["version"].clone();

    // Each request is sent twice with one key: the second answer is the first, byte for byte.
    let twice = |method: &'static str,
                 template: &'static str,
                 uri: String,
                 key: &'static str,
                 body: Option<Value>| {
        let api = &api;
        async move {
            let send = || async {
                api.notes(
                    &api.tom,
                    method,
                    template,
                    &uri,
                    &[("idempotency-key", key)],
                    body.clone(),
                )
                .await
            };
            let first = send().await;
            let second = send().await;
            assert!(first.status < 300, "{template}: {}", show(&first));
            assert_eq!(second.status, first.status, "{template}: {}", show(&second));
            assert_eq!(second.body, first.body, "{template}");
        }
    };
    twice(
        "PATCH",
        NOTE,
        format!("{NOTES}/{key}"),
        "replay-patch",
        Some(json!({"title": "Renamed", "expected_version": version})),
    )
    .await;
    twice(
        "POST",
        MOVE,
        format!("{NOTES}/{key}:move"),
        "replay-move",
        Some(json!({"after": other_key})),
    )
    .await;
    twice(
        "POST",
        ATTACH,
        format!("{NOTES}/{key}:attach"),
        "replay-attach",
        Some(json!({"target": other_key})),
    )
    .await;
    twice(
        "POST",
        DETACH,
        format!("{NOTES}/{key}:detach"),
        "replay-detach",
        Some(json!({"target": other_key})),
    )
    .await;
    let gone = api
        .notes(
            &api.tom,
            "DELETE",
            NOTE,
            &format!("{NOTES}/{key}"),
            &[],
            None,
        )
        .await;
    assert_eq!(gone.status, 204, "{}", show(&gone));
    twice(
        "POST",
        RESTORE,
        format!("{NOTES}/{key}:restore"),
        "replay-restore",
        None,
    )
    .await;
}

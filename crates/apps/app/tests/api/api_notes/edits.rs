//! `POST /api/v1/notes/{key}:edit` through the assembled app (plan D13, WK2a H2): a person's
//! operations apply directly and the page, the `ETag` and the content move with them; problems
//! are problem documents with the operations' details. Runs with the adapter's own collaboration
//! runtime as leader.

use std::time::Duration;

use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::api_notes::client::{Api, Reply, show};
use crate::support::TOM;

const EDIT: &str = "/api/v1/notes/{key}:edit";
const CONTENT: &str = "/api/v1/notes/{key}/content";

pub(crate) struct Leading {
    pub(crate) api: Api,
    stop: CancellationToken,
}

impl Leading {
    pub(crate) async fn new() -> Self {
        let api = Api::new().await;
        let (_http, tasks) = crate::support::http_app_with_extensions(&api.t);
        let stop = CancellationToken::new();
        tokio::spawn(wrapt_app::supervise::supervise(
            stop.clone(),
            Duration::from_secs(5),
            tasks,
        ));
        Self { api, stop }
    }

    /// `:edit` as `who`, retrying while no leader has been elected yet (`503`).
    pub(crate) async fn edit(
        &self,
        who: &crate::api_notes::client::Browser,
        key: &str,
        body: Value,
        idem: &str,
    ) -> Reply {
        let uri = format!("/api/v1/notes/{key}:edit");
        for _ in 0..80 {
            let reply = self
                .api
                .call(
                    who,
                    "POST",
                    EDIT,
                    &uri,
                    &[("idempotency-key", idem)],
                    Some(body.clone()),
                )
                .await;
            if reply.status != 503 {
                return reply;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        panic!("no leader was elected");
    }

    async fn content(&self, who: &crate::api_notes::client::Browser, key: &str) -> Reply {
        self.api
            .call(
                who,
                "GET",
                CONTENT,
                &format!("/api/v1/notes/{key}/content"),
                &[],
                None,
            )
            .await
    }
}

impl Drop for Leading {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_persons_edit_applies_at_once_and_moves_the_page_and_its_etag() {
    let l = Leading::new().await;
    let api = &l.api;
    let space = api.space("Product").await;
    let page = api
        .new_page(&api.tom, &space, "Plan", "# Plan\n\nalpha\n\nbeta")
        .await;
    let key = page.body["key"].as_str().unwrap().to_owned();
    let before = l.content(&api.tom, &key).await;
    let reply = l
        .edit(
            &api.tom,
            &key,
            json!({"ops": [{"op": "str_replace", "old": "alpha", "new": "gamma"}]}),
            "e-1",
        )
        .await;
    assert_eq!(reply.status, 200, "{}", show(&reply));
    assert_eq!(reply.body["status"], "applied");
    assert_eq!(reply.body["summary"]["changed"], 1);
    assert!(reply.body["agent_edit_id"].is_null());
    let after = l.content(&api.tom, &key).await;
    assert!(after.body["body"].as_str().unwrap().contains("gamma"));
    assert!(after.body["doc_version"].as_i64() >= reply.body["doc_version"].as_i64());
    assert_ne!(after.header("etag"), before.header("etag"));
    // Someone else reads it too.
    let other = l.content(&api.maya, &key).await;
    assert!(other.body["body"].as_str().unwrap().contains("gamma"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn problems_are_422_with_each_operations_details_and_refusals_are_403_and_404() {
    let l = Leading::new().await;
    let api = &l.api;
    let space = api.space("Product").await;
    let page = api
        .new_page(&api.tom, &space, "Plan", "# Plan\n\nalpha\n\nbeta beta")
        .await;
    let key = page.body["key"].as_str().unwrap().to_owned();

    let missing = l
        .edit(
            &api.tom,
            &key,
            json!({"ops": [{"op": "str_replace", "old": "alfa", "new": "x"}]}),
            "p-1",
        )
        .await;
    assert_eq!(
        (missing.status, missing.code()),
        (422, "validation_failed"),
        "{}",
        show(&missing)
    );
    assert_eq!(missing.body["errors"][0]["pointer"], "/ops/0");
    assert_eq!(missing.body["errors"][0]["code"], "not_found");
    assert_eq!(missing.body["operations"][0]["index"], 0);
    assert!(
        missing.body["operations"][0]["closest"]
            .as_str()
            .unwrap()
            .contains("alpha")
    );

    let twice = l
        .edit(
            &api.tom,
            &key,
            json!({"ops": [{"op": "str_replace", "old": "beta", "new": "x"}]}),
            "p-2",
        )
        .await;
    assert_eq!(twice.status, 422, "{}", show(&twice));
    assert_eq!(twice.body["operations"][0]["code"], "ambiguous");
    assert!(
        !twice.body["operations"][0]["occurrences"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    // An unknown operation is a malformed body, not a server error.
    let bad = l
        .edit(&api.tom, &key, json!({"ops": [{"op": "shred"}]}), "p-3")
        .await;
    assert!(bad.status == 400 || bad.status == 422, "{}", show(&bad));

    // A person who cannot see the page gets 404; a viewer gets 403.
    let restricted = api
        .call(
            &api.maya,
            "POST",
            crate::api_notes::client::SPACES,
            crate::api_notes::client::SPACES,
            &[],
            Some(json!({"name": "Secret", "kind": "restricted"})),
        )
        .await;
    assert_eq!(restricted.status, 201, "{}", show(&restricted));
    let secret = restricted.body["id"].as_str().unwrap().to_owned();
    let hidden = api.new_page(&api.maya, &secret, "Hidden", "text").await;
    let hidden_key = hidden.body["key"].as_str().unwrap().to_owned();
    let nobody = l
        .edit(
            &api.tom,
            &hidden_key,
            json!({"ops": [{"op": "append", "markdown": "x"}]}),
            "p-4",
        )
        .await;
    assert_eq!(nobody.status, 404, "{}", show(&nobody));
    let added = api.add_member(&api.maya, &secret, TOM, "viewer").await;
    assert_eq!(added.status, 201, "{}", show(&added));
    let viewer = l
        .edit(
            &api.tom,
            &hidden_key,
            json!({"ops": [{"op": "append", "markdown": "x"}]}),
            "p-5",
        )
        .await;
    assert_eq!(
        (viewer.status, viewer.code()),
        (403, "forbidden"),
        "{}",
        show(&viewer)
    );
}

// ------------------------------------------------------------------- revert and list (H4)

mod revert {
    use serde_json::{Value, json};
    use uuid::Uuid;

    use crate::api_notes::client::{Browser, Reply, show};
    use crate::api_notes::proposals::{DIRECT, World, replace};
    use crate::support::TOM;

    const EDITS: &str = "/api/v1/notes/{key}/edits";
    const REVERT: &str = "/api/v1/notes/{key}/edits/{edit_id}:revert";

    impl World {
        async fn edits(&self, who: &Browser, key: &str, query: &str) -> Reply {
            self.api
                .call(
                    who,
                    "GET",
                    EDITS,
                    &format!("/api/v1/notes/{key}/edits{query}"),
                    &[],
                    None,
                )
                .await
        }

        async fn revert(&self, who: &Browser, key: &str, edit: &str, idem: &str) -> Reply {
            self.api
                .call(
                    who,
                    "POST",
                    REVERT,
                    &format!("/api/v1/notes/{key}/edits/{edit}:revert"),
                    &[("idempotency-key", idem)],
                    None,
                )
                .await
        }

        /// A direct agent edit of `ops`; the record's id.
        async fn direct(&self, key: &str, ops: Value) -> String {
            let applied = self.agent_edit(DIRECT, key, json!({"ops": ops})).await;
            assert_eq!(applied.status, 200, "{}", show(&applied));
            applied.body["agent_edit_id"].as_str().unwrap().to_owned()
        }
    }

    fn fresh() -> String {
        Uuid::now_v7().to_string()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_direct_agent_edit_is_listed_and_one_request_reverts_it() {
        let w = World::new().await;
        let key = w.page(Some("direct"), "# Plan\n\nalpha\n\nbeta").await;
        let edit = w.direct(&key, replace("alpha", "gamma")).await;
        assert!(w.body(&key).await.contains("gamma"));

        let listed = w.edits(&w.api.maya, &key, "").await;
        assert_eq!(listed.status, 200, "{}", show(&listed));
        let item = &listed.body["items"][0];
        assert_eq!(item["id"], edit.as_str());
        assert_eq!(item["source_ref"], "TH-1");
        assert_eq!(item["on_behalf_of"], json!(TOM.as_uuid()));
        assert_eq!(item["summary"]["changed"], 1);
        assert_eq!(item["revertable"], true);
        assert!(item["reverted_at"].is_null() && item["proposal"].is_null());

        let idem = fresh();
        let reverted = w.revert(&w.api.maya, &key, &edit, &idem).await;
        assert_eq!(reverted.status, 200, "{}", show(&reverted));
        assert_eq!(reverted.body["reverted"], 1);
        assert_eq!(reverted.body["conflicts"], json!([]));
        let body = w.body(&key).await;
        assert!(body.contains("alpha") && !body.contains("gamma"), "{body}");

        // A retry with the same key returns the first answer; a new key finds it reverted.
        let replay = w.revert(&w.api.maya, &key, &edit, &idem).await;
        assert_eq!(replay.status, 200, "{}", show(&replay));
        assert_eq!(replay.body, reverted.body);
        let second = w.revert(&w.api.maya, &key, &edit, &fresh()).await;
        assert_eq!(
            (second.status, second.code()),
            (409, "conflict"),
            "{}",
            show(&second)
        );

        let after = w.edits(&w.api.maya, &key, "").await;
        let item = &after.body["items"][0];
        assert!(item["reverted_at"].is_string());
        assert_eq!(item["revertable"], false);
        assert_eq!(w.agent_edits().await[0]["reverted_by"], json!(w.maya_id()));

        let unknown = w.revert(&w.api.maya, &key, &fresh(), &fresh()).await;
        assert_eq!(unknown.status, 404, "{}", show(&unknown));
        let garbage = w.revert(&w.api.maya, &key, "not-an-id", &fresh()).await;
        assert_eq!(garbage.status, 404, "{}", show(&garbage));
        let other = w.page(None, "# Other\n\nzeta").await;
        let foreign = w.revert(&w.api.maya, &other, &edit, &fresh()).await;
        assert_eq!(foreign.status, 404, "{}", show(&foreign));
    }

    impl World {
        fn maya_id(&self) -> Value {
            json!(crate::support::MAYA.as_uuid())
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_later_change_makes_the_revert_partial_and_the_list_is_bounded_newest_first() {
        let w = World::new().await;
        let key = w.page(Some("direct"), "# Plan\n\nalpha\n\nbeta").await;
        let both = [
            json!({"op": "str_replace", "old": "alpha", "new": "gamma"}),
            json!({"op": "str_replace", "old": "beta", "new": "delta"}),
        ];
        let first = w.direct(&key, json!(both)).await;
        let second = w.direct(&key, replace("# Plan", "# Plan B")).await;
        let changed = w.person_edit(&key, replace("gamma", "omega")).await;
        assert_eq!(changed.status, 200, "{}", show(&changed));

        let reverted = w.revert(&w.api.tom, &key, &first, &fresh()).await;
        assert_eq!(reverted.status, 200, "{}", show(&reverted));
        assert_eq!(reverted.body["reverted"], 1);
        let conflicts = reverted.body["conflicts"].as_array().unwrap();
        assert_eq!(conflicts.len(), 1, "{}", show(&reverted));
        assert!(conflicts[0]["markdown"].as_str().unwrap().contains("omega"));
        assert!(conflicts[0]["block_id"].is_string());
        let body = w.body(&key).await;
        assert!(body.contains("omega") && body.contains("beta"), "{body}");
        assert!(!body.contains("delta"), "{body}");

        let listed = w.edits(&w.api.tom, &key, "").await;
        let ids: Vec<&str> = listed.body["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, vec![second.as_str(), first.as_str()]);
        let one = w.edits(&w.api.tom, &key, "?limit=1").await;
        assert_eq!(one.body["items"].as_array().unwrap().len(), 1);
        assert_eq!(one.body["items"][0]["id"], second.as_str());
        let zero = w.edits(&w.api.tom, &key, "?limit=0").await;
        assert_eq!(
            (zero.status, zero.code()),
            (422, "validation_failed"),
            "{}",
            show(&zero)
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_edit_that_came_through_a_proposal_names_it_and_reverts_through_the_review() {
        let w = World::new().await;
        let key = w.page(Some("review"), "# Plan\n\nalpha\n\nbeta").await;
        let proposed = w
            .agent_edit(DIRECT, &key, json!({"ops": replace("alpha", "gamma")}))
            .await;
        let pc = proposed.body["proposal"].as_str().unwrap().to_owned();
        assert_eq!(w.decide(&w.api.tom, &pc, "approve").await.status, 200);

        let listed = w.edits(&w.api.tom, &key, "").await;
        let item = &listed.body["items"][0];
        assert_eq!(item["proposal"], pc.as_str());
        assert_eq!(item["revertable"], false);
        let edit = item["id"].as_str().unwrap().to_owned();
        let refused = w.revert(&w.api.tom, &key, &edit, &fresh()).await;
        assert_eq!(
            (refused.status, refused.code()),
            (409, "conflict"),
            "{}",
            show(&refused)
        );
        assert!(
            refused.body["detail"].as_str().unwrap().contains(&pc),
            "{}",
            show(&refused)
        );
        assert!(w.body(&key).await.contains("gamma"));
        assert!(w.agent_edits().await[0]["reverted_at"].is_null());

        let reverted = w.decide(&w.api.tom, &pc, "revert").await;
        assert_eq!(reverted.status, 200, "{}", show(&reverted));
        assert!(w.body(&key).await.contains("alpha"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn only_writers_revert_readers_see_the_list_and_others_see_nothing() {
        let w = World::with_team().await;
        let key = w.page_in(&w.team, Some("direct"), "# Plan\n\nalpha").await;
        let edit = w.direct(&key, replace("alpha", "gamma")).await;
        let ann = &w.api.ann;
        let gus = &w.api.gus;

        // A viewer reads the list, but nothing is revertable for them.
        for reader in [ann] {
            let listed = w.edits(reader, &key, "").await;
            assert_eq!(listed.status, 200, "{}", show(&listed));
            assert_eq!(listed.body["items"][0]["revertable"], false);
            let refused = w.revert(reader, &key, &edit, &fresh()).await;
            assert_eq!(
                (refused.status, refused.code()),
                (403, "forbidden"),
                "{}",
                show(&refused)
            );
        }
        // Not a member: the page does not exist for them.
        for stranger in [gus, &w.api.maya] {
            let hidden = w.edits(stranger, &key, "").await;
            assert_eq!(hidden.status, 404, "{}", show(&hidden));
            let hidden = w.revert(stranger, &key, &edit, &fresh()).await;
            assert_eq!(hidden.status, 404, "{}", show(&hidden));
        }

        // An agent reads the list; the list's human revert affordance stays off.
        let listed = w
            .as_agent(DIRECT, "GET", &format!("/api/v1/notes/{key}/edits"), None)
            .await;
        assert_eq!(listed.status, 200, "{}", show(&listed));
        assert_eq!(listed.body["items"][0]["revertable"], false);
        assert!(w.body(&key).await.contains("gamma"));

        // The administrator reverts.
        let done = w.revert(&w.api.tom, &key, &edit, &fresh()).await;
        assert_eq!(done.status, 200, "{}", show(&done));
        assert!(w.body(&key).await.contains("alpha"));

        // MCP2 D5/R2 lets an agent revert an edit from its own source directly.
        let own = w.direct(&key, replace("alpha", "delta")).await;
        let uri = format!("/api/v1/notes/{key}/edits/{own}:revert");
        let agent = w.as_agent(DIRECT, "POST", &uri, None).await;
        assert_eq!(agent.status, 200, "{}", show(&agent));
        assert_eq!(agent.body["reverted"], 1);
        assert!(w.body(&key).await.contains("alpha"));
    }
}

// ------------------------------------------------------------------- idempotent replay

mod replay {
    use serde_json::json;

    use crate::api_notes::client::show;
    use crate::api_notes::proposals::{DIRECT, World, replace};

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_retried_edit_with_the_same_key_replays_its_first_answer() {
        let w = World::new().await;
        let key = w.page(Some("direct"), "# Plan\n\nalpha\n\nbeta").await;
        let uri = format!("/api/v1/notes/{key}:edit");
        let body = json!({"ops": replace("alpha", "gamma")});

        // A person.
        let mut replies = Vec::new();
        for _ in 0..2 {
            replies.push(
                w.api
                    .call(
                        &w.api.tom,
                        "POST",
                        "/api/v1/notes/{key}:edit",
                        &uri,
                        &[("idempotency-key", "same-key-1")],
                        Some(body.clone()),
                    )
                    .await,
            );
        }
        assert_eq!(replies[0].status, 200, "{}", show(&replies[0]));
        assert_eq!(replies[1].status, 200, "{}", show(&replies[1]));
        assert_eq!(replies[1].body, replies[0].body);
        assert_eq!(w.body(&key).await.matches("gamma").count(), 1);

        // An agent, on a text the person's edit left alone.
        let body = json!({"ops": replace("beta", "delta")});
        let first = w
            .agent_edit_keyed(DIRECT, &key, body.clone(), "same-key-2")
            .await;
        assert_eq!(first.status, 200, "{}", show(&first));
        let again = w.agent_edit_keyed(DIRECT, &key, body, "same-key-2").await;
        assert_eq!(again.status, 200, "{}", show(&again));
        assert_eq!(again.body, first.body);
        assert_eq!(w.body(&key).await.matches("delta").count(), 1);
        assert_eq!(w.agent_edits().await.len(), 1, "one record for the retry");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_retried_proposed_edit_replays_its_proposal() {
        let w = World::new().await;
        let key = w.page(Some("review"), "# Plan\n\nalpha").await;
        let first = w
            .agent_edit_keyed(
                DIRECT,
                &key,
                json!({"ops": replace("alpha", "gamma")}),
                "same-key-3",
            )
            .await;
        assert_eq!(first.status, 202, "{}", show(&first));
        let again = w
            .agent_edit_keyed(
                DIRECT,
                &key,
                json!({"ops": replace("alpha", "gamma")}),
                "same-key-3",
            )
            .await;
        assert_eq!(again.status, 202, "{}", show(&again));
        assert_eq!(again.body, first.body);
    }
}

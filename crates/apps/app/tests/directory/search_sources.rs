//! Search finds a contact for whoever may open it (ADR-0126 sections 9 and 12): each document
//! names the plugins that open it, and what only the CRM knows about a contact stays in documents
//! that only the CRM opens. Needs `WRAPT_TEST_DATABASE_URL`. Fictional data only.

use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use wrapt_core::principal::Role;
use wrapt_plugins_api::{PluginState, PluginsService as _};
use wrapt_search::{BackfillMode, KindOutcome};

use crate::entity_sources::as_plugin;
use crate::merge::{force_state, world_with_files};
use crate::merge_plugins::key_of;
use crate::peek::{Peek, peek_for, peek_world};
use crate::support::{self, MAYA, TOM, body_json, send};

const PII: &str = "dc:crm.pii";

fn uri(q: &str) -> String {
    let q = q.replace(' ', "%20").replace('@', "%40");
    format!("/api/v1/search?q={q}&mode=lexical&group=none&limit=100")
}

fn items(body: &Value) -> Vec<Value> {
    body["groups"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|g| g["items"].as_array().unwrap().clone())
        .collect()
}

impl Peek {
    async fn hits(&self, token: &str, q: &str) -> Vec<Value> {
        let (status, body) = self.get(token, &uri(q)).await;
        assert_eq!(status, 200, "{body}");
        items(&body)
    }

    /// The keys `token` finds for `q`, sorted.
    async fn found(&self, token: &str, q: &str) -> Vec<String> {
        let mut keys: Vec<String> = self
            .hits(token, q)
            .await
            .iter()
            .map(|h| h["ref"].as_str().unwrap().to_owned())
            .collect();
        keys.sort();
        keys
    }

    async fn reader(&self, scopes: &[&str]) -> String {
        self.token(TOM, Role::Member, &[&["search:read"], scopes].concat())
            .await
    }

    /// The copy of the CRM's rows into the Directory, which the listing for the index waits for.
    pub(crate) async fn copied(&self) {
        wrapt_app::modules::crm::directory_backfill(&self.w.t.app.platform)
            .run(&self.w.cx, 7, || false)
            .await
            .unwrap();
    }

    /// One run of the index backfill over people and companies.
    pub(crate) async fn reindex(&self) {
        let p = &self.w.t.app.platform;
        for kind in ["person", "company"] {
            let provider = p.search_providers.by_kind(kind).unwrap();
            let done = wrapt_search::run_kind(
                &p.search_providers.indexer(&p.db),
                &self.w.cx,
                provider.as_ref(),
                kind,
                BackfillMode::Full,
                Uuid::now_v7(),
                &CancellationToken::new(),
            )
            .await
            .unwrap();
            assert!(matches!(done, KindOutcome::Completed { .. }), "{done:?}");
        }
    }
}

/// Three people of one name: the CRM's, Web's and one both know.
async fn three(p: &Peek) -> [(String, Uuid); 3] {
    let ada = p.w.person("Ada Zephyr", "ada@crm.example").await;
    let wes =
        p.w.web_person("web-analytics", "quince.44@orchard.example")
            .await;
    // A record a creation source made: the CRM leaves it alone.
    sqlx::query(
        "UPDATE directory.person SET display_name = 'Wes Zephyr', \
         creation_source = 'web-analytics.identified_visitors' WHERE id = $1",
    )
    .bind(wes)
    .execute(p.w.t.test.admin())
    .await
    .unwrap();
    let bea = p.w.person("Bea Zephyr", "bea@both.example").await;
    p.states(bea.1, "web-analytics", None).await;
    p.w.drain().await;
    [ada, (key_of(&p.w, wes).await, wes), bea]
}

/// Each reader finds the contacts of the plugins they read, while those are on.
#[tokio::test]
async fn a_contact_is_found_through_the_plugins_that_know_it() {
    let p = peek_world().await;
    let [(ada, _), (wes, _), (bea, _)] = three(&p).await;
    let crm = p.reader(&["crm:read", PII]).await;
    let web = p.reader(&["web:read", PII]).await;
    let blind = p.reader(&["web:read"]).await;
    let tasks = p.reader(&["tasks:read", PII]).await;
    let both = p.reader(&["crm:read", "web:read", PII]).await;
    let none: [String; 0] = [];

    assert_eq!(p.found(&crm, "zephyr").await, [ada.clone(), bea.clone()]);
    assert_eq!(p.found(&web, "zephyr").await, [wes.clone(), bea.clone()]);
    assert_eq!(p.found(&both, "zephyr").await.len(), 3);
    for reader in [&blind, &tasks] {
        assert_eq!(p.found(reader, "zephyr").await, none);
    }
    assert_eq!(
        p.found(&web, "quince.44@orchard.example").await,
        std::slice::from_ref(&wes)
    );
    assert_eq!(p.hits(&web, &bea).await[0]["ref"], json!(bea));

    force_state(&p.w.t, "crm", PluginState::Disabled).await;
    assert_eq!(p.found(&crm, "zephyr").await, none);
    assert_eq!(p.found(&web, "zephyr").await, [wes.clone(), bea.clone()]);
    force_state(&p.w.t, "crm", PluginState::Enabled).await;
    force_state(&p.w.t, "web-analytics", PluginState::Disabled).await;
    assert_eq!(p.found(&crm, "zephyr").await, [ada, bea]);
    assert_eq!(p.found(&web, "zephyr").await, none);
}

/// An identifier of a plugin's own kind protects itself with its class and does not open the name:
/// its value is no statement of who the contact is. The contact's own answer, a reference to it and
/// the search agree.
#[tokio::test]
async fn an_identifier_of_a_plugins_own_kind_does_not_open_the_name() {
    let p = peek_world().await;
    let (key, id) = p.w.person("Ada Zephyr", "ada@crm.example").await;
    let place = wrapt_directory_api::PlaceIdentifier {
        kind: "analytics.user".to_owned(),
        value: "toucan:u_1".to_owned(),
        from: None,
        to: Some(id),
        method: wrapt_directory_api::AssertionMethod::EmailExact,
        confidence: None,
    };
    as_plugin(&p.w, "analytics", async |writer, tx| {
        writer.place_identifiers(tx, &[place]).await.unwrap();
    })
    .await;
    p.w.drain().await;
    p.copied().await;
    p.reindex().await;
    force_state(&p.w.t, "crm", PluginState::Disabled).await;
    let user_id = "dc:analytics.pii";
    for module in ["web:read", "product:read"] {
        for (classes, opens, id_shown) in [
            (&[user_id][..], false, false),
            (&[PII][..], true, false),
            (&[user_id, PII][..], true, true),
        ] {
            let case = format!("{module} {classes:?}");
            let reader = p.reader(&[&[module], classes].concat()).await;
            let (status, body) = p.get(&reader, &format!("/api/v1/refs/{key}")).await;
            assert_eq!(status, 200, "{case}: {body}");
            assert_eq!(body["ref"], json!(key), "{case}");
            let (state, title) = if opens {
                ("active", json!("Ada Zephyr"))
            } else {
                ("restricted", Value::Null)
            };
            assert_eq!(
                (&body["state"], &body["title"]),
                (&json!(state), &title),
                "{case}"
            );
            let found = p.found(&reader, "zephyr").await;
            assert_eq!(found == [key.clone()], opens, "{case}: {found:?}");
            let (status, body) = p.get(&reader, &format!("/api/v1/directory/{key}")).await;
            assert_eq!(status, if opens { 200 } else { 404 }, "{case}: {body}");
            if opens {
                assert_eq!(body["name"], "Ada Zephyr", "{case}");
            }
            assert_eq!(body.to_string().contains("u_1"), id_shown, "{case}: {body}");
        }
    }
}

/// What only the CRM knows about a contact (a role, an account's stage, its addresses) is in no
/// document a reader without the CRM finds.
#[tokio::test]
async fn crm_facts_never_reach_a_reader_without_the_crm() {
    let p = peek_world().await;
    let (key, id) = p.w.person("Bea Zephyr", "quill77@crmonly.example").await;
    let (company, company_id) = p.w.company("Zephyr Works", "harbour-lane.example").await;
    p.states(id, "web-analytics", None).await;
    p.states(company_id, "web-analytics", None).await;
    // Web states an address and a domain of its own instead of the CRM's.
    for (entity, kind, value) in [
        (id, "email", "wz@visit.example"),
        (company_id, "domain", "moonsite.example"),
    ] {
        p.only_web(entity, kind, value).await;
    }
    sqlx::query(
        "UPDATE crm.person SET title = 'Head of Secrets', updated_at = now() WHERE id = $1",
    )
    .bind(id)
    .execute(p.w.t.test.admin())
    .await
    .unwrap();
    p.w.drain().await;
    p.copied().await;
    p.reindex().await;

    let web = p.reader(&["web:read", PII]).await;
    let crm = p.reader(&["crm:read", PII]).await;
    let hits = p.hits(&web, "zephyr").await;
    let mut seen: Vec<(&str, &str)> = hits
        .iter()
        .map(|h| (h["ref"].as_str().unwrap(), h["title"].as_str().unwrap()))
        .collect();
    seen.sort_unstable();
    assert_eq!(
        seen,
        [(company.as_str(), "Zephyr Works"), (&key, "Bea Zephyr")]
    );
    assert!(hits.iter().all(|h| h["subtitle"].is_null()), "{hits:?}");
    for q in ["quill77@crmonly.example", "harbour-lane.example", "secrets"] {
        assert!(p.found(&web, q).await.is_empty(), "{q}");
    }
    for (reader, q, wanted) in [
        (&crm, "quill77@crmonly.example", &key),
        (&crm, "harbour-lane.example", &company),
        (&web, "wz@visit.example", &key),
        (&web, "moonsite.example", &company),
    ] {
        assert_eq!(p.hits(reader, q).await[0]["ref"], json!(wanted), "{q}");
    }
    // A reader of both sees one result, with what the CRM adds.
    let all = p.reader(&["crm:read", "web:read", PII]).await;
    let hits = p.hits(&all, "bea zephyr").await;
    let of_bea: Vec<&Value> = hits.iter().filter(|h| h["ref"] == json!(key)).collect();
    assert_eq!(of_bea.len(), 1);
    assert_eq!(of_bea[0]["subtitle"], "Head of Secrets");
}

impl Peek {
    /// Replaces what Web states about `entity` with `value`.
    async fn only_web(&self, entity: Uuid, kind: &str, value: &str) {
        let db = self.w.t.test.admin();
        sqlx::query(
            "DELETE FROM directory.identifier_assertion a USING directory.identifier i \
             WHERE i.id = a.identifier_id AND i.entity_id = $1 \
               AND a.source_plugin = 'web-analytics'",
        )
        .bind(entity)
        .execute(db)
        .await
        .unwrap();
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO directory.identifier (id, project_id, kind, value_norm, entity_id) \
             SELECT $1, project_id, $2, $3, $4 FROM directory.identifier \
             WHERE entity_id = $4 LIMIT 1",
        )
        .bind(id)
        .bind(kind)
        .bind(value)
        .bind(entity)
        .execute(db)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO directory.identifier_assertion (id, identifier_id, project_id, \
             source_plugin, method) SELECT $1, id, project_id, 'web-analytics', 'form' \
             FROM directory.identifier WHERE id = $2",
        )
        .bind(Uuid::now_v7())
        .bind(id)
        .execute(db)
        .await
        .unwrap();
    }
}

/// A contact no plugin knows any more: administrators find it in their own session, by name and
/// key, and nobody else does.
#[tokio::test]
async fn a_contact_without_a_source_is_found_by_administrators_only() {
    let p = peek_world().await;
    let (key, id) = p.w.person("Zoe Zephyr", "zoe@gone.example").await;
    sqlx::query("UPDATE directory.person SET sources = '{}' WHERE id = $1")
        .bind(id)
        .execute(p.w.t.test.admin())
        .await
        .unwrap();
    wrapt_app::modules::directory::openers::compare(&p.w.t.app.platform)
        .await
        .unwrap();
    p.w.drain().await;
    let all = ["crm:read", "web:read", "search:read", "harness:admin", PII];
    for token in [
        p.token(MAYA, Role::Admin, &all).await,
        p.reader(&all[..3]).await,
    ] {
        assert!(p.found(&token, "zephyr").await.is_empty());
    }
    let session = async |user, q: &str| {
        let cookie = support::sign_in(&p.app, user).await;
        let response = send(&p.app, support::get_with(&uri(q), &cookie), None).await;
        assert_eq!(response.status().as_u16(), 200);
        items(&body_json(response).await)
    };
    let hits = session(MAYA, "zephyr").await;
    assert_eq!(hits.len(), 1, "{hits:?}");
    assert_eq!(hits[0]["ref"], json!(key));
    assert!(session(MAYA, "zoe@gone.example").await.is_empty());
    assert!(session(TOM, "zephyr").await.is_empty());
}

/// After the CRM's data is deleted, the next index run brings back what other plugins know.
#[tokio::test]
async fn a_purge_of_the_crm_leaves_what_others_know() {
    let p = peek_for(world_with_files().await).await;
    let [_, (wes, _), (bea, _)] = three(&p).await;
    p.copied().await;
    p.reindex().await;
    force_state(&p.w.t, "crm", PluginState::Maintenance).await;
    p.w.t
        .app
        .platform
        .plugins
        .purge(&p.w.admin, "crm", "crm")
        .await
        .unwrap();
    let left: Vec<String> = sqlx::query_scalar(
        "SELECT kind FROM search.backfill WHERE completed_at IS NULL AND run_id IS NULL",
    )
    .fetch_all(p.w.t.test.admin())
    .await
    .unwrap();
    p.w.drain().await;
    p.reindex().await;
    let web = p.reader(&["web:read", PII]).await;
    assert_eq!(p.found(&web, "zephyr").await, [wes, bea]);
    let of_crm = "SELECT count(*) FROM search.document WHERE array_to_string(openers, ' ') LIKE \
                  '%crm/crm/%' OR module = 'crm'";
    assert_eq!(p.w.count(of_crm).await, 0);
    assert!(left.contains(&"person".to_owned()), "{left:?}");
}

/// A document an older release wrote names nobody: it follows the CRM's rule, and the release
/// that adds the column has both kinds indexed again.
#[tokio::test]
async fn a_document_that_was_not_told_follows_the_crm() {
    let p = peek_world().await;
    let [(ada, _), _, (bea, _)] = three(&p).await;
    sqlx::query("DELETE FROM search.document WHERE plain")
        .execute(p.w.t.test.admin())
        .await
        .unwrap();
    sqlx::query("UPDATE search.document SET openers = NULL")
        .execute(p.w.t.test.admin())
        .await
        .unwrap();
    let crm = p.reader(&["crm:read", PII]).await;
    let web = p.reader(&["web:read", PII]).await;
    assert_eq!(p.found(&crm, "zephyr").await, [ada, bea]);
    assert!(p.found(&web, "zephyr").await.is_empty());
    p.copied().await;
    force_state(&p.w.t, "crm", PluginState::Disabled).await;
    assert!(p.found(&crm, "zephyr").await.is_empty());
    p.reindex().await;
    assert_eq!(p.found(&web, "zephyr").await.len(), 2);
}

//! The Directory's peek over REST (ADR-0126 sections 8, 9 and 13, plan DR5c part 2): the screen of
//! a person or an organization with what each plugin asserts, the values a reader may not see
//! left out, the merges with their undo window, and the duplicate candidates (admins only).
//! Needs `WRAPT_TEST_DATABASE_URL`.

use axum::body::Body;
use axum::http::{Request, header};
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::principal::{DataClass, Role};
use wrapt_http::HttpApp;
use wrapt_identity::{CreatePat, GrantTarget};
use wrapt_plugins_api::PluginState;
use wrapt_projects_api::DEFAULT_PROJECT_ID;

use crate::merge::{W, force_state, world};
use crate::merge_plugins::key_of;
use crate::support::{self, MAYA, TOM, body_json, send};

/// A world with the app's HTTP side and the fixture people holding the personal-data classes (a
/// token narrows them by its `dc:` scopes).
pub(crate) struct Peek {
    pub(crate) w: W,
    pub(crate) app: HttpApp,
}

pub(crate) async fn peek_world() -> Peek {
    peek_for(world().await).await
}

/// As [`peek_world`], over an already built world.
pub(crate) async fn peek_for(w: W) -> Peek {
    let app = support::http_app(&w.t);
    let cx = support::session_cx(&w.t, MAYA, Role::Admin, 60);
    for user in [MAYA, TOM] {
        for class in [
            DataClass::CrmPii,
            DataClass::AnalyticsPii,
            DataClass::Revenue,
        ] {
            w.t.app
                .platform
                .identity
                .grant_data_class(&cx, GrantTarget::User(user), class, "fixture", None)
                .await
                .unwrap();
        }
    }
    Peek { w, app }
}

impl Peek {
    /// A session context of `user`, signed in a minute ago at the platform's own clock (a world
    /// with a file store runs on the system clock, so a token made at the test clock would
    /// already be expired).
    fn session(&self, user: wrapt_core::id::UserId, role: Role) -> wrapt_core::Ctx {
        let clock = self.w.t.app.platform.clock.clone();
        let at = wrapt_core::time::Timestamp::from_jiff(
            clock
                .now()
                .as_jiff()
                .checked_sub(jiff::SignedDuration::from_secs(60))
                .unwrap(),
        );
        let principal = wrapt_core::principal::Principal::new(
            user,
            role,
            wrapt_core::principal::PrincipalKind::Session,
        )
        .with_auth_time(at);
        wrapt_core::Ctx::builder(wrapt_core::Actor::User { user_id: user }, principal, clock)
            .build()
            .unwrap()
    }

    /// A personal access token of `user` with `scopes`.
    pub(crate) async fn token(
        &self,
        user: wrapt_core::id::UserId,
        role: Role,
        scopes: &[&str],
    ) -> String {
        self.w
            .t
            .app
            .platform
            .identity
            .tokens()
            .create(
                &self.session(user, role),
                CreatePat {
                    name: "peek tests".to_owned(),
                    scopes: Some(scopes.iter().map(|s| s.parse().unwrap()).collect()),
                    expires_in_days: Some(1),
                },
            )
            .await
            .unwrap()
            .token
    }

    /// An administrator who reads the three personal-data classes and administers the CRM module
    /// (the module-level rule of a merge, which `can_merge` follows).
    pub(crate) async fn admin(&self) -> String {
        self.token(
            MAYA,
            Role::Admin,
            &[
                "crm:read",
                "crm:admin",
                "harness:admin",
                "dc:crm.pii",
                "dc:analytics.pii",
                "dc:revenue",
            ],
        )
        .await
    }

    /// A member holding exactly `classes`.
    pub(crate) async fn member(&self, classes: &[&str]) -> String {
        let mut scopes = vec!["crm:read".to_owned()];
        scopes.extend(classes.iter().map(|c| format!("dc:{c}")));
        let scopes: Vec<&str> = scopes.iter().map(String::as_str).collect();
        self.token(TOM, Role::Member, &scopes).await
    }

    pub(crate) async fn get(&self, token: &str, path: &str) -> (u16, Value) {
        let request = Request::builder()
            .uri(path)
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap();
        let response = send(&self.app, request, None).await;
        (response.status().as_u16(), body_json(response).await)
    }

    /// The peek of `reference`, which must answer 200.
    pub(crate) async fn ok(&self, token: &str, reference: &str) -> Value {
        let (status, body) = self
            .get(token, &format!("/api/v1/directory/{reference}"))
            .await;
        assert_eq!(status, 200, "{reference}: {body}");
        body
    }

    /// An identifier on `entity` with one current assertion.
    async fn identifier(
        &self,
        entity: Uuid,
        value: &str,
        plugin: &str,
        class: Option<&str>,
        primary: bool,
    ) -> Uuid {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO directory.identifier (id, project_id, kind, value_norm, entity_id, \
             is_primary) VALUES ($1, $2, 'email', $3, $4, $5)",
        )
        .bind(id)
        .bind(DEFAULT_PROJECT_ID)
        .bind(value)
        .bind(entity)
        .bind(primary)
        .execute(self.w.t.test.admin())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO directory.identifier_assertion (id, identifier_id, project_id, \
             source_plugin, method, data_class) VALUES ($1, $2, $3, $4, 'form', $5)",
        )
        .bind(Uuid::now_v7())
        .bind(id)
        .bind(DEFAULT_PROJECT_ID)
        .bind(plugin)
        .bind(class)
        .execute(self.w.t.test.admin())
        .await
        .unwrap();
        id
    }

    /// Makes every current assertion on `entity` carry the data class `class`.
    async fn classify(&self, entity: Uuid, class: &str) {
        for sql in [
            "UPDATE directory.identifier_assertion a SET data_class = $2 FROM directory.identifier i \
             WHERE i.id = a.identifier_id AND i.entity_id = $1 AND a.valid_to IS NULL",
            "UPDATE directory.relation_assertion a SET data_class = $2 FROM directory.relation r \
             WHERE r.id = a.relation_id AND (r.from_id = $1 OR r.to_id = $1) AND a.valid_to IS NULL",
        ] {
            sqlx::query(sql)
                .bind(entity)
                .bind(class)
                .execute(self.w.t.test.admin())
                .await
                .unwrap();
        }
    }

    /// `plugin` states every address and domain of `entity` too, under `class`.
    pub(crate) async fn states(&self, entity: Uuid, plugin: &str, class: Option<&str>) {
        sqlx::query(
            "INSERT INTO directory.identifier_assertion (id, identifier_id, project_id, \
             source_plugin, method, data_class) \
             SELECT gen_random_uuid(), id, project_id, $2, 'form', $3 FROM directory.identifier \
             WHERE entity_id = $1 AND valid_to IS NULL",
        )
        .bind(entity)
        .bind(plugin)
        .bind(class)
        .execute(self.w.t.test.admin())
        .await
        .unwrap();
        for table in ["person", "organization"] {
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "UPDATE directory.{table} SET sources = array_append(sources, $2) WHERE id = $1"
            )))
            .bind(entity)
            .bind(plugin)
            .execute(self.w.t.test.admin())
            .await
            .unwrap();
        }
        wrapt_app::modules::directory::openers::compare(&self.w.t.app.platform)
            .await
            .unwrap();
    }

    /// A current `works_at` relation asserted by the CRM.
    async fn works_at(&self, person: Uuid, organization: Uuid) {
        self.works_at_under(person, organization, "crm", "crm.pii")
            .await;
    }

    /// A current `works_at` relation with one assertion by `plugin` under `class`.
    async fn works_at_under(&self, person: Uuid, organization: Uuid, plugin: &str, class: &str) {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO directory.relation (id, project_id, kind, from_id, to_id) \
             VALUES ($1, $2, 'works_at', $3, $4)",
        )
        .bind(id)
        .bind(DEFAULT_PROJECT_ID)
        .bind(person)
        .bind(organization)
        .execute(self.w.t.test.admin())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO directory.relation_assertion (id, relation_id, project_id, source_plugin, \
             method, data_class) VALUES ($1, $2, $3, $4, 'manual', $5)",
        )
        .bind(Uuid::now_v7())
        .bind(id)
        .bind(DEFAULT_PROJECT_ID)
        .bind(plugin)
        .bind(class)
        .execute(self.w.t.test.admin())
        .await
        .unwrap();
    }
}

fn value_of<'a>(body: &'a Value, wanted: &str) -> Option<&'a Value> {
    body["identifiers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["value"] == json!(wanted))
}

/// An email by hidden class: the identifier whose `hidden.needs` is `class`.
fn hidden_needing<'a>(body: &'a Value, class: &str) -> Option<&'a Value> {
    body["identifiers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["value"].is_null() && i["hidden"]["needs"] == json!([class]))
}

/// A value is shown when the reader holds the data class of at least one current assertion of it;
/// otherwise it is `null` and says which classes would open it. The name follows the same rule
/// over the entity's assertions.
#[tokio::test]
async fn peek_redacts_by_assertion_class() {
    let p = peek_world().await;
    let (key, id) = p.w.person("Rita Reader", "rita@peek.example").await;
    p.classify(id, "crm.pii").await;
    p.identifier(
        id,
        "web.rita@peek.example",
        "web-analytics",
        Some("analytics.pii"),
        false,
    )
    .await;
    p.identifier(
        id,
        "billing.rita@peek.example",
        "revenue",
        Some("revenue"),
        false,
    )
    .await;

    // Only `crm.pii`: the CRM's address and the name show; the other two say what they need.
    let only_crm = p.member(&["crm.pii"]).await;
    let body = p.ok(&only_crm, &key).await;
    assert_eq!(body["ref"], json!(key));
    assert_eq!(body["kind"], "person");
    assert_eq!(body["status"], "active");
    assert_eq!(body["name"], "Rita Reader");
    assert!(body["name_hidden"].is_null());
    let shown = value_of(&body, "rita@peek.example").expect("the CRM's address shows");
    assert_eq!(shown["sources"][0]["plugin"], "crm");
    assert!(shown["hidden"].is_null());
    let web = hidden_needing(&body, "analytics.pii").expect("web address hidden");
    assert_eq!(web["kind"], "email");
    assert!(
        value_of(&body, "web.rita@peek.example").is_none(),
        "the value is not in the answer: {body}"
    );
    assert!(hidden_needing(&body, "revenue").is_some(), "{body}");
    assert!(
        !body.to_string().contains("billing.rita"),
        "a hidden value never leaves the server: {body}"
    );

    // All three classes: every value shows, each with the plugin that asserts it.
    let all = p.member(&["crm.pii", "analytics.pii", "revenue"]).await;
    let body = p.ok(&all, &key).await;
    assert!(value_of(&body, "rita@peek.example").is_some());
    let web = value_of(&body, "web.rita@peek.example").expect("web address shows");
    assert_eq!(web["sources"][0]["plugin"], "web-analytics");
    assert_eq!(web["sources"][0]["method"], "form");
    assert!(web["sources"][0]["since"].is_string());
    let billing = value_of(&body, "billing.rita@peek.example").expect("billing address shows");
    assert_eq!(billing["sources"][0]["plugin"], "revenue");

    // Without `crm.pii` the CRM's address is hidden, but the name shows: the web address, which
    // the reader holds, is an assertion of the person too.
    let no_crm = p.member(&["analytics.pii"]).await;
    let body = p.ok(&no_crm, &key).await;
    assert!(hidden_needing(&body, "crm.pii").is_some(), "{body}");
    assert!(value_of(&body, "web.rita@peek.example").is_some());
    assert_eq!(body["name"], "Rita Reader");

    // A person only the CRM asserts has no name for a reader without `crm.pii`.
    let (only_key, only_id) = p.w.person("Olga Only", "olga@peek.example").await;
    p.classify(only_id, "crm.pii").await;
    let body = p.ok(&no_crm, &only_key).await;
    assert!(body["name"].is_null(), "{body}");
    assert_eq!(body["name_hidden"]["needs"], json!(["crm.pii"]));
}

/// After a merge the survivor's peek lists it. Only an administrator sees how long the merge can
/// be undone, the candidates and the right to merge.
#[tokio::test]
async fn peek_merges_undo_until_admin_only() {
    let p = peek_world().await;
    let (loser_key, loser) = p.w.person("Lena Loser", "lena@peek.example").await;
    let (survivor_key, survivor) = p.w.person("Sam Survivor", "sam@peek.example").await;
    let done =
        p.w.merges()
            .merge_person(&p.w.admin, loser, survivor)
            .await
            .unwrap();

    let admin = p.admin().await;
    let body = p.ok(&admin, &survivor_key).await;
    let merges = body["merges"].as_array().unwrap();
    assert_eq!(merges.len(), 1, "{body}");
    assert_eq!(merges[0]["merge_id"], json!(done.merge_record));
    assert_eq!(merges[0]["from"]["ref"], json!(loser_key));
    assert_eq!(merges[0]["from"]["name"], "Lena Loser");
    assert_eq!(merges[0]["by"], json!(MAYA.as_uuid()));
    assert!(merges[0]["at"].is_string());
    assert!(merges[0]["undo_until"].is_string(), "{body}");
    assert_eq!(merges[0]["nothing_to_restore"], json!([]));
    assert_eq!(body["can_merge"], true);
    assert!(body["candidates"].is_array());

    let member = p.member(&["crm.pii"]).await;
    let body = p.ok(&member, &survivor_key).await;
    let merges = body["merges"].as_array().unwrap();
    assert_eq!(merges.len(), 1, "a member sees that it happened");
    assert!(merges[0]["undo_until"].is_null(), "{body}");
    assert!(body["candidates"].is_null());
    assert_eq!(body["can_merge"], false);

    // Past the window nobody is offered the undo.
    sqlx::query("UPDATE directory.merge_record SET undo_until = now() - interval '1 second'")
        .execute(p.w.t.test.admin())
        .await
        .unwrap();
    let body = p.ok(&admin, &survivor_key).await;
    assert!(body["merges"][0]["undo_until"].is_null(), "{body}");
}

/// A plugin that moved facets on a merge and was purged since has nothing left to restore, and
/// the peek says so.
#[tokio::test]
async fn peek_merge_lists_purged_plugins_with_nothing_to_restore() {
    let p = peek_world().await;
    let (_, loser) = p.w.person("Pia Purged", "pia@peek.example").await;
    let (survivor_key, survivor) = p.w.person("Sol Stays", "sol@peek.example").await;
    p.w.merges()
        .merge_person(&p.w.admin, loser, survivor)
        .await
        .unwrap();
    force_state(&p.w.t, "revenue", PluginState::Purged).await;
    let body = p.ok(&p.admin().await, &survivor_key).await;
    let missing = body["merges"][0]["nothing_to_restore"].as_array().unwrap();
    assert_eq!(missing.len(), 1, "{body}");
    assert_eq!(missing[0]["plugin"], "revenue");
    assert!(missing[0]["name"].is_string());
}

/// A merged-away record is looked up as itself, shown as it was, and points at its survivor.
#[tokio::test]
async fn peek_merged_record_shows_merged_into() {
    let p = peek_world().await;
    let (loser_key, loser) = p.w.person("Lena Loser", "lena@merged.example").await;
    let (survivor_key, survivor) = p.w.person("Sam Survivor", "sam@merged.example").await;
    let done =
        p.w.merges()
            .merge_person(&p.w.admin, loser, survivor)
            .await
            .unwrap();

    let admin = p.admin().await;
    let body = p.ok(&admin, &loser_key).await;
    assert_eq!(body["ref"], json!(loser_key));
    assert_eq!(body["status"], "merged");
    assert_eq!(body["name"], "Lena Loser", "shown as it was: {body}");
    assert!(
        value_of(&body, "lena@merged.example").is_some(),
        "its identifiers as they were: {body}"
    );
    let into = &body["merged_into"];
    assert_eq!(into["ref"], json!(survivor_key));
    assert_eq!(into["merge_id"], json!(done.merge_record));
    assert_eq!(into["by"], json!(MAYA.as_uuid()));
    assert!(into["undo_until"].is_string(), "{body}");
    assert_eq!(
        body["can_merge"], false,
        "a merged record is not merged again"
    );

    let member = p.member(&["crm.pii"]).await;
    let body = p.ok(&member, &loser_key).await;
    assert_eq!(body["merged_into"]["ref"], json!(survivor_key));
    assert!(body["merged_into"]["undo_until"].is_null());

    // The survivor is not merged into anything.
    assert!(p.ok(&admin, &survivor_key).await["merged_into"].is_null());
}

/// What a reader cannot read is not there (404, never 403), and an organization's people leave
/// out the ones the reader cannot read.
#[tokio::test]
async fn peek_unreadable_is_404() {
    let p = peek_world().await;
    let (secret_key, secret) = p.w.person("Sasha Secret", "sasha@hidden.example").await;
    let (open_key, open) = p.w.person("Oscar Open", "oscar@hidden.example").await;
    let (company_key, company) = p.w.company("Hidden Works", "hidden-works.example").await;
    p.works_at(secret, company).await;
    p.works_at(open, company).await;
    sqlx::query(
        "UPDATE directory.person SET visibility = 'restricted', acl_principals = $2 WHERE id = $1",
    )
    .bind(secret)
    .bind(vec![MAYA.as_uuid()])
    .execute(p.w.t.test.admin())
    .await
    .unwrap();

    let member = p.member(&["crm.pii"]).await;
    let (status, body) = p
        .get(&member, &format!("/api/v1/directory/{secret_key}"))
        .await;
    assert_eq!(status, 404, "{body}");
    let (status, _) = p.get(&member, "/api/v1/directory/P-999999").await;
    assert_eq!(status, 404, "an unknown ref");
    let (status, _) = p.get(&member, "/api/v1/directory/X-1").await;
    assert_eq!(status, 404, "not a person or organization ref");
    let (status, _) = p
        .get(
            &member,
            &format!("/api/v1/directory/{secret_key}/candidates"),
        )
        .await;
    assert_eq!(status, 404, "candidates do not reveal it either");

    // The administrator is on the ACL.
    assert_eq!(
        p.ok(&p.admin().await, &secret_key).await["ref"],
        json!(secret_key)
    );

    // The organization lists only the person the member reads.
    let body = p.ok(&member, &company_key).await;
    assert_eq!(body["kind"], "organization");
    let people = body["people"].as_array().unwrap();
    assert_eq!(people.len(), 1, "{body}");
    assert_eq!(people[0]["ref"], json!(open_key));
    assert_eq!(people[0]["name"], "Oscar Open");
    assert!(!body.to_string().contains("Sasha"), "{body}");

    // The person shows where they work, with the organization's name.
    let body = p.ok(&member, &open_key).await;
    assert_eq!(body["relations"][0]["kind"], "works_at");
    assert_eq!(body["relations"][0]["target"]["ref"], json!(company_key));
    assert_eq!(body["relations"][0]["target"]["name"], "Hidden Works");
    assert_eq!(body["relations"][0]["sources"][0]["plugin"], "crm");
}

/// Duplicate candidates are for administrators: people at the same organization with the same
/// name once spaces and case are folded, and people sharing an email match key.
#[tokio::test]
async fn candidates_admin_only() {
    let p = peek_world().await;
    let (key, id) = p.w.person("Dana Duplicate", "dana@cand.example").await;
    let (twin_key, twin) = p.w.person("Other Name", "dana.second@cand.example").await;
    let (keyed_key, keyed) = p.w.person("Kim Keyed", "kim@cand.example").await;
    let (_, unrelated) =
        p.w.person("Dana Duplicate", "dana.elsewhere@cand.example")
            .await;
    let (_, company) = p.w.company("Cand Works", "cand-works.example").await;
    p.works_at(id, company).await;
    p.works_at(twin, company).await;
    sqlx::query("UPDATE directory.person SET display_name = 'DANA   duplicate' WHERE id = $1")
        .bind(twin)
        .execute(p.w.t.test.admin())
        .await
        .unwrap();
    // `unrelated` has the same name but works nowhere near: not a candidate.
    let _ = unrelated;
    sqlx::query(
        "UPDATE directory.identifier SET match_key = 'dana.cand@cand.example' \
         WHERE entity_id = ANY($1) AND kind = 'email' AND valid_to IS NULL",
    )
    .bind(vec![id, keyed])
    .execute(p.w.t.test.admin())
    .await
    .unwrap();

    let admin = p.admin().await;
    let (status, body) = p
        .get(&admin, &format!("/api/v1/directory/{key}/candidates"))
        .await;
    assert_eq!(status, 200, "{body}");
    let found = body["candidates"].as_array().unwrap();
    let refs: Vec<&str> = found.iter().map(|c| c["ref"].as_str().unwrap()).collect();
    assert_eq!(found.len(), 2, "{body}");
    assert!(refs.contains(&twin_key.as_str()) && refs.contains(&keyed_key.as_str()));
    assert!(!refs.contains(&key.as_str()), "never itself");
    let twin_row = found.iter().find(|c| c["ref"] == json!(twin_key)).unwrap();
    assert_eq!(twin_row["evidence"], json!(["same_organization_and_name"]));
    assert_eq!(twin_row["name"], "DANA   duplicate");
    let keyed_row = found.iter().find(|c| c["ref"] == json!(keyed_key)).unwrap();
    assert_eq!(keyed_row["evidence"], json!(["same_email_match_key"]));
    // The peek carries the same list for the administrator.
    let peek = p.ok(&admin, &key).await;
    assert_eq!(peek["candidates"].as_array().unwrap().len(), 2);

    let member = p.member(&["crm.pii"]).await;
    let (status, _) = p
        .get(&member, &format!("/api/v1/directory/{key}/candidates"))
        .await;
    assert_eq!(status, 403);

    // Organizations with the same name are candidates of each other.
    let (company_key, _) = p.w.company("Twin Works", "twin-works.example").await;
    let (other_key, _) = p.w.company("twin  works", "twin-works-two.example").await;
    let (_, body) = p
        .get(
            &admin,
            &format!("/api/v1/directory/{company_key}/candidates"),
        )
        .await;
    assert_eq!(body["candidates"][0]["ref"], json!(other_key), "{body}");
    assert_eq!(body["candidates"][0]["evidence"], json!(["same_name"]));
}

/// A plugin that is off is listed with its state, not left out: its data is still held.
#[tokio::test]
async fn peek_known_to_labels_off_plugins() {
    let p = peek_world().await;
    let (key, id) = p.w.person("Wanda Web", "wanda@known.example").await;
    p.identifier(
        id,
        "wanda.web@known.example",
        "web-analytics",
        Some("analytics.pii"),
        false,
    )
    .await;
    let member = p.member(&["crm.pii", "analytics.pii"]).await;

    let body = p.ok(&member, &key).await;
    let state_of = |body: &Value, plugin: &str| -> Option<String> {
        body["known_to"]
            .as_array()
            .unwrap()
            .iter()
            .find(|k| k["plugin"] == json!(plugin))
            .map(|k| k["state"].as_str().unwrap().to_owned())
    };
    assert_eq!(state_of(&body, "crm").as_deref(), Some("enabled"), "{body}");
    assert_eq!(state_of(&body, "web-analytics").as_deref(), Some("enabled"));
    assert!(
        body["known_to"][0]["name"]
            .as_str()
            .is_some_and(|n| !n.is_empty()),
        "{body}"
    );

    force_state(&p.w.t, "web-analytics", PluginState::Disabled).await;
    let body = p.ok(&member, &key).await;
    assert_eq!(
        state_of(&body, "web-analytics").as_deref(),
        Some("disabled"),
        "{body}"
    );
    let web = value_of(&body, "wanda.web@known.example").expect("still listed");
    assert_eq!(web["sources"][0]["state"], "disabled");
}

/// A relationship follows the same rule as a value: it is listed only for a reader who holds the
/// class of at least one of its current assertions, and nothing hidden is listed in its place
/// (ADR-0126 section 9), on the person and on the organization.
#[tokio::test]
async fn peek_hides_relations_asserted_under_unheld_class() {
    let p = peek_world().await;
    let (person_key, person) = p.w.person("Rina Relation", "rina@rel.example").await;
    let (org_key, org) = p.w.company("Rel Works", "rel-works.example").await;
    p.works_at_under(person, org, "web-analytics", "analytics.pii")
        .await;

    // Both ends are readable and named, but the relation is asserted only under a class the
    // reader lacks.
    let only_crm = p.member(&["crm.pii"]).await;
    let body = p.ok(&only_crm, &person_key).await;
    assert_eq!(body["name"], "Rina Relation", "{body}");
    assert!(
        body["relations"].as_array().unwrap().is_empty(),
        "the relation is not listed: {body}"
    );
    let body = p.ok(&only_crm, &org_key).await;
    assert_eq!(body["name"], "Rel Works", "{body}");
    assert!(
        body["people"].as_array().unwrap().is_empty(),
        "the person is not listed through the hidden relation: {body}"
    );

    // A reader holding the class sees both.
    let held = p.member(&["crm.pii", "analytics.pii"]).await;
    let body = p.ok(&held, &person_key).await;
    let relations = body["relations"].as_array().unwrap();
    assert_eq!(relations.len(), 1, "{body}");
    assert_eq!(relations[0]["target"]["ref"], json!(org_key), "{body}");
    let body = p.ok(&held, &org_key).await;
    let people = body["people"].as_array().unwrap();
    assert_eq!(people.len(), 1, "{body}");
    assert_eq!(people[0]["ref"], json!(person_key), "{body}");
}

/// Evidence needs a value the caller can see on both sides: a candidate whose matching email,
/// name or works-at relation is asserted only under a class the caller lacks is not listed, so
/// the duplicate check cannot be used to infer a hidden value (ADR-0126 section 9).
#[tokio::test]
async fn candidates_do_not_reveal_hidden_evidence() {
    let p = peek_world().await;
    let (key, id) = p.w.person("Ann Anchor", "ann@evidence.example").await;
    let (by_email_key, by_email) =
        p.w.person("Other Person", "ann.second@evidence.example")
            .await;
    let (by_name_key, by_name) =
        p.w.person("ANN  anchor", "ann.third@evidence.example")
            .await;
    let (_, company) =
        p.w.company("Evidence Works", "evidence-works.example")
            .await;
    p.works_at(id, company).await;
    p.works_at(by_name, company).await;
    sqlx::query(
        "UPDATE directory.identifier SET match_key = 'ann.shared@evidence.example' \
         WHERE entity_id = ANY($1) AND kind = 'email' AND valid_to IS NULL",
    )
    .bind(vec![id, by_email])
    .execute(p.w.t.test.admin())
    .await
    .unwrap();
    // Everything the two candidates assert (address, name, works-at) is under `analytics.pii`.
    p.classify(by_email, "analytics.pii").await;
    p.classify(by_name, "analytics.pii").await;

    let refs = |body: &Value| -> Vec<String> {
        body["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["ref"].as_str().unwrap().to_owned())
            .collect()
    };
    let path = format!("/api/v1/directory/{key}/candidates");

    // An administrator holding `crm.pii` only: no evidence is visible, so nobody is listed.
    let crm_only = p
        .token(
            MAYA,
            Role::Admin,
            &["crm:read", "crm:admin", "harness:admin", "dc:crm.pii"],
        )
        .await;
    let (status, body) = p.get(&crm_only, &path).await;
    assert_eq!(status, 200, "{body}");
    assert!(
        refs(&body).is_empty(),
        "hidden evidence must not list a candidate: {body}"
    );

    // Holding the class, both are candidates, each by its own evidence.
    let admin = p.admin().await;
    let (status, body) = p.get(&admin, &path).await;
    assert_eq!(status, 200, "{body}");
    let found = refs(&body);
    assert_eq!(found.len(), 2, "{body}");
    assert!(found.contains(&by_email_key) && found.contains(&by_name_key));
    let row = |reference: &str| {
        body["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["ref"] == json!(reference))
            .unwrap()
            .clone()
    };
    assert_eq!(
        row(&by_email_key)["evidence"],
        json!(["same_email_match_key"])
    );
    assert_eq!(
        row(&by_name_key)["evidence"],
        json!(["same_organization_and_name"])
    );
}

/// A contact opens through any plugin that knows it, for a reader of that plugin who holds the
/// class of what it states, while that plugin is on (ADR-0126 section 9).
#[tokio::test]
async fn a_contact_known_to_web_only_opens_without_the_crm() {
    let p = peek_world().await;
    let wes = p.w.web_person("web-analytics", "wes@form.example").await;
    let wes = key_of(&p.w, wes).await;
    let (ada, ada_id) = p.w.person("Ada Example", "ada@known.example").await;
    let (both, both_id) = p.w.person("Bea Both", "bea@known.example").await;
    p.states(both_id, "web-analytics", None).await;
    let crm = p.member(&["crm.pii"]).await;
    let web = p
        .token(TOM, Role::Member, &["web:read", "dc:crm.pii"])
        .await;
    let blind = p.token(TOM, Role::Member, &["web:read"]).await;
    let seen = async |token: &str| {
        let mut seen = Vec::new();
        for key in [&ada, &wes, &both] {
            let path = format!("/api/v1/directory/{key}");
            let (status, body) = p.get(token, &path).await;
            assert!([200, 404].contains(&status), "{key}: {body}");
            seen.push(status == 200);
        }
        seen
    };
    assert_eq!(seen(&crm).await, [true, false, true]);
    assert_eq!(seen(&web).await, [false, true, true]);
    assert_eq!(seen(&blind).await, [false, false, false]);
    force_state(&p.w.t, "crm", PluginState::Disabled).await;
    assert_eq!(seen(&crm).await, [false, false, false]);
    assert_eq!(seen(&web).await, [false, true, true]);
    let body = p.ok(&web, &both).await;
    assert!(value_of(&body, "bea@known.example").is_some(), "{body}");
    let known: Vec<(&str, &str)> = body["known_to"]
        .as_array()
        .unwrap()
        .iter()
        .map(|k| (k["plugin"].as_str().unwrap(), k["state"].as_str().unwrap()))
        .collect();
    assert_eq!(known, [("crm", "disabled"), ("web-analytics", "enabled")]);
    force_state(&p.w.t, "crm", PluginState::Enabled).await;
    force_state(&p.w.t, "web-analytics", PluginState::Disabled).await;
    assert_eq!(seen(&crm).await, [true, false, true]);
    assert_eq!(seen(&web).await, [false, false, false]);

    // Nobody knows the contact any more: an administrator in their own session, no token.
    sqlx::query("UPDATE directory.person SET sources = '{}' WHERE id = $1")
        .bind(ada_id)
        .execute(p.w.t.test.admin())
        .await
        .unwrap();
    assert_eq!(seen(&p.admin().await).await, [false, false, true]);
    let maya = support::sign_in(&p.app, MAYA).await;
    let path = format!("/api/v1/directory/{ada}");
    let response = send(&p.app, support::get_with(&path, &maya), None).await;
    assert_eq!(response.status().as_u16(), 200);
}

/// The people of an organization, the organization of a person and the possible duplicates are
/// contacts of their own: each needs a plugin that opens it for the reader.
#[tokio::test]
async fn related_people_follow_their_own_sources() {
    let p = peek_world().await;
    let (company, company_id) = p.w.company("Shared Works", "shared-works.example").await;
    let (ada, ada_id) = p.w.person("Sam Same", "sam@crm.example").await;
    let wes_id = p.w.web_person("web-analytics", "sam@web.example").await;
    let wes = key_of(&p.w, wes_id).await;
    sqlx::query("UPDATE directory.person SET display_name = 'Sam Same' WHERE id = $1")
        .bind(wes_id)
        .execute(p.w.t.test.admin())
        .await
        .unwrap();
    p.works_at(ada_id, company_id).await;
    p.works_at_under(wes_id, company_id, "web-analytics", "crm.pii")
        .await;
    p.states(company_id, "web-analytics", None).await;
    let people = async |scopes: &[&str]| {
        let token = p.token(MAYA, Role::Admin, scopes).await;
        let body = p.ok(&token, &company).await;
        let mut keys: Vec<String> = body["people"]
            .as_array()
            .unwrap()
            .iter()
            .map(|o| o["ref"].as_str().unwrap().to_owned())
            .collect();
        keys.sort();
        keys
    };
    let mut both = vec![ada.clone(), wes.clone()];
    both.sort();
    assert_eq!(
        people(&["crm:read", "dc:crm.pii"]).await,
        std::slice::from_ref(&ada)
    );
    assert_eq!(
        people(&["web:read", "dc:crm.pii"]).await,
        std::slice::from_ref(&wes)
    );
    assert_eq!(people(&["crm:read", "web:read", "dc:crm.pii"]).await, both);
    let duplicates = async |scopes: &[&str]| {
        let token = p.token(MAYA, Role::Admin, scopes).await;
        let path = format!("/api/v1/directory/{ada}/candidates");
        let (status, body) = p.get(&token, &path).await;
        assert_eq!(status, 200, "{body}");
        body["candidates"].as_array().unwrap().len()
    };
    let crm = &["crm:read", "harness:admin", "dc:crm.pii"];
    assert_eq!(duplicates(crm).await, 0);
    let all = &["crm:read", "web:read", "harness:admin", "dc:crm.pii"];
    assert_eq!(duplicates(all).await, 1);
}

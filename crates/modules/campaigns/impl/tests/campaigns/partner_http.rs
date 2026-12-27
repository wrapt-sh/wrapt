//! The Partners routes (CM4 group P3): every row of plan section 4.1 with its status codes,
//! `If-Match`, idempotent replay, the problem codes, the page cursor, the restricted-campaign ACL
//! and people versus agents. Every JSON answer is also checked against the generated OpenAPI
//! document.

use serde_json::{Value, json};

use crate::support::http::{Api, Reply};
use crate::support::member;

const LIST: &str = "/api/v1/campaigns/{key}/partners";
const ONE: &str = "/api/v1/campaigns/{key}/partners/{id}";
const MOVE: &str = "/api/v1/campaigns/{key}/partners/{id}:move";
const ACCESS: &str = "/api/v1/campaigns/{key}/partners/{id}:recordAccess";
const LINK: &str = "/api/v1/campaigns/{key}/partners/{id}:createLink";
const FEEDBACK: &str = "/api/v1/campaigns/{key}/partners/{id}/feedback";
const FEEDBACK_ONE: &str = "/api/v1/campaigns/{key}/partners/{id}/feedback/{fid}";
const TO_TASK: &str = "/api/v1/campaigns/{key}/partners/{id}/feedback/{fid}:toTask";
const TO_PRODUCT: &str = "/api/v1/campaigns/{key}/partners/{id}/feedback/{fid}:sendToProduct";

const ANN: &str = "tok-ann";
const AGENT: &str = "tok-agent";

/// A fixture with people `P-1` to `P-4` and a draft campaign owned by member 1.
async fn setup() -> (Api, String) {
    let api = Api::new().await;
    for (k, n) in [
        ("P-1", "Maya Fictional"),
        ("P-2", "Omar Fictional"),
        ("P-3", "Lena Fictional"),
        ("P-4", "Ravi Fictional"),
    ] {
        api.fx.people.person(k, n);
        api.fx.keys.person(k);
    }
    let c = api.fx.draft(&member(1), "Partner outreach").await;
    (api, c.key)
}

fn base(key: &str) -> String {
    format!("/api/v1/campaigns/{key}/partners")
}

async fn add(api: &Api, key: &str, person: &str) -> Value {
    let r = api
        .send(
            ANN,
            "POST",
            LIST,
            &base(key),
            &[],
            Some(json!({"person_key": person, "outlet": "Fictional Blog"})),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.body);
    r.body
}

fn etag(r: &Reply) -> String {
    r.header("etag").to_owned()
}

async fn quote(api: &Api, key: &str, id: &str, text: &str) -> Value {
    let r = api
        .send(
            ANN,
            "POST",
            FEEDBACK,
            &format!("{}/{id}/feedback", base(key)),
            &[],
            Some(json!({"quote": text, "source": "Call on 2026-11-02"})),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.body);
    r.body
}

#[tokio::test]
async fn create_get_list_and_the_location_and_etag_headers() {
    let (api, key) = setup().await;
    let r = api
        .send(
            ANN,
            "POST",
            LIST,
            &base(&key),
            &[],
            Some(
                json!({"person_key": "P-1", "outlet": "Fictional Blog", "notes": "Met at a talk"}),
            ),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.body);
    let id = r.body["id"].as_str().unwrap().to_owned();
    assert_eq!(r.body["person"]["name"], "Maya Fictional");
    assert_eq!(r.body["stage"], "researching");
    assert_eq!(
        r.header("location"),
        format!("/api/v1/campaigns/{key}/partners/{id}")
    );
    assert!(!etag(&r).is_empty());

    let uri = format!("{}/{id}", base(&key));
    let d = api.get(ANN, ONE, &uri).await;
    assert_eq!(d.status, 200, "{}", d.body);
    assert_eq!(d.body["partner"]["id"], id.as_str());
    assert_eq!(d.header("etag"), etag(&r));
    assert!(d.body["events"].is_array() && d.body["feedback"].is_array());

    let l = api.get(ANN, LIST, &base(&key)).await;
    assert_eq!(l.status, 200, "{}", l.body);
    assert_eq!(l.body["items"].as_array().unwrap().len(), 1);
    assert!(l.body["next_cursor"].is_null());

    // Another person's partner id is not found under this campaign, an unknown campaign is.
    let missing = api
        .get(
            ANN,
            ONE,
            &format!("{}/{}", base(&key), uuid::Uuid::now_v7()),
        )
        .await;
    assert_eq!((missing.status, missing.code()), (404, "not_found"));
    let none = api
        .get(ANN, LIST, "/api/v1/campaigns/MC-999/partners")
        .await;
    assert_eq!(none.status, 404);
}

#[tokio::test]
async fn create_with_a_new_person_and_the_error_shapes() {
    let (api, key) = setup().await;
    let r = api
        .send(
            ANN,
            "POST",
            LIST,
            &base(&key),
            &[],
            Some(
                json!({"new_person": {"full_name": "Nia Newperson", "email": "nia@blog.example"},
                "outlet": "Nia Weekly"}),
            ),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.body);

    add(&api, &key, "P-1").await;
    let dup = api
        .send(
            ANN,
            "POST",
            LIST,
            &base(&key),
            &[],
            Some(json!({"person_key": "P-1", "outlet": "Again"})),
        )
        .await;
    assert_eq!(
        (dup.status, dup.module()),
        (409, "campaigns.partner_exists")
    );

    let needs = api
        .send(
            ANN,
            "POST",
            LIST,
            &base(&key),
            &[],
            Some(json!({"person_key": "P-2", "outlet": "A", "stage": "access_granted"})),
        )
        .await;
    assert_eq!(
        (needs.status, needs.module()),
        (422, "campaigns.partner_stage_needs_access")
    );

    let unknown = api
        .send(
            ANN,
            "POST",
            LIST,
            &base(&key),
            &[],
            Some(json!({"person_key": "P-99", "outlet": "A"})),
        )
        .await;
    assert_eq!(
        (unknown.status, unknown.module()),
        (422, "campaigns.unknown_person")
    );

    // Both person forms, or an unknown field, are a validation error, not a server error.
    let both = api
        .send(
            ANN,
            "POST",
            LIST,
            &base(&key),
            &[],
            Some(json!({"person_key": "P-2", "new_person": {"full_name": "X"}, "outlet": "A"})),
        )
        .await;
    assert_eq!(both.status, 422, "{}", both.body);
    let extra = api
        .send(
            ANN,
            "POST",
            LIST,
            &base(&key),
            &[],
            Some(json!({"person_key": "P-2", "outlet": "A", "colour": "red"})),
        )
        .await;
    assert!(extra.status == 400 || extra.status == 422, "{}", extra.body);
}

#[tokio::test]
async fn a_retried_create_with_the_same_idempotency_key_is_one_partner() {
    let (api, key) = setup().await;
    let body = json!({"person_key": "P-1", "outlet": "Fictional Blog"});
    let headers = [("idempotency-key", "retry-key-1")];
    let first = api
        .call(ANN, "POST", LIST, &base(&key), &headers, Some(body.clone()))
        .await;
    let second = api
        .call(ANN, "POST", LIST, &base(&key), &headers, Some(body))
        .await;
    assert_eq!(first.status, 201, "{}", first.body);
    assert_eq!(second.status, 201, "{}", second.body);
    assert_eq!(first.body["id"], second.body["id"]);
    let l = api.get(ANN, LIST, &base(&key)).await;
    assert_eq!(l.body["items"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn the_page_cursor_walks_the_list_and_the_stage_filter_narrows_it() {
    let (api, key) = setup().await;
    let a = add(&api, &key, "P-1").await;
    let b = add(&api, &key, "P-2").await;
    let c = add(&api, &key, "P-3").await;
    let moved = api
        .send(
            ANN,
            "POST",
            MOVE,
            &format!("{}/{}:move", base(&key), b["id"].as_str().unwrap()),
            &[],
            Some(json!({"stage": "contacted"})),
        )
        .await;
    assert_eq!(moved.status, 200, "{}", moved.body);

    let p1 = api.get(ANN, LIST, &format!("{}?limit=2", base(&key))).await;
    assert_eq!(p1.status, 200, "{}", p1.body);
    let ids: Vec<_> = p1.body["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["id"].clone())
        .collect();
    assert_eq!(ids, [a["id"].clone(), b["id"].clone()]);
    let cursor = p1.body["next_cursor"].as_str().unwrap().to_owned();
    let p2 = api
        .get(
            ANN,
            LIST,
            &format!("{}?limit=2&cursor={cursor}", base(&key)),
        )
        .await;
    assert_eq!(p2.body["items"].as_array().unwrap().len(), 1);
    assert_eq!(p2.body["items"][0]["id"], c["id"]);
    assert!(p2.body["next_cursor"].is_null());

    let only = api
        .get(ANN, LIST, &format!("{}?stage=contacted", base(&key)))
        .await;
    assert_eq!(only.body["items"].as_array().unwrap().len(), 1);
    assert_eq!(only.body["items"][0]["id"], b["id"]);

    for bad in [
        "?stage=nope",
        "?limit=0",
        "?limit=201",
        "?cursor=not-a-cursor",
    ] {
        let r = api.get(ANN, LIST, &format!("{}{bad}", base(&key))).await;
        assert_eq!((r.status, r.code()), (400, "invalid_query"), "{bad}");
    }
}

#[tokio::test]
async fn patch_honours_if_match_and_a_stale_version_names_the_current_one() {
    let (api, key) = setup().await;
    let p = add(&api, &key, "P-1").await;
    let id = p["id"].as_str().unwrap();
    let uri = format!("{}/{id}", base(&key));
    let got = api.get(ANN, ONE, &uri).await;
    let v1 = etag(&got);

    let ok = api
        .send(
            ANN,
            "PATCH",
            ONE,
            &uri,
            &[("if-match", &v1)],
            Some(json!({"notes": "Warm lead", "reach": {"audience": 12000, "source": "Their media kit", "as_of": "2026-11-01"}})),
        )
        .await;
    assert_eq!(ok.status, 200, "{}", ok.body);
    assert_eq!(ok.body["notes"], "Warm lead");
    assert_ne!(etag(&ok), v1);

    let stale = api
        .send(
            ANN,
            "PATCH",
            ONE,
            &uri,
            &[("if-match", &v1)],
            Some(json!({"notes": "Lost update"})),
        )
        .await;
    assert_eq!(stale.status, 412, "{}", stale.body);
    assert_eq!(stale.body["current_version"], ok.body["version"]);

    // A person may leave `If-Match` out; null clears a nullable field.
    let cleared = api
        .send(ANN, "PATCH", ONE, &uri, &[], Some(json!({"reach": null})))
        .await;
    assert_eq!(cleared.status, 200, "{}", cleared.body);
    assert!(cleared.body["reach"].is_null());

    // Stale `:move` and `:recordAccess` answer 412 the same way.
    let v_now = etag(&cleared);
    let _ = v_now;
    let moved = api
        .send(
            ANN,
            "POST",
            MOVE,
            &format!("{uri}:move"),
            &[("if-match", &v1)],
            Some(json!({"stage": "contacted"})),
        )
        .await;
    assert_eq!(moved.status, 412, "{}", moved.body);
    assert!(moved.body["current_version"].is_number());
    let access = api
        .send(
            ANN,
            "POST",
            ACCESS,
            &format!("{uri}:recordAccess"),
            &[("if-match", &v1)],
            Some(json!({"kind": "trial", "length_days": 14, "granted_at": "2026-11-02"})),
        )
        .await;
    assert_eq!(access.status, 412, "{}", access.body);
}

#[tokio::test]
async fn move_and_record_access_and_the_stage_rules() {
    let (api, key) = setup().await;
    let p = add(&api, &key, "P-1").await;
    let uri = format!("{}/{}", base(&key), p["id"].as_str().unwrap());

    let m = api
        .send(
            ANN,
            "POST",
            MOVE,
            &format!("{uri}:move"),
            &[],
            Some(json!({"stage": "replied", "note": "Answered by email"})),
        )
        .await;
    assert_eq!(m.status, 200, "{}", m.body);
    assert_eq!(m.body["stage"], "replied");

    let into = api
        .send(
            ANN,
            "POST",
            MOVE,
            &format!("{uri}:move"),
            &[],
            Some(json!({"stage": "access_granted"})),
        )
        .await;
    assert_eq!(
        (into.status, into.module()),
        (422, "campaigns.partner_stage_needs_access")
    );

    let a = api
        .send(
            ANN,
            "POST",
            ACCESS,
            &format!("{uri}:recordAccess"),
            &[],
            Some(json!({"kind": "trial", "length_days": 14, "workspace": "Acme Test", "granted_at": "2026-11-02"})),
        )
        .await;
    assert_eq!(a.status, 200, "{}", a.body);
    assert_eq!(a.body["stage"], "access_granted");
    assert_eq!(a.body["access"]["expires_at"], "2026-11-16");

    let bad = api
        .send(
            ANN,
            "POST",
            MOVE,
            &format!("{uri}:move"),
            &[],
            Some(json!({"stage": "sideways"})),
        )
        .await;
    assert!(bad.status == 400 || bad.status == 422, "{}", bad.body);
}

#[tokio::test]
async fn the_partner_link_is_made_once() {
    let (api, key) = setup().await;
    let p = add(&api, &key, "P-1").await;
    let uri = format!("{}/{}:createLink", base(&key), p["id"].as_str().unwrap());
    let made = api
        .send(
            ANN,
            "POST",
            LINK,
            &uri,
            &[],
            Some(json!({"destination_url": "https://example.com/landing"})),
        )
        .await;
    assert_eq!(made.status, 200, "{}", made.body);
    let code = made.body["link"]["code"].as_str().unwrap();
    assert_eq!(made.body["partner"]["link"]["code"], code);
    assert!(made.body["warnings"].is_array());

    let again = api
        .send(
            ANN,
            "POST",
            LINK,
            &uri,
            &[],
            Some(json!({"destination_url": "https://example.com/landing"})),
        )
        .await;
    assert_eq!(
        (again.status, again.module()),
        (409, "campaigns.partner_link_exists")
    );
    let bad = api
        .send(
            ANN,
            "POST",
            LINK,
            &format!("{}/{}:createLink", base(&key), uuid::Uuid::now_v7()),
            &[],
            Some(json!({"destination_url": "https://example.com/x"})),
        )
        .await;
    assert_eq!(bad.status, 404);
}

#[tokio::test]
async fn feedback_is_recorded_routed_and_deleted() {
    let (api, key) = setup().await;
    let p = add(&api, &key, "P-1").await;
    let id = p["id"].as_str().unwrap().to_owned();
    let f = quote(&api, &key, &id, "The importer is slow").await;
    let fid = f["id"].as_str().unwrap().to_owned();
    let one = format!("{}/{id}/feedback/{fid}", base(&key));

    let r = api
        .send(
            ANN,
            "POST",
            FEEDBACK,
            &format!("{}/{id}/feedback", base(&key)),
            &[],
            Some(json!({"quote": ""})),
        )
        .await;
    assert_eq!(r.status, 422, "{}", r.body);

    let t = api
        .send(
            ANN,
            "POST",
            TO_TASK,
            &format!("{one}:toTask"),
            &[],
            Some(json!({"title": "Speed up the importer"})),
        )
        .await;
    assert_eq!(t.status, 200, "{}", t.body);
    let task = t.body["task_key"].as_str().unwrap().to_owned();
    let again = api
        .send(
            ANN,
            "POST",
            TO_TASK,
            &format!("{one}:toTask"),
            &[],
            Some(json!({})),
        )
        .await;
    assert_eq!(again.body["task_key"], task.as_str());

    // No space yet: refused with its own code; with one, a page is made, once.
    let none = api
        .send(
            ANN,
            "POST",
            TO_PRODUCT,
            &format!("{one}:sendToProduct"),
            &[],
            Some(json!({})),
        )
        .await;
    assert_eq!(
        (none.status, none.module()),
        (422, "campaigns.feedback_space_missing")
    );
    api.fx.notes.space("space-pf", "Product feedback");
    let sent = api
        .send(
            ANN,
            "POST",
            TO_PRODUCT,
            &format!("{one}:sendToProduct"),
            &[],
            Some(json!({})),
        )
        .await;
    assert_eq!(sent.status, 200, "{}", sent.body);
    assert_eq!(sent.body["product_feedback"], true);
    let note = sent.body["product_note_key"].as_str().unwrap().to_owned();
    let twice = api
        .send(
            ANN,
            "POST",
            TO_PRODUCT,
            &format!("{one}:sendToProduct"),
            &[],
            Some(json!({})),
        )
        .await;
    assert_eq!(twice.body["product_note_key"], note.as_str());
    assert_eq!(api.fx.notes.pages().len(), 1);

    let d = api.get(ANN, ONE, &format!("{}/{id}", base(&key))).await;
    assert_eq!(d.body["feedback"].as_array().unwrap().len(), 1);
    assert_eq!(d.body["partner"]["feedback_count"], 1);

    let del = api.send(ANN, "DELETE", FEEDBACK_ONE, &one, &[], None).await;
    assert_eq!(del.status, 204);
    let gone = api.send(ANN, "DELETE", FEEDBACK_ONE, &one, &[], None).await;
    assert_eq!(gone.status, 404);
}

#[tokio::test]
async fn people_delete_partners_and_agents_cannot() {
    let (api, key) = setup().await;
    let p = add(&api, &key, "P-1").await;
    let id = p["id"].as_str().unwrap().to_owned();
    let uri = format!("{}/{id}", base(&key));
    let f = quote(&api, &key, &id, "Keep me").await;
    let fone = format!("{uri}/feedback/{}", f["id"].as_str().unwrap());

    let no_partner = api.send(AGENT, "DELETE", ONE, &uri, &[], None).await;
    assert_eq!(
        (no_partner.status, no_partner.module()),
        (403, "campaigns.agent_unsupported")
    );
    let no_feedback = api
        .send(AGENT, "DELETE", FEEDBACK_ONE, &fone, &[], None)
        .await;
    assert_eq!(
        (no_feedback.status, no_feedback.module()),
        (403, "campaigns.agent_unsupported")
    );
    let no_access = api
        .send(
            AGENT,
            "POST",
            ACCESS,
            &format!("{uri}:recordAccess"),
            &[("if-match", "\"1\"")],
            Some(json!({"kind": "trial", "granted_at": "2026-11-02", "length_days": 7})),
        )
        .await;
    assert_eq!(
        (no_access.status, no_access.module()),
        (403, "campaigns.agent_unsupported")
    );

    let del = api.send(ANN, "DELETE", ONE, &uri, &[], None).await;
    assert_eq!(del.status, 204);
    assert_eq!(api.get(ANN, ONE, &uri).await.status, 404);
}

#[tokio::test]
async fn an_agent_writes_directly_but_must_send_if_match() {
    let (api, key) = setup().await;
    let made = api
        .send(
            AGENT,
            "POST",
            LIST,
            &base(&key),
            &[],
            Some(json!({"person_key": "P-2", "outlet": "Agent found"})),
        )
        .await;
    assert_eq!(made.status, 201, "{}", made.body);
    let uri = format!("{}/{}", base(&key), made.body["id"].as_str().unwrap());

    let without = api
        .send(AGENT, "PATCH", ONE, &uri, &[], Some(json!({"notes": "x"})))
        .await;
    assert_eq!(
        (without.status, without.code()),
        (428, "precondition_required")
    );
    let v = etag(&api.get(AGENT, ONE, &uri).await);
    let with = api
        .send(
            AGENT,
            "PATCH",
            ONE,
            &uri,
            &[("if-match", &v)],
            Some(json!({"notes": "Seems active"})),
        )
        .await;
    assert_eq!(with.status, 200, "{}", with.body);
    let v2 = etag(&with);
    let moved = api
        .send(
            AGENT,
            "POST",
            MOVE,
            &format!("{uri}:move"),
            &[("if-match", &v2)],
            Some(json!({"stage": "contacted"})),
        )
        .await;
    assert_eq!(moved.status, 200, "{}", moved.body);
    let into = api
        .send(
            AGENT,
            "POST",
            MOVE,
            &format!("{uri}:move"),
            &[("if-match", &etag(&moved))],
            Some(json!({"stage": "access_granted"})),
        )
        .await;
    assert!(into.status == 403 || into.status == 422, "{}", into.body);
}

#[tokio::test]
async fn a_read_only_token_reads_and_never_writes() {
    let (api, key) = setup().await;
    let p = add(&api, &key, "P-1").await;
    let uri = format!("{}/{}", base(&key), p["id"].as_str().unwrap());
    assert_eq!(api.get("tok-ann-read", LIST, &base(&key)).await.status, 200);
    assert_eq!(api.get("tok-ann-read", ONE, &uri).await.status, 200);
    let w = api
        .send(
            "tok-ann-read",
            "POST",
            LIST,
            &base(&key),
            &[],
            Some(json!({"person_key": "P-2", "outlet": "A"})),
        )
        .await;
    assert_eq!((w.status, w.code()), (403, "forbidden"));
}

#[tokio::test]
async fn a_closed_campaign_refuses_every_partner_mutation_with_its_code() {
    let (api, key) = setup().await;
    let p = add(&api, &key, "P-1").await;
    let id = p["id"].as_str().unwrap().to_owned();
    let uri = format!("{}/{id}", base(&key));
    let f = quote(&api, &key, &id, "Before the close").await;
    let fone = format!("{uri}/feedback/{}", f["id"].as_str().unwrap());
    api.fx.force_status(&key, "closed").await;

    let attempts = [
        (
            "POST",
            LIST,
            base(&key),
            json!({"person_key": "P-2", "outlet": "A"}),
        ),
        ("PATCH", ONE, uri.clone(), json!({"notes": "x"})),
        (
            "POST",
            MOVE,
            format!("{uri}:move"),
            json!({"stage": "contacted"}),
        ),
        (
            "POST",
            ACCESS,
            format!("{uri}:recordAccess"),
            json!({"kind": "trial", "length_days": 7, "granted_at": "2026-11-02"}),
        ),
        (
            "POST",
            LINK,
            format!("{uri}:createLink"),
            json!({"destination_url": "https://example.com/x"}),
        ),
        (
            "POST",
            FEEDBACK,
            format!("{uri}/feedback"),
            json!({"quote": "More"}),
        ),
        ("POST", TO_TASK, format!("{fone}:toTask"), json!({})),
        (
            "POST",
            TO_PRODUCT,
            format!("{fone}:sendToProduct"),
            json!({}),
        ),
    ];
    for (method, template, target, body) in attempts {
        let r = api
            .send(ANN, method, template, &target, &[], Some(body))
            .await;
        assert_eq!(
            (r.status, r.module()),
            (409, "campaigns.closed"),
            "{method} {target}"
        );
    }
    assert_eq!(
        api.send(ANN, "DELETE", ONE, &uri, &[], None).await.status,
        409
    );
    assert_eq!(
        api.send(ANN, "DELETE", FEEDBACK_ONE, &fone, &[], None)
            .await
            .status,
        409
    );
    // Reads still work.
    assert_eq!(api.get(ANN, ONE, &uri).await.status, 200);
}

#[tokio::test]
async fn a_restricted_campaign_is_not_found_for_people_outside_it() {
    let (api, _) = setup().await;
    let c = api
        .fx
        .service
        .create(
            &api.fx.cx(member(1)),
            crate::support::create(json!({"name": "Secret outreach", "visibility": "restricted"})),
        )
        .await
        .unwrap();
    let p = add(&api, &c.key, "P-1").await;
    let uri = format!("{}/{}", base(&c.key), p["id"].as_str().unwrap());
    let bob = "tok-bob";
    assert_eq!(api.get(bob, LIST, &base(&c.key)).await.status, 404);
    assert_eq!(api.get(bob, ONE, &uri).await.status, 404);
    for (method, template, target, body) in [
        (
            "POST",
            LIST,
            base(&c.key),
            Some(json!({"person_key": "P-2", "outlet": "A"})),
        ),
        ("PATCH", ONE, uri.clone(), Some(json!({"notes": "x"}))),
        ("DELETE", ONE, uri.clone(), None),
        (
            "POST",
            MOVE,
            format!("{uri}:move"),
            Some(json!({"stage": "contacted"})),
        ),
    ] {
        let r = api.send(bob, method, template, &target, &[], body).await;
        assert_eq!(r.status, 404, "{method} {target}: {}", r.body);
    }
    // The owner still sees it.
    assert_eq!(api.get(ANN, ONE, &uri).await.status, 200);
}

#[tokio::test]
async fn the_document_names_every_partner_operation() {
    let api = Api::new().await;
    let res = tower::ServiceExt::oneshot(
        api.app.clone(),
        axum::http::Request::builder()
            .uri("/api/v1/openapi.json")
            .body(axum::body::Body::empty())
            .unwrap(),
    )
    .await
    .unwrap();
    let bytes = http_body_util::BodyExt::collect(res.into_body())
        .await
        .unwrap()
        .to_bytes();
    let doc: Value = serde_json::from_slice(&bytes).unwrap();
    let ops: Vec<String> = doc["paths"]
        .as_object()
        .unwrap()
        .values()
        .flat_map(|p| p.as_object().unwrap().values())
        .filter_map(|o| o["operationId"].as_str().map(str::to_owned))
        .collect();
    for id in [
        "campaigns_partners_list",
        "campaigns_partners_create",
        "campaigns_partners_get",
        "campaigns_partners_update",
        "campaigns_partners_delete",
        "campaigns_partners_move",
        "campaigns_partners_record_access",
        "campaigns_partners_create_link",
        "campaigns_partner_feedback_create",
        "campaigns_partner_feedback_delete",
        "campaigns_partner_feedback_to_task",
        "campaigns_partner_feedback_send_to_product",
    ] {
        assert!(ops.iter().any(|o| o == id), "missing {id}");
    }
}

#[tokio::test]
async fn the_same_idempotency_key_from_two_credentials_makes_two_people() {
    let (api, key) = setup().await;
    let headers = [("idempotency-key", "shared-key-1")];
    let one = api
        .call(
            ANN,
            "POST",
            LIST,
            &base(&key),
            &headers,
            Some(json!({"new_person": {"full_name": "Kim Fictional"}, "outlet": "Blog One"})),
        )
        .await;
    let two = api
        .call(
            "tok-admin",
            "POST",
            LIST,
            &base(&key),
            &headers,
            Some(json!({"new_person": {"full_name": "Lee Fictional"}, "outlet": "Blog Two"})),
        )
        .await;
    assert_eq!(one.status, 201, "{}", one.body);
    assert_eq!(two.status, 201, "{}", two.body);
    assert_ne!(one.body["person"]["key"], two.body["person"]["key"]);
    assert_eq!(two.body["person"]["name"], "Lee Fictional");
    // The same credential reusing the key for another request is refused, not resolved.
    let reused = api
        .call(
            ANN,
            "POST",
            LIST,
            &base(&key),
            &headers,
            Some(json!({"new_person": {"full_name": "Zed Fictional"}, "outlet": "Blog Three"})),
        )
        .await;
    assert_eq!(reused.status, 422, "{}", reused.body);
}

/// The names of the properties a schema allows, following `$ref` and `allOf`.
fn properties(doc: &Value, schema: &Value) -> Vec<String> {
    if let Some(r) = schema["$ref"].as_str() {
        let name = r.trim_start_matches("#/components/schemas/");
        return properties(doc, &doc["components"]["schemas"][name]);
    }
    let mut out: Vec<String> = schema["properties"]
        .as_object()
        .map(|m| m.keys().cloned().collect())
        .unwrap_or_default();
    for part in ["allOf", "oneOf", "anyOf"] {
        for s in schema[part].as_array().into_iter().flatten() {
            out.extend(properties(doc, s));
        }
    }
    out
}

#[tokio::test]
async fn each_partner_request_schema_has_its_own_name_and_fields() {
    let api = Api::new().await;
    let doc = api.spec.document().clone();
    for (template, method, name_prefix, field) in [
        (LIST, "POST", "Partner", "person_key"),
        (ONE, "PATCH", "Partner", "outlet"),
        (MOVE, "POST", "Partner", "stage"),
        (ACCESS, "POST", "Partner", "workspace"),
        (LINK, "POST", "Partner", "destination_url"),
        (FEEDBACK, "POST", "Partner", "quote"),
        (TO_TASK, "POST", "Partner", "title"),
    ] {
        let schema = api.spec.request_schema(method, template);
        let named = schema["$ref"].as_str().unwrap_or_default();
        let name = named.trim_start_matches("#/components/schemas/");
        assert!(
            name.starts_with(name_prefix),
            "{method} {template} body is `{name}`, not a Partner-prefixed schema"
        );
        let props = properties(&doc, &schema);
        assert!(
            props.iter().any(|p| p == field),
            "{method} {template} has {props:?}, expected `{field}`"
        );
    }
}

#[tokio::test]
async fn a_retried_mutation_replays_the_first_answer() {
    let (api, key) = setup().await;
    let p = add(&api, &key, "P-1").await;
    let id = p["id"].as_str().unwrap().to_owned();
    let uri = format!("{}/{id}", base(&key));
    let f = quote(&api, &key, &id, "The importer is slow").await;
    let fid = f["id"].as_str().unwrap().to_owned();
    let one = format!("{uri}/feedback/{fid}");
    api.fx.notes.space("space-pf", "Product feedback");
    let cases: Vec<(&str, &str, String, Value)> = vec![
        ("PATCH", ONE, uri.clone(), json!({"notes": "Warm lead"})),
        (
            "POST",
            MOVE,
            format!("{uri}:move"),
            json!({"stage": "contacted"}),
        ),
        (
            "POST",
            ACCESS,
            format!("{uri}:recordAccess"),
            json!({"kind": "trial", "length_days": 14, "workspace": "Acme Test", "granted_at": "2026-11-02"}),
        ),
        (
            "POST",
            LINK,
            format!("{uri}:createLink"),
            json!({"destination_url": "https://example.com/landing"}),
        ),
        (
            "POST",
            FEEDBACK,
            format!("{uri}/feedback"),
            json!({"quote": "Another quote", "source": "Call"}),
        ),
        (
            "POST",
            TO_TASK,
            format!("{one}:toTask"),
            json!({"title": "Speed up the importer"}),
        ),
        (
            "POST",
            TO_PRODUCT,
            format!("{one}:sendToProduct"),
            json!({}),
        ),
    ];
    for (n, (method, template, path, body)) in cases.into_iter().enumerate() {
        let k = format!("replay-key-{n}");
        let headers = [("idempotency-key", k.as_str())];
        let first = api
            .call(ANN, method, template, &path, &headers, Some(body.clone()))
            .await;
        assert!(first.status < 300, "{method} {template}: {}", first.body);
        let again = api
            .call(ANN, method, template, &path, &headers, Some(body))
            .await;
        assert_eq!(
            again.status, first.status,
            "{method} {template}: {}",
            again.body
        );
        assert_eq!(again.body, first.body, "{method} {template}");
    }
}

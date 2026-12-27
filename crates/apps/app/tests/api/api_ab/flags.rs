//! The flag, audience, attribute, layer and SDK client routes through the composed application
//! (DT10 A10/A11): create, read, patch with `If-Match`, rules per environment, the production
//! permission, the kill switch, restore, archive and the change history.
use super::fixture::World;
use serde_json::{Value, json};

const FLAGS: &str = "/api/v1/ab/flags";
const ONE: &str = "/api/v1/ab/flags/{key}";

fn flag_body(slug: &str) -> Value {
    json!({"key": slug, "description": "Pricing page default", "flag_type": "string", "default_value": "monthly"})
}

#[tokio::test]
async fn a_flag_goes_from_creation_through_rules_kill_restore_and_archive() {
    let w = World::new().await;
    let (maya, tom) = (&w.maya, &w.tom);

    let r = w
        .send(
            tom,
            "POST",
            FLAGS,
            FLAGS,
            &[],
            Some(flag_body("pricing-default")),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.body);
    assert_eq!(r.body["key"], "FF-1");
    assert_eq!(r.body["slug"], "pricing-default");
    assert_eq!(r.header("location"), Some("/api/v1/ab/flags/FF-1"));
    assert!(r.header("etag").is_some());
    assert_eq!(r.body["environments"][0]["environment"], "production");

    // A wrong-typed default and a taken key are refused with the problem codes.
    let (s, b) = w
        .call(
            tom,
            "POST",
            FLAGS,
            FLAGS,
            Some(json!({"key": "other-flag", "flag_type": "boolean", "default_value": "yes"})),
        )
        .await;
    assert_eq!(s, 422, "{b}");
    assert_eq!(b["errors"][0]["pointer"], "/default_value");
    let (s, b) = w
        .call(
            tom,
            "POST",
            FLAGS,
            FLAGS,
            Some(flag_body("pricing-default")),
        )
        .await;
    assert_eq!(s, 409, "{b}");
    assert_eq!(b["existing"], "FF-1");

    // Read by key and by slug; list with a state filter.
    for key in ["FF-1", "pricing-default"] {
        let (s, b) = w.get(maya, ONE, &format!("{FLAGS}/{key}")).await;
        assert_eq!(s, 200, "{b}");
        assert_eq!(b["id"], r.body["id"]);
    }
    let (s, b) = w.get(tom, FLAGS, &format!("{FLAGS}?state=active")).await;
    assert_eq!(s, 200, "{b}");
    assert_eq!(b["items"].as_array().unwrap().len(), 1);
    let (s, b) = w.get(tom, FLAGS, &format!("{FLAGS}?state=gone")).await;
    assert_eq!(s, 400, "{b}");
    let (s, b) = w.get(tom, FLAGS, &format!("{FLAGS}?state=archived")).await;
    assert_eq!(s, 200, "{b}");
    assert!(b["items"].as_array().unwrap().is_empty());

    // A patch honours If-Match.
    let etag = r.header("etag").unwrap().to_owned();
    let uri = format!("{FLAGS}/FF-1");
    let patched = w
        .send(
            tom,
            "PATCH",
            ONE,
            &uri,
            &[("if-match", &etag)],
            Some(json!({"description": "The pricing page's default plan"})),
        )
        .await;
    assert_eq!(patched.status, 200, "{}", patched.body);
    let stale = w
        .send(
            tom,
            "PATCH",
            ONE,
            &uri,
            &[("if-match", &etag)],
            Some(json!({"description": "x"})),
        )
        .await;
    assert_eq!(stale.status, 412, "{}", stale.body);

    // Rules: staging for any member; production only with the permission (admin has it).
    let rules = "/api/v1/ab/flags/{key}/rules/{environment}";
    let body = json!({"rules": [
        {"kind": "force", "condition": {"country": "DE"}, "value": "annual"},
        {"kind": "rollout", "value": "annual", "coverage": 0.25}
    ]});
    let (s, b) = w
        .call(
            tom,
            "PATCH",
            rules,
            &format!("{FLAGS}/FF-1/rules/staging"),
            Some(body.clone()),
        )
        .await;
    assert_eq!(s, 200, "{b}");
    assert_eq!(b["environments"][1]["rules"].as_array().unwrap().len(), 2);
    let (s, b) = w
        .call(
            tom,
            "PATCH",
            rules,
            &format!("{FLAGS}/FF-1/rules/production"),
            Some(body.clone()),
        )
        .await;
    assert_eq!(s, 403, "{b}");
    let (s, b) = w
        .call(
            tom,
            "PATCH",
            rules,
            &format!("{FLAGS}/FF-1/rules/staging"),
            Some(json!({"rules": [{"kind": "force", "condition": {"country": {"$wat": 1}}, "value": "x"}]})),
        )
        .await;
    assert_eq!(s, 422, "{b}");
    assert_eq!(b["errors"][0]["pointer"], "/rules/0/condition/country/$wat");
    let (s, b) = w
        .call(
            maya,
            "PATCH",
            rules,
            &format!("{FLAGS}/FF-1/rules/production"),
            Some(body),
        )
        .await;
    assert_eq!(s, 200, "{b}");

    // The kill switch is for reviewers and admins.
    let kill_t = "/api/v1/ab/flags/{key}:kill";
    let kill_body =
        json!({"environment": "production", "value": "monthly", "reason": "Checkout broke"});
    let (s, b) = w
        .call(
            tom,
            "POST",
            kill_t,
            &format!("{FLAGS}/FF-1:kill"),
            Some(kill_body.clone()),
        )
        .await;
    assert_eq!(s, 403, "{b}");
    let (s, b) = w
        .call(
            maya,
            "POST",
            kill_t,
            &format!("{FLAGS}/FF-1:kill"),
            Some(kill_body),
        )
        .await;
    assert_eq!(s, 200, "{b}");
    assert_eq!(b["killed"], true);
    assert_eq!(b["environments"][0]["rules"][0]["id"], "kill");
    let restore_t = "/api/v1/ab/flags/{key}:restore";
    let (s, b) = w
        .call(
            maya,
            "POST",
            restore_t,
            &format!("{FLAGS}/FF-1:restore"),
            Some(json!({"environment": "production"})),
        )
        .await;
    assert_eq!(s, 200, "{b}");
    assert_eq!(b["killed"], false);

    // History and archive.
    let (s, b) = w
        .get(
            tom,
            "/api/v1/ab/flags/{key}/changes",
            &format!("{FLAGS}/FF-1/changes"),
        )
        .await;
    assert_eq!(s, 200, "{b}");
    assert_eq!(b.as_array().unwrap().len(), 4, "{b}");
    assert_eq!(b[0]["environment"], "production");
    let (s, b) = w
        .call(
            tom,
            "POST",
            "/api/v1/ab/flags/{key}:archive",
            &format!("{FLAGS}/FF-1:archive"),
            None,
        )
        .await;
    assert_eq!(s, 200, "{b}");
    assert_eq!(b["state"], "archived");
    let (s, b) = w.get(tom, ONE, &format!("{FLAGS}/FF-404")).await;
    assert_eq!(s, 404, "{b}");
}

#[tokio::test]
async fn audiences_attributes_layers_and_clients_answer_and_validate() {
    let w = World::new().await;
    let tom = &w.tom;
    for (template, uri) in [
        ("/api/v1/ab/audiences", "/api/v1/ab/audiences"),
        ("/api/v1/ab/layers", "/api/v1/ab/layers"),
        ("/api/v1/ab/sdk-clients", "/api/v1/ab/sdk-clients"),
    ] {
        let (s, b) = w.get(tom, template, uri).await;
        assert_eq!(s, 200, "{uri}: {b}");
        assert!(b["items"].as_array().unwrap().is_empty());
    }
    // No analytics property exists in the composed app yet, so these are field errors.
    for (template, body) in [
        (
            "/api/v1/ab/audiences",
            json!({"name": "DE", "property": "nope", "condition": {}}),
        ),
        (
            "/api/v1/ab/attributes",
            json!({"property": "nope", "name": "seats", "attribute_type": "number"}),
        ),
        (
            "/api/v1/ab/layers",
            json!({"property": "nope", "key": "pricing-page"}),
        ),
        (
            "/api/v1/ab/sdk-clients",
            json!({"property": "nope", "environment": "staging", "kind": "browser"}),
        ),
    ] {
        let (s, b) = w.call(tom, "POST", template, template, Some(body)).await;
        assert_eq!(s, 422, "{template}: {b}");
        assert_eq!(b["errors"][0]["pointer"], "/property");
    }
    let (s, b) = w
        .get(
            tom,
            "/api/v1/ab/attributes",
            "/api/v1/ab/attributes?property=nope",
        )
        .await;
    assert_eq!(s, 422, "{b}");
    let (s, b) = w
        .call(
            tom,
            "POST",
            "/api/v1/ab/sdk-clients/{client_key}:revoke",
            "/api/v1/ab/sdk-clients/sdk-0000000000000000:revoke",
            None,
        )
        .await;
    assert_eq!(s, 404, "{b}");
}

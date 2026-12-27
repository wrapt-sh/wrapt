//! The company, deal and people queries through the composed app (CC4 C1, D5): every declared
//! field, the views, soft-deleted rows, and the per-viewer next-action fields.
use super::fixture::{World, keys};
use crate::support::{MAYA, TOM};
use serde_json::{Value, json};

const COMPANIES: &str = "/api/v1/companies";
const DEALS: &str = "/api/v1/deals";
const PEOPLE: &str = "/api/v1/people";

async fn list(w: &World, template: &str, query: &str) -> Value {
    let uri = format!("{template}?{query}");
    let (s, b) = w.get(&w.maya, template, &uri).await;
    assert_eq!(s, 200, "{uri}: {b}");
    b
}

async fn list_keys(w: &World, template: &str, query: &str) -> Vec<String> {
    keys(&list(w, template, query).await)
}

/// Kestrel (C-1, D-1 inbound, Maya), Tessellate (C-2, no deal), Driftwood (C-3, D-2 demo, Tom).
async fn three_companies(w: &World) {
    w.company(json!({
        "name": "Kestrel Robotics", "website": "kestrel-robotics.example", "source": "Conference",
        "owner_id": MAYA, "deal": {"owner_id": MAYA},
        "custom": {"seats": 30, "org_size": 120, "use_cases": ["Operations", "Training"], "existing_customer": true}
    }))
    .await;
    w.company(json!({
        "name": "Tessellate AI", "website": "tessellate.example",
        "custom": {"seats": 5, "use_cases": ["Sales"]}
    }))
    .await;
    w.company(json!({
        "name": "Driftwood CMS", "website": "driftwood.example", "owner_id": TOM,
        "deal": {"stage": "demo", "owner_id": TOM},
        "custom": {"seats": 12, "use_cases": ["Operations"], "industry": ["Retail"],
                   "regions": ["Europe"], "languages": ["English"]}
    }))
    .await;
}

/// `custom.existing_customer` is a flag that is never NULL, so a negated filter keeps the companies
/// without the key.
#[tokio::test]
async fn the_company_flag_filters_over_absent_false_and_true() {
    let w = World::new().await;
    for (name, custom) in [
        ("Kestrel Robotics", json!({"existing_customer": true})),
        ("Tessellate AI", json!({"existing_customer": false})),
        ("Driftwood CMS", json!({})),
    ] {
        w.company(json!({"name": name, "custom": custom, "deal": {}}))
            .await;
    }
    let sorted = |mut v: Vec<String>| {
        v.sort();
        v
    };
    for (q, expected) in [
        ("q=custom.existing_customer:true", vec!["C-1"]),
        ("q=custom.existing_customer:false", vec!["C-2", "C-3"]),
        ("q=-custom.existing_customer:true", vec!["C-2", "C-3"]),
        ("q=-custom.existing_customer:false", vec!["C-1"]),
    ] {
        assert_eq!(sorted(list_keys(&w, COMPANIES, q).await), expected, "{q}");
    }
    // The deal cards carry the flag and the badge.
    let deals = list(&w, DEALS, "").await;
    let by = |key: &str| -> Value {
        deals["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["company"] == key)
            .unwrap()
            .clone()
    };
    assert_eq!(by("C-1")["existing_customer"], json!(true));
    assert_eq!(by("C-1")["customer_badge"], json!("Customer"));
    for key in ["C-2", "C-3"] {
        assert_eq!(by(key)["existing_customer"], json!(false), "{key}");
        assert_eq!(by(key)["customer_badge"], Value::Null, "{key}");
    }
}

#[tokio::test]
async fn every_company_field_filters_and_sorts_as_declared() {
    let w = World::new().await;
    three_companies(&w).await;
    for (q, expected) in [
        ("q=custom.use_cases:Operations", vec!["C-3", "C-1"]),
        // An allow_other value is stored and found like a listed one.
        ("q=custom.use_cases:Training", vec!["C-1"]),
        ("q=custom.existing_customer:true", vec!["C-1"]),
        ("q=custom.existing_customer:false", vec!["C-3", "C-2"]),
        ("q=custom.seats%3E10", vec!["C-3", "C-1"]),
        ("q=custom.org_size%3E100", vec!["C-1"]),
        ("q=custom.industry:Retail", vec!["C-3"]),
        ("q=custom.regions:Europe", vec!["C-3"]),
        ("q=custom.languages:English", vec!["C-3"]),
        ("q=owner:@me", vec!["C-1"]),
        ("q=stage:demo", vec!["C-3"]),
        ("q=has_open_deal:false", vec!["C-2"]),
        ("q=deal_owner:@me", vec!["C-1"]),
        ("q=status:active", vec!["C-3", "C-1", "C-2"]),
        ("q=origin:manual", vec!["C-3", "C-1", "C-2"]),
        ("q=relationship:prospect", vec!["C-3", "C-1"]),
        ("q=source:conference", vec!["C-1"]),
        ("q=kestrel", vec!["C-1"]),
        // Text search covers the domains.
        ("q=%22driftwood.example%22", vec!["C-3"]),
        ("q=name:tess", vec!["C-2"]),
    ] {
        assert_eq!(list_keys(&w, COMPANIES, q).await, expected, "{q}");
    }
    for (sort, expected) in [
        ("-custom.seats", vec!["C-1", "C-3", "C-2"]),
        ("custom.seats", vec!["C-2", "C-3", "C-1"]),
        ("-name", vec!["C-2", "C-1", "C-3"]),
        ("custom.org_size", vec!["C-1", "C-2", "C-3"]),
    ] {
        let q = format!("sort={sort}");
        let got = list_keys(&w, COMPANIES, &q).await;
        // Nulls sort last whichever way; compare the non-null prefix only for org_size.
        if sort == "custom.org_size" {
            assert_eq!(got[0], expected[0], "{q}");
        } else {
            assert_eq!(got, expected, "{q}");
        }
    }
    // Instants and the activity date sort; the summary row feeds `last_activity_at`.
    sqlx::query("INSERT INTO crm.company_summary (company_id, last_activity_at, refreshed_at) SELECT id, now() - make_interval(days => number::int), now() FROM crm.company")
        .execute(w.t.test.admin())
        .await
        .unwrap();
    assert_eq!(
        list_keys(&w, COMPANIES, "sort=-last_activity_at").await,
        vec!["C-1", "C-2", "C-3"]
    );
    for sort in ["created_at", "-updated_at", "last_activity_at"] {
        assert_eq!(
            list(&w, COMPANIES, &format!("sort={sort}")).await["items"]
                .as_array()
                .unwrap()
                .len(),
            3
        );
    }
    // The row carries what the list shows.
    let page = list(&w, COMPANIES, "q=kestrel").await;
    let row = &page["items"][0];
    assert_eq!(row["primary_domain"], "kestrel-robotics.example");
    assert_eq!(row["deal"], "D-1");
    assert_eq!(row["stage"], "inbound");
    assert_eq!(row["seats"], 30);
    assert_eq!(row["relationship"], "prospect");
    // The structured form, with a group-less AST and a cursor round trip.
    let (s, b) = w
        .call(
            &w.maya,
            "POST",
            "/api/v1/companies:query",
            "/api/v1/companies:query",
            Some(json!({
                "filter": {"field": "custom.use_cases", "op": "contains_any", "value": ["Operations"]},
                "sort": [{"field": "name", "dir": "asc"}], "limit": 1
            })),
        )
        .await;
    assert_eq!(s, 200, "{b}");
    assert_eq!(keys(&b), vec!["C-3"]);
    let cursor = b["next_cursor"].as_str().unwrap().to_owned();
    let (s, b) = w
        .call(
            &w.maya,
            "POST",
            "/api/v1/companies:query",
            "/api/v1/companies:query",
            Some(json!({
                "filter": {"field": "custom.use_cases", "op": "contains_any", "value": ["Operations"]},
                "sort": [{"field": "name", "dir": "asc"}], "limit": 1, "cursor": cursor
            })),
        )
        .await;
    assert_eq!(s, 200, "{b}");
    assert_eq!(keys(&b), vec!["C-1"]);
}

#[tokio::test]
async fn the_views_partition_companies_and_deleted_rows_are_never_listed() {
    let w = World::new().await;
    // C-1 has an open deal, C-2 nothing, C-3 an owner, C-4 a recent meeting, C-5 an old one,
    // C-6 is hidden, C-7 is deleted.
    w.company(json!({"name": "Alpha", "deal": {}})).await;
    w.company(json!({"name": "Bravo"})).await;
    w.company(json!({"name": "Charlie", "owner_id": TOM})).await;
    w.company(json!({"name": "Delta"})).await;
    w.company(json!({"name": "Echo"})).await;
    w.company(json!({"name": "Foxtrot", "deal": {}})).await;
    w.company(json!({"name": "Golf", "deal": {}})).await;
    let (s, b) = w
        .call(
            &w.maya,
            "PATCH",
            "/api/v1/companies/{key}",
            "/api/v1/companies/C-6",
            Some(json!({"status": "hidden"})),
        )
        .await;
    assert_eq!(s, 200, "{b}");
    let (s, _) = w
        .call(
            &w.maya,
            "DELETE",
            "/api/v1/companies/{key}",
            "/api/v1/companies/C-7",
            None,
        )
        .await;
    assert_eq!(s, 204);
    sqlx::query(
        "INSERT INTO crm.company_summary (company_id, last_meeting_at, refreshed_at) \
         SELECT id, CASE number WHEN 4 THEN now() - interval '30 days' ELSE now() - interval '200 days' END, now() \
         FROM crm.company WHERE number IN (4, 5)",
    )
    .execute(w.t.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO crm.company_summary (company_id, next_meeting_at, refreshed_at) \
         SELECT id, now() + interval '10 days', now() FROM crm.company WHERE number = 2",
    )
    .execute(w.t.test.admin())
    .await
    .unwrap();
    let relevant = list_keys(&w, COMPANIES, "view=relevant").await;
    assert_eq!(relevant, vec!["C-1", "C-2", "C-3", "C-4"]);
    let all = list_keys(&w, COMPANIES, "view=all").await;
    assert_eq!(all, vec!["C-1", "C-2", "C-3", "C-4", "C-5"]);
    assert_eq!(list_keys(&w, COMPANIES, "view=hidden").await, vec!["C-6"]);
    // No view means no view filter, and still no deleted row.
    let none = list_keys(&w, COMPANIES, "").await;
    assert_eq!(none.len(), 6);
    assert!(!none.contains(&"C-7".to_owned()));
    let (s, b) = w
        .call(
            &w.maya,
            "POST",
            "/api/v1/companies:query",
            "/api/v1/companies:query?view=hidden",
            Some(json!({})),
        )
        .await;
    assert_eq!(s, 200, "{b}");
    assert_eq!(keys(&b), vec!["C-6"]);
    // An unknown view is an invalid query.
    let (s, b) = w
        .get(&w.maya, COMPANIES, "/api/v1/companies?view=nope")
        .await;
    assert_eq!(s, 400, "{b}");
    assert_eq!(b["code"], "invalid_query");
    let (s, b) = w
        .get(
            &w.maya,
            "/api/v1/companies/views",
            "/api/v1/companies/views",
        )
        .await;
    assert_eq!(s, 200, "{b}");
    let views = b.as_array().unwrap();
    assert_eq!(
        views
            .iter()
            .map(|v| v["key"].as_str().unwrap())
            .collect::<Vec<_>>(),
        vec!["relevant", "all", "hidden", "customers"]
    );
    assert_eq!(views[0]["default"], true);
    assert_eq!(views[1]["default"], false);
}

#[tokio::test]
async fn email_is_not_a_query_field() {
    let w = World::new().await;
    w.company(json!({"name": "Kestrel Robotics"})).await;
    for (template, uri) in [
        (PEOPLE, "/api/v1/people?q=email:jonas"),
        (COMPANIES, "/api/v1/companies?q=email:jonas"),
        (DEALS, "/api/v1/deals?q=email:jonas"),
    ] {
        let (s, b) = w.get(&w.maya, template, uri).await;
        assert_eq!(s, 400, "{uri}: {b}");
        assert_eq!(b["code"], "invalid_query", "{b}");
    }
    let (s, b) = w
        .call(
            &w.maya,
            "POST",
            "/api/v1/people:query",
            "/api/v1/people:query",
            Some(json!({"filter": {"field": "email", "op": "contains", "value": "jonas"}})),
        )
        .await;
    assert_eq!(s, 400, "{b}");
    assert_eq!(b["code"], "invalid_query");
}

#[tokio::test]
async fn deals_and_people_filter_and_sort_as_declared() {
    let w = World::new().await;
    three_companies(&w).await;
    // No price and no typed value means no value (ADR-0111 CP3c): the value filters and the
    // value sort read typed ones.
    for (deal, cents) in [("D-1", 180_000), ("D-2", 72_000)] {
        let (s, b) = w
            .call(
                &w.maya,
                "PATCH",
                "/api/v1/deals/{key}",
                &format!("/api/v1/deals/{deal}"),
                Some(json!({"value_cents": cents})),
            )
            .await;
        assert_eq!(s, 200, "{b}");
    }
    for (q, expected) in [
        ("q=stage:demo", vec!["D-2"]),
        ("q=stage:inbound", vec!["D-1"]),
        ("q=company:C-1", vec!["D-1"]),
        ("q=pipeline:sales", vec!["D-1", "D-2"]),
        ("q=stage_kind:open", vec!["D-1", "D-2"]),
        ("q=status:open", vec!["D-1", "D-2"]),
        ("q=owner:@me", vec!["D-1"]),
        ("q=value%3E=100000", vec!["D-1"]),
        ("q=value%3C100000", vec!["D-2"]),
        ("q=company_status:active", vec!["D-1", "D-2"]),
        ("q=kestrel", vec!["D-1"]),
        ("q=has_next_action:true", vec![]),
        ("q=has_next_action:false", vec!["D-1", "D-2"]),
        ("q=custom.pilot_start%3E2026-01-01", vec![]),
    ] {
        assert_eq!(list_keys(&w, DEALS, q).await, expected, "{q}");
    }
    let by_value = list_keys(&w, DEALS, "sort=-value").await;
    assert_eq!(by_value, vec!["D-1", "D-2"]);
    let cards = list(&w, DEALS, "q=stage:demo").await;
    let card = &cards["items"][0];
    assert_eq!(card["deal"], "D-2");
    assert_eq!(card["company"], "C-3");
    assert_eq!(card["company_name"], "Driftwood CMS");
    assert_eq!(card["seats"], 12);
    assert_eq!(card["use_cases"], json!(["Operations"]));
    assert_eq!(card["stage"], "demo");
    assert_eq!(card["task_count"], 0);
    // Closed deals stay queryable, newest closure first.
    let (s, _) = w
        .call(
            &w.maya,
            "POST",
            "/api/v1/deals/{key}:close",
            "/api/v1/deals/D-1:close",
            Some(json!({"outcome": "lost", "reason": "No budget"})),
        )
        .await;
    assert_eq!(s, 200);
    assert_eq!(list_keys(&w, DEALS, "q=status:lost").await, vec!["D-1"]);
    assert_eq!(
        list_keys(&w, DEALS, "sort=-closed_at&q=stage_kind:lost").await,
        vec!["D-1"]
    );
    // A deleted company takes its deals out of every list.
    let (s, _) = w
        .call(
            &w.maya,
            "DELETE",
            "/api/v1/companies/{key}",
            "/api/v1/companies/C-3",
            None,
        )
        .await;
    assert_eq!(s, 204);
    assert_eq!(list_keys(&w, DEALS, "").await, vec!["D-1"]);

    // People: created, affiliated, found by name, title and company; never by email.
    let admin = w.cx(MAYA);
    w.t.app
        .platform
        .identity
        .grant_data_class(
            &admin,
            wrapt_identity::GrantTarget::User(MAYA),
            wrapt_core::principal::DataClass::CrmPii,
            "support",
            None,
        )
        .await
        .unwrap();
    for (name, email) in [
        ("Mara Example", "mara@kestrel-robotics.example"),
        ("Jonas Example", "jonas@driftwood.example"),
    ] {
        let (s, b) = w
            .call(
                &w.maya,
                "POST",
                "/api/v1/people",
                "/api/v1/people",
                Some(json!({"full_name": name, "emails": [{"email": email}]})),
            )
            .await;
        assert_eq!(s, 201, "{b}");
    }
    let (s, b) = w
        .call(
            &w.maya,
            "POST",
            "/api/v1/companies/{key}/contacts",
            "/api/v1/companies/C-1/contacts",
            Some(json!({"person": "P-1", "title": "QA lead", "is_primary_contact": true})),
        )
        .await;
    assert_eq!(s, 201, "{b}");
    for (q, expected) in [
        ("", vec!["P-2", "P-1"]),
        ("q=mara", vec!["P-1"]),
        ("q=name:jonas", vec!["P-2"]),
        ("q=title:qa", vec!["P-1"]),
        ("q=company:C-1", vec!["P-1"]),
        ("q=status:active", vec!["P-2", "P-1"]),
    ] {
        assert_eq!(list_keys(&w, PEOPLE, q).await, expected, "{q}");
    }
    let row = &list(&w, PEOPLE, "q=mara").await["items"][0];
    assert_eq!(row["full_name"], "Mara Example");
    assert_eq!(row["title"], "QA lead");
    assert_eq!(row["company"]["key"], "C-1");
    assert_eq!(row["company"]["name"], "Kestrel Robotics");
    assert_eq!(row["pii_masked"], false);
    // Tom holds no class: the row says its emails are masked.
    let (s, b) = w.get(&w.tom, PEOPLE, "/api/v1/people?q=mara").await;
    assert_eq!(s, 200, "{b}");
    assert_eq!(b["items"][0]["pii_masked"], true);
    assert!(!b.to_string().contains("mara@"));
    // Erased persons are excluded unless the query asks for them.
    sqlx::query("UPDATE crm.person SET status = 'erased', full_name = NULL, phone = NULL, linkedin_url = NULL WHERE number = 2")
        .execute(w.t.test.admin())
        .await
        .unwrap();
    assert_eq!(list_keys(&w, PEOPLE, "").await, vec!["P-1"]);
    assert_eq!(list_keys(&w, PEOPLE, "q=status:erased").await, vec!["P-2"]);
    let erased = &list(&w, PEOPLE, "q=status:erased").await["items"][0];
    assert_eq!(erased["full_name"], "Erased person");
}

#[tokio::test]
async fn people_filter_by_the_owner_of_their_primary_company() {
    let w = World::new().await;
    // C-1 is Maya's, C-2 has no owner, C-3 is Tom's.
    three_companies(&w).await;
    for name in [
        "Mara Example",
        "Jonas Example",
        "Nora Example",
        "Solo Example",
    ] {
        let (s, b) = w
            .call(
                &w.maya,
                "POST",
                "/api/v1/people",
                "/api/v1/people",
                Some(json!({"full_name": name})),
            )
            .await;
        assert_eq!(s, 201, "{b}");
    }
    // P-1 Mara: C-1 only. P-2 Jonas: a side role at C-1, primary at C-3. P-3 Nora: C-2, which
    // has no owner. P-4 Solo: no company at all.
    for (company, person, primary) in [
        ("C-1", "P-1", true),
        ("C-1", "P-2", false),
        ("C-3", "P-2", true),
        ("C-2", "P-3", true),
    ] {
        let (s, b) = w
            .call(
                &w.maya,
                "POST",
                "/api/v1/companies/{key}/contacts",
                &format!("/api/v1/companies/{company}/contacts"),
                Some(json!({"person": person, "is_primary_contact": primary})),
            )
            .await;
        assert_eq!(s, 201, "{b}");
    }
    assert_eq!(list_keys(&w, PEOPLE, "q=owner:@me").await, vec!["P-1"]);
    let (s, tom) = w.get(&w.tom, PEOPLE, "/api/v1/people?q=owner:@me").await;
    assert_eq!(s, 200, "{tom}");
    let keys: Vec<&str> = tom["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["key"].as_str().unwrap())
        .collect();
    assert_eq!(keys, vec!["P-2"], "{tom}");
    // People of an unowned company (P-3) and without a company (P-4) are in neither owner's list.
    assert_eq!(list_keys(&w, PEOPLE, "sort=name").await.len(), 4);
    // The filter combines with the others, and nobody changes the rows' shape.
    assert_eq!(
        list_keys(&w, PEOPLE, "q=owner:@me%20mara").await,
        vec!["P-1"]
    );
    assert_eq!(
        list_keys(&w, PEOPLE, "q=owner:@me%20jonas").await,
        Vec::<&str>::new()
    );
}

#[tokio::test]
async fn next_action_fields_and_cards_are_per_viewer() {
    let w = World::new().await;
    three_companies(&w).await;
    // Two tasks Maya creates: one visible to the organisation, one restricted to her.
    let open = w.task(json!({"title": "Follow up with Kestrel"})).await;
    let secret = w
        .task(json!({"title": "Fictional restricted call", "visibility": "restricted"}))
        .await;
    w.link_task(&open, 1, Some(1), "follow_up", Some("2026-11-02"))
        .await;
    w.link_task(&secret, 3, Some(2), "meeting", Some("2026-11-09"))
        .await;
    // Maya reads both; Tom reads only the open one.
    for (who, expected_any, expected_meeting) in [
        (&w.maya, vec!["D-1", "D-2"], vec!["D-2"]),
        (&w.tom, vec!["D-1"], vec![]),
    ] {
        let q = "q=has_next_action:true";
        let (s, b) = w
            .get(who, DEALS, &format!("/api/v1/deals?{q}&sort=rank"))
            .await;
        assert_eq!(s, 200, "{b}");
        let mut got = keys(&b);
        got.sort();
        assert_eq!(got, expected_any);
        let (_, b) = w
            .get(who, DEALS, "/api/v1/deals?q=next_action_kind:meeting")
            .await;
        assert_eq!(keys(&b), expected_meeting);
        let (_, b) = w
            .get(who, DEALS, "/api/v1/deals?q=next_action_due%3C2026-11-05")
            .await;
        assert_eq!(keys(&b), vec!["D-1"]);
    }
    // The card and the deal show the next action only to who can read the task.
    let (_, maya_card) = w.get(&w.maya, DEALS, "/api/v1/deals?q=company:C-3").await;
    assert_eq!(
        maya_card["items"][0]["next_action"]["task_key"],
        secret["key"]
    );
    assert_eq!(maya_card["items"][0]["next_action"]["kind"], "meeting");
    assert_eq!(maya_card["items"][0]["task_count"], 1);
    let (_, tom_card) = w.get(&w.tom, DEALS, "/api/v1/deals?q=company:C-3").await;
    assert_eq!(tom_card["items"][0]["next_action"], Value::Null);
    assert_eq!(tom_card["items"][0]["task_count"], 0);
    let (_, tom_deal) = w
        .get(&w.tom, "/api/v1/deals/{key}", "/api/v1/deals/D-2")
        .await;
    assert_eq!(tom_deal["next_action"], Value::Null);
    let (_, maya_deal) = w
        .get(&w.maya, "/api/v1/deals/{key}", "/api/v1/deals/D-2")
        .await;
    assert_eq!(maya_deal["next_action"]["task_key"], secret["key"]);
    let (_, tom_company) = w
        .get(&w.tom, "/api/v1/companies/{key}", "/api/v1/companies/C-1")
        .await;
    assert_eq!(tom_company["deal"]["next_action"]["task_key"], open["key"]);
    // A task narrowed after projection disappears for Tom at once.
    sqlx::query("UPDATE graph.entity SET visibility = 'restricted', acl_principals = ARRAY[$2::uuid] WHERE id = $1")
        .bind(open["id"].as_str().unwrap().parse::<uuid::Uuid>().unwrap())
        .bind(MAYA.as_uuid())
        .execute(w.t.test.admin())
        .await
        .unwrap();
    let (_, b) = w
        .get(&w.tom, DEALS, "/api/v1/deals?q=has_next_action:true")
        .await;
    assert_eq!(keys(&b), Vec::<String>::new());
    let (_, tom_company) = w
        .get(&w.tom, "/api/v1/companies/{key}", "/api/v1/companies/C-1")
        .await;
    assert_eq!(tom_company["deal"]["next_action"], Value::Null);
    // Nothing the CRM emitted names a task.
    w.drain().await;
    let leaked: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM events.outbox WHERE type LIKE 'crm.%' AND (payload::text ~ 'T-[0-9]+' OR facets::text ~ 'T-[0-9]+')",
    )
    .fetch_one(w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(leaked, 0);
}

#[tokio::test]
async fn company_and_person_rows_carry_the_list_columns() {
    let w = World::new().await;
    three_companies(&w).await;
    // A closed-only company, and one that was open, closed and has no deal now.
    w.company(json!({"name": "Echo Works", "deal": {}, "custom": {"use_cases": ["Marketing"]}}))
        .await;
    let (s, b) = w
        .call(
            &w.maya,
            "POST",
            "/api/v1/deals/{key}:close",
            "/api/v1/deals/D-3:close",
            Some(json!({"outcome": "won"})),
        )
        .await;
    assert_eq!(s, 200, "{b}");
    sqlx::query("UPDATE crm.deal SET value_cents = 450000 WHERE number = 1")
        .execute(w.t.test.admin())
        .await
        .unwrap();
    let open = w.task(json!({"title": "Follow up with Kestrel"})).await;
    let secret = w
        .task(json!({"title": "Fictional restricted call", "visibility": "restricted"}))
        .await;
    w.link_task(&open, 1, Some(1), "follow_up", Some("2026-11-02"))
        .await;
    w.link_task(&secret, 3, Some(2), "meeting", Some("2026-11-09"))
        .await;
    let rows = |b: &Value, key: &str| -> Value {
        b["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["key"] == key)
            .unwrap_or_else(|| panic!("no {key}: {b}"))
            .clone()
    };
    let maya = list(&w, COMPANIES, "").await;
    let kestrel = rows(&maya, "C-1");
    assert_eq!(kestrel["deal"], "D-1");
    assert_eq!(kestrel["value_cents"], 450000);
    assert_eq!(kestrel["use_cases"], json!(["Operations", "Training"]));
    assert_eq!(kestrel["next_action"]["task_key"], open["key"]);
    assert_eq!(kestrel["next_action"]["kind"], "follow_up");
    assert_eq!(kestrel["next_action"]["due"], "2026-11-02");
    assert_eq!(kestrel["closed_deal"], Value::Null);
    assert_eq!(rows(&maya, "C-3")["next_action"]["task_key"], secret["key"]);
    // No deal at all: empty agents list, nothing else.
    let tess = rows(&maya, "C-2");
    assert_eq!(tess["use_cases"], json!(["Sales"]));
    assert_eq!(tess["deal"], Value::Null);
    assert_eq!(tess["value_cents"], Value::Null);
    assert_eq!(tess["closed_deal"], Value::Null);
    // A closed-only company: deal and stage stay the open deal's; the closed one is separate.
    let echo = rows(&maya, "C-4");
    assert_eq!(echo["deal"], Value::Null);
    assert_eq!(echo["stage"], Value::Null);
    assert_eq!(echo["closed_deal"], "D-3");
    assert_eq!(echo["closed_stage"], "won");
    assert_eq!(echo["next_action"], Value::Null);
    assert_eq!(echo["use_cases"], json!(["Marketing"]));
    // Tom cannot read the restricted task: the row shows no next action for it.
    let (s, tom) = w.get(&w.tom, COMPANIES, "/api/v1/companies").await;
    assert_eq!(s, 200, "{tom}");
    assert_eq!(rows(&tom, "C-3")["next_action"], Value::Null);
    assert_eq!(rows(&tom, "C-1")["next_action"]["task_key"], open["key"]);
    assert!(!tom.to_string().contains(secret["key"].as_str().unwrap()));

    // People: the primary email, masked without the class.
    w.t.app
        .platform
        .identity
        .grant_data_class(
            &w.cx(MAYA),
            wrapt_identity::GrantTarget::User(MAYA),
            wrapt_core::principal::DataClass::CrmPii,
            "support",
            None,
        )
        .await
        .unwrap();
    let (s, b) = w
        .call(
            &w.maya,
            "POST",
            "/api/v1/people",
            "/api/v1/people",
            Some(json!({"full_name": "Mara Example", "emails": [
                {"email": "second@kestrel-robotics.example"},
                {"email": "mara@kestrel-robotics.example", "primary": true}]})),
        )
        .await;
    assert_eq!(s, 201, "{b}");
    let (s, b) = w.get(&w.maya, PEOPLE, "/api/v1/people").await;
    assert_eq!(s, 200, "{b}");
    let (s, t) = w.get(&w.tom, PEOPLE, "/api/v1/people").await;
    assert_eq!(s, 200, "{t}");
    assert_eq!(
        t["items"][0]["email"],
        "m\u{2022}\u{2022}\u{2022}@kestrel-robotics.example"
    );
    assert!(!t.to_string().contains("mara@"));
    assert!(!t.to_string().contains("second@"));
    assert_eq!(b["items"][0]["email"], "mara@kestrel-robotics.example");
}

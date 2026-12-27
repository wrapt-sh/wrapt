//! The person merge (CC6 C1, D1 to D5, D7, D8, D9): emails, affiliations with their collision
//! rules, timeline, matching keys, field choices with provenance, preconditions, the event
//! without personal data, redirects, chains and the minimised loser row.

use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
use wrapt_crm_api::{CrmError, MergePerson, MergeSide};

use crate::support::{Fx, cmd, pii_admin, pii_member, user};
use wrapt_core::actor::AgentKind;

fn merge(into: &str) -> MergePerson {
    cmd(json!({"into": into}))
}

fn merge_with(body: Value) -> MergePerson {
    cmd(body)
}

async fn pid(fx: &Fx, n: i64) -> Uuid {
    sqlx::query_scalar("SELECT id FROM crm.person WHERE number = $1")
        .bind(n)
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

fn admin_cx(fx: &Fx) -> wrapt_core::Ctx {
    fx.cx(pii_admin(1))
}

async fn merge_ok(fx: &Fx, from: &str, body: MergePerson) -> wrapt_crm_api::Person {
    fx.service
        .merge_person(&admin_cx(fx), from, body, None)
        .await
        .unwrap()
}

/// Three companies and two duplicate people.
///
/// P-1 (survivor): "Ada Example", primary address `ada@kestrel.example`, works at C-1 (as its
/// primary contact, no title) and at C-2 (no title, not primary).
/// P-2 (loser): "Ada E. Example", primary address `a.example@northwind.example`, another address,
/// phone and LinkedIn, works at C-2 (title "CTO", the primary contact there) and at C-3 (the
/// primary contact there), with a timeline item, a match override and a decision that name it.
async fn world() -> Fx {
    let fx = Fx::new().await;
    let cx = fx.cx(pii_member(1));
    for name in ["Kestrel Robotics", "Northwind Logistics", "Orbit Labs"] {
        fx.service
            .create_company(&cx, cmd(json!({"name": name})))
            .await
            .unwrap();
    }
    fx.service
        .add_contact(
            &cx,
            "C-1",
            cmd(json!({
                "person": {"full_name": "Ada Example", "emails": [{"email": "ada@kestrel.example", "primary": true}]},
                "is_primary_contact": true
            })),
        )
        .await
        .unwrap();
    fx.service
        .add_contact(&cx, "C-2", cmd(json!({"person": "P-1"})))
        .await
        .unwrap();
    fx.service
        .add_contact(
            &cx,
            "C-2",
            cmd(json!({
                "person": {
                    "full_name": "Ada E. Example",
                    "emails": [{"email": "a.example@northwind.example", "primary": true}, {"email": "ada2@orbit.example"}],
                    "phone": "+1 555 0100",
                    "linkedin_url": "https://www.linkedin.example/in/ada"
                },
                "title": "CTO",
                "is_primary_contact": true
            })),
        )
        .await
        .unwrap();
    fx.service
        .add_contact(
            &cx,
            "C-3",
            cmd(json!({"person": "P-2", "is_primary_contact": true})),
        )
        .await
        .unwrap();
    let (loser, c2) = (pid(&fx, 2).await, did_company(&fx, 2).await);
    let admin = fx.test.admin();
    sqlx::query("UPDATE crm.person SET title = 'CTO', custom = '{\"team\": \"core\"}', last_meeting_ref = 'M-5', last_meeting_at = '2026-10-20T00:00:00Z' WHERE id = $1")
        .bind(loser).execute(admin).await.unwrap();
    sqlx::query("UPDATE crm.person SET last_meeting_ref = 'M-3', last_meeting_at = '2026-10-10T00:00:00Z' WHERE number = 1")
        .execute(admin).await.unwrap();
    sqlx::query("INSERT INTO crm.timeline_item (id, company_id, person_id, occurred_at, kind, source_module, subject_ref, visibility_ref, visibility_entity_id, dedupe_key, payload, updated_at) VALUES ($1, $2, $3, now(), 'meeting.held', 'meetings', 'P-2', 'P-2', $3, 'meeting.held:m5:p2', '{\"person\": \"P-2\"}', now())")
        .bind(Uuid::now_v7()).bind(c2).bind(loser).execute(admin).await.unwrap();
    sqlx::query("INSERT INTO crm.match_override (id, subject_kind, subject_key, target_ref, created_by) VALUES ($1, 'email', 'a.example@northwind.example', 'P-2', $2)")
        .bind(Uuid::now_v7()).bind(user(1).as_uuid()).execute(admin).await.unwrap();
    sqlx::query("INSERT INTO crm.match_decision (id, subject_kind, subject_key, caller, result_ref, rule, at) VALUES ($1, 'email', 'a.example@northwind.example', 'user', 'P-2', 'email', now())")
        .bind(Uuid::now_v7()).execute(admin).await.unwrap();
    fx.drain().await;
    fx
}

async fn did_company(fx: &Fx, n: i64) -> Uuid {
    sqlx::query_scalar("SELECT id FROM crm.company WHERE number = $1")
        .bind(n)
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

// -------------------------------------------------------------------------------- happy path

/// Every column that can name a person, with the loser's id bound as `$1`.
const REFERENCES: &[&str] = &[
    "SELECT count(*) FROM crm.person_email WHERE person_id = $1",
    "SELECT count(*) FROM crm.affiliation WHERE person_id = $1",
    "SELECT count(*) FROM crm.timeline_item WHERE person_id = $1 OR visibility_entity_id = $1",
    "SELECT count(*) FROM crm.field_source WHERE entity_id = $1",
    "SELECT count(*) FROM graph.link WHERE from_id = $1 OR to_id = $1",
    "SELECT count(*) FROM crm.person WHERE merged_into_id = $1",
];

#[tokio::test]
async fn a_merge_leaves_no_reference_to_the_loser_and_gives_the_survivor_the_union() {
    let fx = world().await;
    let (loser, survivor) = (pid(&fx, 2).await, pid(&fx, 1).await);
    let merged = merge_ok(&fx, "P-2", merge("P-1")).await;
    assert_eq!(merged.key, "P-1");
    assert_eq!(merged.redirected_from, None);
    for statement in REFERENCES {
        let n: i64 = sqlx::query_scalar(*statement)
            .bind(loser)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
        assert_eq!(n, 0, "{statement}");
    }
    for statement in [
        "SELECT count(*) FROM crm.match_override WHERE target_ref = $1",
        "SELECT count(*) FROM crm.match_decision WHERE result_ref = $1",
        "SELECT count(*) FROM crm.timeline_item WHERE subject_ref = $1 OR visibility_ref = $1",
    ] {
        let n: i64 = sqlx::query_scalar(statement)
            .bind("P-2")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
        assert_eq!(n, 0, "{statement}");
    }
    let targets: Vec<String> = sqlx::query_scalar("SELECT target_ref FROM crm.match_override")
        .fetch_all(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(targets, ["P-1"]);
    let results: Vec<String> = sqlx::query_scalar("SELECT result_ref FROM crm.match_decision")
        .fetch_all(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(results, ["P-1"]);
    // The loser row is a tombstone without personal data.
    let row = sqlx::query(
        "SELECT status, merged_into_id, version, full_name, phone, linkedin_url, title FROM crm.person WHERE id = $1",
    )
    .bind(loser)
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(row.get::<String, _>("status"), "merged");
    assert_eq!(row.get::<Option<Uuid>, _>("merged_into_id"), Some(survivor));
    assert!(row.get::<i64, _>("version") > 1);
    for column in ["full_name", "phone", "linkedin_url", "title"] {
        assert_eq!(row.get::<Option<String>, _>(column), None, "{column}");
    }
    // Emails: all three, one primary (the survivor's).
    let emails: Vec<(String, bool)> = sqlx::query_as(
        "SELECT email, is_primary FROM crm.person_email WHERE person_id = $1 ORDER BY email COLLATE \"C\"",
    )
    .bind(survivor)
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(
        emails,
        [
            ("a.example@northwind.example".to_owned(), false),
            ("ada2@orbit.example".to_owned(), false),
            ("ada@kestrel.example".to_owned(), true),
        ]
    );
    // Affiliations: C-1 as before; C-2 keeps the survivor's row, takes the title and the
    // primary flag; C-3 moves with its flag. Each company has exactly one primary contact.
    let rows: Vec<(i64, Option<String>, bool)> = sqlx::query_as(
        "SELECT c.number, a.title, a.is_primary_contact FROM crm.affiliation a \
         JOIN crm.company c ON c.id = a.company_id WHERE a.person_id = $1 ORDER BY c.number",
    )
    .bind(survivor)
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(
        rows,
        [
            (1, None, true),
            (2, Some("CTO".into()), true),
            (3, None, true)
        ]
    );
    let primaries: Vec<i64> = sqlx::query_scalar(
        "SELECT count(*) FROM crm.affiliation WHERE is_primary_contact GROUP BY company_id",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(primaries, [1, 1, 1]);
    // works_at links of the survivor: all three companies, none for the loser.
    let works_at: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM graph.link l JOIN graph.entity p ON p.id = l.from_id \
         WHERE l.kind = 'works_at' AND p.prefix = 'P' AND p.number = 1",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(works_at, 3);
    // The timeline item follows, with its refs.
    let item = sqlx::query(
        "SELECT person_id, subject_ref, visibility_ref, visibility_entity_id, payload \
         FROM crm.timeline_item WHERE kind = 'meeting.held'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(item.get::<Option<Uuid>, _>("person_id"), Some(survivor));
    assert_eq!(item.get::<String, _>("subject_ref"), "P-1");
    assert_eq!(item.get::<String, _>("visibility_ref"), "P-1");
    assert_eq!(item.get::<Uuid, _>("visibility_entity_id"), survivor);
    assert_eq!(item.get::<Value, _>("payload")["person"], "P-1");
    // The most recent meeting wins.
    let meeting = sqlx::query(
        "SELECT last_meeting_ref, last_meeting_at::text AS at FROM crm.person WHERE id = $1",
    )
    .bind(survivor)
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(
        meeting
            .get::<Option<String>, _>("last_meeting_ref")
            .as_deref(),
        Some("M-5")
    );
    assert!(meeting.get::<String, _>("at").starts_with("2026-10-20"));
    // The record holds both sides, what moved and the personal data (D8).
    let record =
        sqlx::query("SELECT entity, from_id, into_id, snapshot, moved FROM crm.merge_record")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(record.get::<String, _>("entity"), "person");
    assert_eq!(record.get::<Uuid, _>("from_id"), loser);
    assert_eq!(record.get::<Uuid, _>("into_id"), survivor);
    let snapshot: Value = record.get("snapshot");
    assert_eq!(snapshot["from"]["person"]["full_name"], "Ada E. Example");
    assert_eq!(snapshot["from"]["person"]["phone"], "+1 555 0100");
    assert_eq!(snapshot["into"]["person"]["full_name"], "Ada Example");
    assert_eq!(snapshot["from"]["emails"].as_array().unwrap().len(), 2);
    assert_eq!(
        snapshot["from"]["affiliations"].as_array().unwrap().len(),
        2
    );
    assert!(
        !snapshot["from"]["field_sources"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let moved: Value = record.get("moved");
    assert_eq!(moved["person_email"].as_array().unwrap().len(), 2);
    assert!(!moved["timeline_item"].as_array().unwrap().is_empty());
    assert_eq!(moved["affiliation"].as_array().unwrap().len(), 1);
    assert_eq!(moved["affiliation_merged"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn a_company_whose_contacts_changed_says_so_once() {
    let fx = world().await;
    let before = fx.events("crm.company.updated").await.len();
    merge_ok(&fx, "P-2", merge("P-1")).await;
    let events = fx.events("crm.company.updated").await;
    // C-2 and C-3 list P-1 instead of P-2; C-1 is unchanged.
    assert_eq!(events.len() - before, 2);
    let subjects: Vec<String> = events
        .iter()
        .skip(before)
        .map(|e| e.get::<String, _>("subject_ref"))
        .collect();
    assert!(subjects.contains(&"C-2".to_owned()) && subjects.contains(&"C-3".to_owned()));
}

// ---------------------------------------------------------------------------------- fields

#[tokio::test]
async fn fields_follow_the_default_rule_and_explicit_choices_with_their_provenance() {
    let fx = world().await;
    let loser = pid(&fx, 2).await;
    sqlx::query("UPDATE crm.field_source SET source_kind = 'import', source_ref = 'import-7' WHERE entity_id = $1 AND field_key = 'phone'")
        .bind(loser).execute(fx.test.admin()).await.unwrap();
    let preview = fx
        .service
        .merge_preview_person(&admin_cx(&fx), "P-2", "P-1")
        .await
        .unwrap();
    assert!(preview.blocked.is_none());
    assert_eq!(preview.from.key, "P-2");
    assert_eq!(preview.into.key, "P-1");
    assert_eq!(preview.moves.emails, 2);
    assert_eq!(preview.moves.affiliations, 2);
    assert!(preview.moves.timeline_items >= 1);
    let keys: Vec<&str> = preview.fields.iter().map(|f| f.key.as_str()).collect();
    assert_eq!(
        keys,
        ["full_name", "phone", "linkedin_url", "title", "custom.team"]
    );
    let side = |k: &str| preview.fields.iter().find(|f| f.key == k).unwrap().default;
    assert_eq!(side("full_name"), MergeSide::Survivor);
    assert_eq!(side("phone"), MergeSide::Loser);
    // A plain admin does not see the values.
    let e = fx
        .service
        .merge_preview_person(&fx.cx(crate::support::admin(1)), "P-2", "P-1")
        .await
        .unwrap_err();
    assert_eq!(e, CrmError::Forbidden);

    let merged = merge_ok(
        &fx,
        "P-2",
        merge_with(json!({"into": "P-1", "fields": {"full_name": "loser"}})),
    )
    .await;
    assert_eq!(merged.full_name.as_deref(), Some("Ada E. Example"));
    let survivor = pid(&fx, 1).await;
    let row =
        sqlx::query("SELECT phone, linkedin_url, title, custom FROM crm.person WHERE id = $1")
            .bind(survivor)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(
        row.get::<Option<String>, _>("phone").as_deref(),
        Some("+1 555 0100")
    );
    assert_eq!(
        row.get::<Option<String>, _>("title").as_deref(),
        Some("CTO")
    );
    assert_eq!(row.get::<Value, _>("custom")["team"], "core");
    // Provenance followed the chosen values; the loser keeps none.
    let source: (String, Option<String>) = sqlx::query_as(
        "SELECT source_kind, source_ref FROM crm.field_source WHERE entity_id = $1 AND field_key = 'phone'",
    )
    .bind(survivor)
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(source, ("import".to_owned(), Some("import-7".to_owned())));
    let name_source: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM crm.field_source WHERE entity_id = $1 AND field_key = 'full_name'",
    )
    .bind(survivor)
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(name_source, 1);
    // The graph title follows the chosen name.
    let title: String =
        sqlx::query_scalar("SELECT title FROM graph.entity WHERE prefix = 'P' AND number = 1")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(title, "Ada E. Example");
}

#[tokio::test]
async fn an_unknown_field_is_a_422() {
    let fx = world().await;
    let e = fx
        .service
        .merge_person(
            &admin_cx(&fx),
            "P-2",
            merge_with(json!({"into": "P-1", "fields": {"nickname": "loser"}})),
            None,
        )
        .await
        .unwrap_err();
    assert!(
        matches!(e, CrmError::Invalid(ref v) if v[0].pointer == "/fields/nickname"),
        "{e:?}"
    );
    assert_eq!(fx.count("person").await, 2);
    let merged: i64 = fx.scalar("SELECT count(*) FROM crm.merge_record").await;
    assert_eq!(merged, 0);
}

// ----------------------------------------------------------------------------- preconditions

#[tokio::test]
async fn preconditions_are_checked_with_their_codes() {
    let fx = world().await;
    let a = admin_cx(&fx);
    let svc = &fx.service;
    let e = svc
        .merge_person(&a, "P-2", merge("P-2"), None)
        .await
        .unwrap_err();
    assert!(
        matches!(e, CrmError::Invalid(ref v) if v[0].pointer == "/into"),
        "{e:?}"
    );
    let e = svc
        .merge_person(&a, "P-2", merge("P-99"), None)
        .await
        .unwrap_err();
    assert_eq!(e, CrmError::NotFound);
    let e = svc
        .merge_person(&a, "P-2", merge("C-1"), None)
        .await
        .unwrap_err();
    assert!(matches!(e, CrmError::Invalid(_)), "{e:?}");
    // Members and agents are refused.
    let e = svc
        .merge_person(&fx.cx(pii_member(1)), "P-2", merge("P-1"), None)
        .await
        .unwrap_err();
    assert_eq!(e, CrmError::Forbidden);
    let e = svc
        .merge_person(
            &fx.agent_cx(AgentKind::Thread, true),
            "P-2",
            merge("P-1"),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(e, CrmError::Forbidden);
    // A stale If-Match.
    let e = svc
        .merge_person(
            &a,
            "P-2",
            merge("P-1"),
            Some(serde_json::from_value(json!(99)).unwrap()),
        )
        .await
        .unwrap_err();
    assert!(matches!(e, CrmError::VersionConflict { .. }), "{e:?}");
    // ACL mismatch, also shown by the preview.
    sqlx::query("UPDATE crm.person SET visibility = 'restricted', acl_principals = ARRAY[$1]::uuid[] WHERE number = 2")
        .bind(user(1).as_uuid()).execute(fx.test.admin()).await.unwrap();
    let e = svc
        .merge_person(&a, "P-2", merge("P-1"), None)
        .await
        .unwrap_err();
    assert_eq!(
        e,
        CrmError::MergeRefused {
            code: "acl_mismatch"
        }
    );
    let preview = svc.merge_preview_person(&a, "P-2", "P-1").await.unwrap();
    assert_eq!(preview.blocked.unwrap().code, "acl_mismatch");
    sqlx::query("UPDATE crm.person SET visibility = 'org', acl_principals = '{}' WHERE number = 2")
        .execute(fx.test.admin())
        .await
        .unwrap();
    // Deleted.
    sqlx::query("UPDATE crm.person SET deleted_at = now() WHERE number = 2")
        .execute(fx.test.admin())
        .await
        .unwrap();
    let e = svc
        .merge_person(&a, "P-2", merge("P-1"), None)
        .await
        .unwrap_err();
    assert_eq!(e, CrmError::MergeRefused { code: "deleted" });
    sqlx::query("UPDATE crm.person SET deleted_at = NULL WHERE number = 2")
        .execute(fx.test.admin())
        .await
        .unwrap();
    // Erased, on either side.
    sqlx::query("UPDATE crm.person SET status = 'erased', full_name = NULL, phone = NULL, linkedin_url = NULL WHERE number = 2")
        .execute(fx.test.admin()).await.unwrap();
    let e = svc
        .merge_person(&a, "P-2", merge("P-1"), None)
        .await
        .unwrap_err();
    assert_eq!(e, CrmError::MergeRefused { code: "erased" });
    let e = svc
        .merge_person(&a, "P-1", merge("P-2"), None)
        .await
        .unwrap_err();
    assert_eq!(e, CrmError::MergeRefused { code: "erased" });
    sqlx::query(
        "UPDATE crm.person SET status = 'active', full_name = 'Ada E. Example' WHERE number = 2",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
    // Already merged, as loser and as survivor.
    merge_ok(&fx, "P-2", merge("P-1")).await;
    let gone = CrmError::AlreadyMerged {
        survivor: "P-1".into(),
    };
    let e = svc
        .merge_person(&a, "P-2", merge("P-1"), None)
        .await
        .unwrap_err();
    assert_eq!(e, gone);
    svc.create_company(&fx.cx(pii_member(1)), cmd(json!({"name": "Tessellate AI"})))
        .await
        .unwrap();
    svc.add_contact(
        &fx.cx(pii_member(1)),
        "C-4",
        cmd(json!({"person": {"full_name": "Boris Example", "emails": [{"email": "boris@tessellate.example"}]}})),
    )
    .await
    .unwrap();
    let e = svc
        .merge_person(&a, "P-3", merge("P-2"), None)
        .await
        .unwrap_err();
    assert_eq!(e, gone);
}

// ------------------------------------------------------------------- events, redirects, chains

#[tokio::test]
async fn the_event_carries_keys_and_ids_only() {
    let fx = world().await;
    let (loser, survivor) = (pid(&fx, 2).await, pid(&fx, 1).await);
    merge_ok(&fx, "P-2", merge("P-1")).await;
    let events = fx.events("crm.person.merged").await;
    assert_eq!(events.len(), 1);
    let payload: Value = events[0].get("payload");
    assert_eq!(payload["from"], json!({"id": loser, "ref": "P-2"}));
    assert_eq!(payload["into"], json!({"id": survivor, "ref": "P-1"}));
    assert!(payload["merge_record"].is_string());
    let text = payload.to_string().to_lowercase();
    // Whole values only: the payload carries UUIDv7 ids, whose hex can contain "ada" or "555"
    // (the time prefix did on 2026-12-08), so short fragments made this test fail at random.
    for secret in [
        "ada example",
        "example",
        "@",
        "+1 555 0100",
        "linkedin",
        "cto",
    ] {
        assert!(!text.contains(secret), "{secret} in {text}");
    }
    assert_eq!(events[0].get::<String, _>("subject_ref"), "P-1");
    assert_eq!(fx.events("graph.entity.merged").await.len(), 1);
}

#[tokio::test]
async fn old_keys_redirect_and_writes_to_them_are_refused() {
    let fx = world().await;
    merge_ok(&fx, "P-2", merge("P-1")).await;
    let cx = fx.cx(pii_member(1));
    let person = fx.service.person(&cx, "P-2").await.unwrap();
    assert_eq!(person.key, "P-1");
    assert_eq!(person.redirected_from.as_deref(), Some("P-2"));
    let e = fx
        .service
        .update_person(&cx, "P-2", cmd(json!({"full_name": "X"})), None)
        .await
        .unwrap_err();
    assert_eq!(
        e,
        CrmError::AlreadyMerged {
            survivor: "P-1".into()
        }
    );
    let e = fx
        .service
        .add_contact(&cx, "C-1", cmd(json!({"person": "P-2"})))
        .await
        .unwrap_err();
    assert_eq!(
        e,
        CrmError::AlreadyMerged {
            survivor: "P-1".into()
        }
    );
    // (Search drops the loser and re-indexes the survivor in the Directory's provider.)
}

#[tokio::test]
async fn a_chain_is_one_hop() {
    let fx = world().await;
    let cx = fx.cx(pii_member(1));
    fx.service
        .add_contact(
            &cx,
            "C-1",
            cmd(json!({"person": {"full_name": "Boris Example", "emails": [{"email": "boris@kestrel.example"}]}})),
        )
        .await
        .unwrap();
    merge_ok(&fx, "P-2", merge("P-1")).await;
    merge_ok(&fx, "P-1", merge("P-3")).await;
    let p3 = pid(&fx, 3).await;
    let into: Vec<(i64, Option<Uuid>)> =
        sqlx::query_as("SELECT number, merged_into_id FROM crm.person ORDER BY number")
            .fetch_all(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(into, [(1, Some(p3)), (2, Some(p3)), (3, None)]);
    let graph: Vec<Option<Uuid>> = sqlx::query_scalar(
        "SELECT merged_into FROM graph.entity WHERE prefix = 'P' ORDER BY number",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(graph, [Some(p3), Some(p3), None]);
    let person = fx.service.person(&cx, "P-2").await.unwrap();
    assert_eq!(person.key, "P-3");
    assert_eq!(person.redirected_from.as_deref(), Some("P-2"));
    // The second merge's survivor now holds every address.
    let emails: i64 =
        sqlx::query_scalar("SELECT count(*) FROM crm.person_email WHERE person_id = $1")
            .bind(p3)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(emails, 4);
    // No reference to either loser remains.
    for loser in [pid(&fx, 1).await, pid(&fx, 2).await] {
        for statement in REFERENCES.iter().take(5) {
            let n: i64 = sqlx::query_scalar(*statement)
                .bind(loser)
                .fetch_one(fx.test.admin())
                .await
                .unwrap();
            assert_eq!(n, 0, "{statement}");
        }
    }
}

// ----------------------------------------------------------------------------- PR review B1

#[tokio::test]
async fn an_admin_without_the_pii_class_cannot_merge_people_and_nothing_changes() {
    let fx = world().await;
    let plain = fx.cx(crate::support::admin(1));
    let e = fx
        .service
        .merge_person(&plain, "P-2", merge("P-1"), None)
        .await
        .unwrap_err();
    assert_eq!(e, CrmError::Forbidden);
    let status: String = sqlx::query_scalar("SELECT status FROM crm.person WHERE number = 2")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(status, "active");
    let moved: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM crm.person_email e JOIN crm.person p ON p.id = e.person_id WHERE p.number = 2",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(moved, 2);
    assert_eq!(
        fx.scalar::<i64>("SELECT count(*) FROM crm.merge_record")
            .await,
        0
    );
    // With the class the same merge goes through.
    merge_ok(&fx, "P-2", merge("P-1")).await;
}

async fn put_touch(
    fx: &Fx,
    n: i64,
    first: Option<Value>,
    last: Option<Value>,
    answer: Option<&str>,
) {
    sqlx::query(
        "INSERT INTO crm.person_touch (person_id, first_touch, last_touch, self_reported) \
         VALUES ($1, $2, $3, $4)",
    )
    .bind(pid(fx, n).await)
    .bind(first)
    .bind(last)
    .bind(answer)
    .execute(fx.test.admin())
    .await
    .unwrap();
}

#[tokio::test]
async fn a_merge_moves_the_loser_touch_row_to_the_survivor() {
    let fx = world().await;
    put_touch(
        &fx,
        2,
        Some(json!({"channel": "Paid Search", "at": "2026-01-02T00:00:00Z"})),
        None,
        Some("heard from gliding friends"),
    )
    .await;
    merge_ok(&fx, "P-2", merge("P-1")).await;
    let (survivor, loser) = (pid(&fx, 1).await, pid(&fx, 2).await);
    let on_loser: i64 =
        sqlx::query_scalar("SELECT count(*) FROM crm.person_touch WHERE person_id = $1")
            .bind(loser)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(on_loser, 0);
    let (first, answer): (Option<Value>, Option<String>) = sqlx::query_as(
        "SELECT first_touch, self_reported FROM crm.person_touch WHERE person_id = $1",
    )
    .bind(survivor)
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(first.unwrap()["channel"], "Paid Search");
    assert_eq!(answer.as_deref(), Some("heard from gliding friends"));
}

#[tokio::test]
async fn a_merge_of_two_touch_rows_keeps_the_earliest_first_and_newest_last_touch() {
    let fx = world().await;
    put_touch(
        &fx,
        1,
        Some(json!({"channel": "Direct", "at": "2026-03-01T00:00:00Z"})),
        Some(json!({"channel": "Direct", "at": "2026-03-01T00:00:00Z"})),
        Some("survivor answer"),
    )
    .await;
    put_touch(
        &fx,
        2,
        Some(json!({"channel": "Paid Search", "at": "2026-01-01T00:00:00Z"})),
        Some(json!({"channel": "Email", "at": "2026-05-01T00:00:00Z"})),
        Some("loser answer"),
    )
    .await;
    merge_ok(&fx, "P-2", merge("P-1")).await;
    type TouchRow = (Uuid, Option<Value>, Option<Value>, Option<String>);
    let rows: Vec<TouchRow> = sqlx::query_as(
        "SELECT person_id, first_touch, last_touch, self_reported FROM crm.person_touch",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(rows.len(), 1);
    let (person, first, last, answer) = rows.into_iter().next().unwrap();
    assert_eq!(person, pid(&fx, 1).await);
    assert_eq!(first.unwrap()["channel"], "Paid Search");
    assert_eq!(last.unwrap()["channel"], "Email");
    assert_eq!(answer.as_deref(), Some("survivor answer"));
    // ADR-0082: the record keeps both original touch rows, so the merge can be rebuilt.
    let snapshot: Value = sqlx::query_scalar("SELECT snapshot FROM crm.merge_record")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(
        snapshot["from"]["touch"]["first_touch"]["channel"],
        "Paid Search"
    );
    assert_eq!(snapshot["from"]["touch"]["last_touch"]["channel"], "Email");
    assert_eq!(snapshot["from"]["touch"]["self_reported"], "loser answer");
    assert_eq!(
        snapshot["into"]["touch"]["first_touch"]["channel"],
        "Direct"
    );
    assert_eq!(
        snapshot["into"]["touch"]["self_reported"],
        "survivor answer"
    );
}

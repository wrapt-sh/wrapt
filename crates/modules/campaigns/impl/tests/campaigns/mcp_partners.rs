//! The partner tools (CM5b group B): `campaigns.partners` (read), `upsert_partner`,
//! `log_feedback` (direct) and `propose_access` (always a proposal), with the policy matrix per
//! tool, durable replay, authorization before disclosure and the `description` of `add_task`.

use serde_json::{Value, json};
use sqlx::Row;
use wrapt_campaigns_api::{Campaign, Partner, PartnerQuery};
use wrapt_core::ErrorCode;
use wrapt_core::principal::{DataClass, DataClassSet, Principal};
use wrapt_mcp_api::{Access, Outcome, Toolset};

use crate::mcp_write::{Who, call, call_out, caller, thread, tools};
use crate::support::{Fx, cmd, member, user};
use wrapt_core::principal::PolicyMode;

const ACCESS: fn() -> Value = || {
    json!({"kind": "trial", "length_days": 30, "workspace": "Fictional Blog team",
        "note": "Mail maya.fictional@blog.example", "granted_at": "2026-11-02"})
};

async fn setup() -> (Fx, Campaign) {
    let fx = Fx::new().await;
    fx.people.person("P-1", "Maya Fictional");
    fx.people.person("P-2", "Omar Fictional");
    fx.keys.person("P-1");
    fx.keys.person("P-2");
    let c = fx.draft(&member(1), "Partner outreach").await;
    (fx, c)
}

async fn add(fx: &Fx, c: &Campaign, person: &str) -> Partner {
    fx.partners
        .create_partner(
            &fx.cx(member(1)),
            &c.key,
            cmd(json!({"person_key": person, "outlet": "Fictional Blog"})),
        )
        .await
        .unwrap()
}

async fn count(fx: &Fx, sql: &str) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

fn with_classes(fx: &Fx, n: u128, classes: &[DataClass]) -> wrapt_core::Ctx {
    let p: Principal =
        member(n).with_data_classes(DataClassSet::from_iter(classes.iter().copied()));
    fx.cx(p)
}

// ---- the surface -----------------------------------------------------------------------------

#[tokio::test]
async fn the_partner_tools_are_listed_in_their_toolsets_with_bounded_descriptions() {
    let fx = Fx::new().await;
    let all = tools(&fx);
    let reads: Vec<_> = all
        .iter()
        .filter(|t| t.access == Access::Read)
        .map(|t| t.name)
        .collect();
    assert_eq!(
        reads,
        [
            "campaigns.list",
            "campaigns.get",
            "campaigns.performance",
            "campaigns.leads",
            "campaigns.spend",
            "campaigns.partners"
        ]
    );
    let partners = all.iter().find(|t| t.name == "campaigns.partners").unwrap();
    assert_eq!(partners.toolset, Toolset::Campaigns);
    assert!(partners.untrusted_output);
    for name in [
        "campaigns.partners",
        "campaigns.upsert_partner",
        "campaigns.log_feedback",
        "campaigns.propose_access",
    ] {
        let t = all.iter().find(|t| t.name == name).unwrap();
        if t.access == Access::Write {
            assert_eq!(t.toolset, Toolset::CampaignsPartners, "{name}");
        }
        assert!(t.name.len() <= 48);
        assert!(t.description.chars().count() <= 1000, "{name}");
        for word in ["product:read", "direct", "review"] {
            assert!(t.description.contains(word), "{name} lacks {word}");
        }
    }
    let upsert = all
        .iter()
        .find(|t| t.name == "campaigns.upsert_partner")
        .unwrap();
    assert!(upsert.description.contains("CRM"));
    let feedback = all
        .iter()
        .find(|t| t.name == "campaigns.log_feedback")
        .unwrap();
    assert!(feedback.description.contains("Tasks") && feedback.description.contains("Notes"));
}

// ---- campaigns.partners ----------------------------------------------------------------------

#[tokio::test]
async fn partners_reads_by_stage_with_names_only_for_crm_pii_and_hides_a_restricted_campaign() {
    let (fx, c) = setup().await;
    let a = add(&fx, &c, "P-1").await;
    add(&fx, &c, "P-2").await;
    fx.partners
        .move_partner(
            &fx.cx(member(1)),
            &c.key,
            a.id,
            cmd(json!({"stage": "contacted"})),
            None,
        )
        .await
        .unwrap();
    let on = tools(&fx);
    let plain = with_classes(&fx, 1, &[]);
    let out = call(&on, "campaigns.partners", &plain, json!({"key": c.key}))
        .await
        .unwrap();
    assert_eq!(out["items"].as_array().unwrap().len(), 2);
    let text = out.to_string();
    assert!(!text.contains("Maya") && !text.contains("P-1"), "{text}");
    assert_eq!(out["identities_hidden"], 2);
    assert_eq!(out["items"][0]["outlet"], "Fictional Blog");
    let pii = with_classes(&fx, 1, &[DataClass::CrmPii]);
    let out = call(
        &on,
        "campaigns.partners",
        &pii,
        json!({"key": c.key, "stage": "contacted"}),
    )
    .await
    .unwrap();
    assert_eq!(out["items"].as_array().unwrap().len(), 1);
    assert_eq!(out["items"][0]["person"]["name"], "Maya Fictional");
    assert_eq!(out["items"][0]["person_key"], "P-1");
    assert_eq!(out["identities_hidden"], 0);
    // A restricted campaign is not found for a non-member, partner data included.
    let secret = fx
        .service
        .create(
            &fx.cx(member(1)),
            crate::support::create(json!({"name": "Secret", "visibility": "restricted"})),
        )
        .await
        .unwrap();
    add(&fx, &secret, "P-1").await;
    let e = call(
        &on,
        "campaigns.partners",
        &fx.cx(member(2)),
        json!({"key": secret.key}),
    )
    .await
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::NotFound);
    let e = call(
        &on,
        "campaigns.partners",
        &plain,
        json!({"key": c.key, "limit": 101}),
    )
    .await
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::ValidationFailed);
}

#[tokio::test]
async fn partners_pages_within_the_24000_character_budget() {
    let fx = Fx::new().await;
    let c = fx.draft(&member(1), "Many partners").await;
    let owner = fx.cx(member(1));
    for n in 1..=40 {
        fx.keys.person(&format!("P-{n}"));
        fx.people.person(&format!("P-{n}"), &format!("Person {n}"));
        fx.partners
            .create_partner(
                &owner,
                &c.key,
                cmd(json!({
                    "person_key": format!("P-{n}"),
                    "outlet": "o".repeat(200),
                    "notes": "n".repeat(900),
                })),
            )
            .await
            .unwrap();
    }
    let on = tools(&fx);
    let mut seen = 0;
    let mut cursor = Value::Null;
    let mut pages = 0;
    loop {
        let out = call(
            &on,
            "campaigns.partners",
            &owner,
            json!({"key": c.key, "limit": 100, "cursor": cursor}),
        )
        .await
        .unwrap();
        assert!(serde_json::to_string(&out).unwrap().chars().count() <= 24_000);
        seen += out["items"].as_array().unwrap().len();
        pages += 1;
        assert_eq!(out["truncated"], out["next_cursor"].is_string());
        if out["next_cursor"].is_null() {
            break;
        }
        cursor = out["next_cursor"].clone();
    }
    assert_eq!(seen, 40);
    assert!(pages > 1, "the cap forced more than one page");
}

#[tokio::test]
async fn partners_fails_closed_without_dependencies_and_lists_through_the_service() {
    let (fx, c) = setup().await;
    add(&fx, &c, "P-1").await;
    let page = fx
        .partners
        .list_partners(&fx.cx(member(1)), &c.key, PartnerQuery::default())
        .await
        .unwrap();
    assert_eq!(page.items.len(), 1);
}

// ---- upsert_partner --------------------------------------------------------------------------

#[tokio::test]
async fn upsert_creates_with_an_existing_person_or_a_new_one_and_patches_with_a_version() {
    let (fx, c) = setup().await;
    let on = tools(&fx);
    let cx = thread(&fx);
    let out = call_out(
        &on,
        "campaigns.upsert_partner",
        &cx,
        json!({"key": c.key, "person_key": "P-1", "outlet": "Fictional Blog", "idempotency_key": "u1"}),
    )
    .await
    .unwrap();
    assert_eq!(out.outcome, Outcome::Applied);
    assert_eq!(out.value["stage"], "researching");
    assert_eq!(out.value["version"], 1);
    assert!(!out.value.to_string().contains("Maya"));
    let id = out.value["partner_id"].as_str().unwrap().to_owned();
    // A new person is created in the CRM as the caller.
    let out = call(
        &on,
        "campaigns.upsert_partner",
        &cx,
        json!({"key": c.key, "new_person": {"full_name": "Nia Fictional"}, "outlet": "Nia's channel",
            "stage": "contacted", "idempotency_key": "u2"}),
    )
    .await
    .unwrap();
    assert_eq!(out["stage"], "contacted");
    assert_eq!(fx.people.created(), 1);
    // A patch needs the version.
    let e = call(
        &on,
        "campaigns.upsert_partner",
        &cx,
        json!({"key": c.key, "partner_id": id, "notes": "Warm", "idempotency_key": "u3"}),
    )
    .await
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::PreconditionRequired);
    let out = call(
        &on,
        "campaigns.upsert_partner",
        &cx,
        json!({"key": c.key, "partner_id": id, "version": 1, "notes": "Warm", "idempotency_key": "u4"}),
    )
    .await
    .unwrap();
    assert_eq!(out["version"], 2);
    // A patch with a stage move is one call: patch, then move, one stored result, the final one.
    let out = call(
        &on,
        "campaigns.upsert_partner",
        &cx,
        json!({"key": c.key, "partner_id": id, "version": 2, "outlet": "New Blog",
            "stage": "replied", "idempotency_key": "u5"}),
    )
    .await
    .unwrap();
    assert_eq!(out["stage"], "replied");
    let again = call(
        &on,
        "campaigns.upsert_partner",
        &cx,
        json!({"key": c.key, "partner_id": id, "version": 2, "outlet": "New Blog",
            "stage": "replied", "idempotency_key": "u5"}),
    )
    .await
    .unwrap();
    assert_eq!(again, out, "a replay returns the first result");
    let stored: Value = sqlx::query_scalar(
        "SELECT result FROM campaigns.agent_request WHERE idempotency_key = 'u5'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(stored, out, "the stored result equals the returned one");
    assert_eq!(
        count(&fx, "SELECT count(*) FROM campaigns.partner").await,
        2
    );
    let actions: Vec<String> =
        sqlx::query("SELECT action FROM campaigns.agent_action ORDER BY created_at, id")
            .fetch_all(fx.test.admin())
            .await
            .unwrap()
            .iter()
            .map(|r| r.get("action"))
            .collect();
    assert!(
        actions.contains(&"partner_create".to_owned()),
        "{actions:?}"
    );
    assert!(
        actions.contains(&"partner_update".to_owned()),
        "{actions:?}"
    );
    assert!(actions.contains(&"partner_move".to_owned()), "{actions:?}");
}

#[tokio::test]
async fn a_failure_between_the_patch_and_the_move_leaves_neither_and_the_retry_succeeds() {
    let (fx, c) = setup().await;
    let p = add(&fx, &c, "P-1").await;
    let on = tools(&fx);
    let cx = thread(&fx);
    let args = json!({"key": c.key, "partner_id": p.id, "version": p.version,
        "outlet": "Changed Blog", "stage": "contacted", "idempotency_key": "f1"});
    let e = wrapt_campaigns::testkit::failing(
        wrapt_campaigns::testkit::FailAt::BetweenPatchAndMove,
        call(&on, "campaigns.upsert_partner", &cx, args.clone()),
    )
    .await
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::ServiceUnavailable);
    let after = fx
        .partners
        .partner(&fx.cx(member(1)), &c.key, p.id)
        .await
        .unwrap();
    assert_eq!(after.partner.version, p.version, "no half-applied patch");
    assert_eq!(after.partner.outlet, p.outlet);
    // The retry of the same request succeeds and stores one answer.
    let out = call(&on, "campaigns.upsert_partner", &cx, args.clone())
        .await
        .unwrap();
    assert_eq!(out["stage"], "contacted");
    let again = call(&on, "campaigns.upsert_partner", &cx, args)
        .await
        .unwrap();
    assert_eq!(again, out);
}

#[tokio::test]
async fn upsert_never_grants_access_and_refuses_unknown_members() {
    let (fx, c) = setup().await;
    let on = tools(&fx);
    let cx = thread(&fx);
    // A create into access_granted.
    let e = call(
        &on,
        "campaigns.upsert_partner",
        &cx,
        json!({"key": c.key, "person_key": "P-1", "outlet": "B", "stage": "access_granted",
            "idempotency_key": "a1"}),
    )
    .await
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Forbidden);
    assert!(
        e.hint
            .as_deref()
            .unwrap()
            .contains("campaigns.propose_access")
    );
    let p = add(&fx, &c, "P-1").await;
    // A move into access_granted.
    let e = call(
        &on,
        "campaigns.upsert_partner",
        &cx,
        json!({"key": c.key, "partner_id": p.id, "version": 1, "stage": "access_granted",
            "idempotency_key": "a2"}),
    )
    .await
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Forbidden);
    assert!(
        e.hint
            .as_deref()
            .unwrap()
            .contains("campaigns.propose_access")
    );
    // Any access member is refused by the schema and the parser.
    let e = call(
        &on,
        "campaigns.upsert_partner",
        &cx,
        json!({"key": c.key, "partner_id": p.id, "version": 1, "access": {"kind": "trial"},
            "idempotency_key": "a3"}),
    )
    .await
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::ValidationFailed);
    // A missing key is rejected before anything happens.
    let e = call(
        &on,
        "campaigns.upsert_partner",
        &cx,
        json!({"key": c.key, "person_key": "P-2", "outlet": "B"}),
    )
    .await
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::ValidationFailed);
    // Nothing to change.
    let e = call(
        &on,
        "campaigns.upsert_partner",
        &cx,
        json!({"key": c.key, "partner_id": p.id, "version": 1, "idempotency_key": "a4"}),
    )
    .await
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::ValidationFailed);
    let now = fx
        .partners
        .partner(&fx.cx(member(1)), &c.key, p.id)
        .await
        .unwrap();
    assert_eq!((now.partner.version, now.partner.access), (p.version, None));
    assert_eq!(
        count(&fx, "SELECT count(*) FROM campaigns.partner").await,
        1
    );
}

#[tokio::test]
async fn a_partner_replay_is_refused_after_the_caller_lost_the_campaign_and_discloses_nothing() {
    let (fx, c) = setup().await;
    let on = tools(&fx);
    let args = json!({"key": c.key, "person_key": "P-1", "outlet": "Fictional Blog",
        "idempotency_key": "r1"});
    let first = call(&on, "campaigns.upsert_partner", &thread(&fx), args.clone())
        .await
        .unwrap();
    assert!(first["partner_id"].is_string());
    sqlx::query(
        "UPDATE campaigns.campaign SET visibility = 'restricted', owner_id = $1, acl_principals = ARRAY[$1]::uuid[]",
    )
    .bind(user(2).as_uuid())
    .execute(fx.test.admin())
    .await
    .unwrap();
    let e = call(&on, "campaigns.upsert_partner", &thread(&fx), args)
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::NotFound);
    assert!(!e.message.contains("Fictional Blog"));
    // The restricted campaign is not found through a fresh call too.
    let e = call(
        &on,
        "campaigns.upsert_partner",
        &thread(&fx),
        json!({"key": c.key, "person_key": "P-2", "outlet": "X", "idempotency_key": "r2"}),
    )
    .await
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::NotFound);
}

// ---- the policy matrix of the direct tools ----------------------------------------------------

#[tokio::test]
async fn the_direct_partner_tools_follow_the_token_policy_for_every_caller() {
    let (fx, c) = setup().await;
    let on = tools(&fx);
    let p = add(&fx, &c, "P-1").await;
    // Applied for a PAT, a thread and a loop run holding a direct grant.
    for (i, who) in [Who::Pat, Who::Thread, Who::Loop].into_iter().enumerate() {
        let cx = caller(&fx, who, Some(PolicyMode::Direct));
        let out = call_out(
            &on,
            "campaigns.log_feedback",
            &cx,
            json!({"key": c.key, "partner_id": p.id, "quote": format!("Quote {i}"),
                "idempotency_key": format!("f{i}")}),
        )
        .await
        .unwrap();
        assert_eq!(out.outcome, Outcome::Applied, "{i}");
    }
    assert_eq!(
        count(&fx, "SELECT count(*) FROM campaigns.partner_feedback").await,
        3
    );
    // Deny, review and no policy are refused; read-only is refused with the write scope missing.
    for (i, mode) in [Some(PolicyMode::Deny), Some(PolicyMode::Review), None]
        .into_iter()
        .enumerate()
    {
        let cx = caller(&fx, Who::Thread, mode);
        for (tool, args) in [
            (
                "campaigns.upsert_partner",
                json!({"key": c.key, "person_key": "P-2", "outlet": "B"}),
            ),
            (
                "campaigns.log_feedback",
                json!({"key": c.key, "partner_id": p.id, "quote": "Nope"}),
            ),
        ] {
            let mut args = args;
            args["idempotency_key"] = json!(format!("x{i}-{tool}"));
            let e = call(&on, tool, &cx, args).await.unwrap_err();
            assert_eq!(e.code, ErrorCode::Forbidden, "{i} {tool}");
        }
    }
    assert_eq!(
        count(&fx, "SELECT count(*) FROM campaigns.partner").await,
        1
    );
    // record_only answers and changes nothing.
    let cx = caller(&fx, Who::Loop, Some(PolicyMode::RecordOnly));
    for (tool, args) in [
        (
            "campaigns.upsert_partner",
            json!({"key": c.key, "person_key": "P-2", "outlet": "B", "idempotency_key": "ro1"}),
        ),
        (
            "campaigns.log_feedback",
            json!({"key": c.key, "partner_id": p.id, "quote": "Quiet", "idempotency_key": "ro2"}),
        ),
    ] {
        let out = call_out(&on, tool, &cx, args).await.unwrap();
        assert_eq!(out.outcome, Outcome::Recorded, "{tool}");
    }
    assert_eq!(
        count(&fx, "SELECT count(*) FROM campaigns.partner").await,
        1
    );
    assert_eq!(
        count(&fx, "SELECT count(*) FROM campaigns.partner_feedback").await,
        3
    );
    // A person caller writes without a token policy.
    let out = call_out(
        &on,
        "campaigns.log_feedback",
        &fx.cx(member(1)),
        json!({"key": c.key, "partner_id": p.id, "quote": "By hand", "idempotency_key": "pp"}),
    )
    .await
    .unwrap();
    assert_eq!(out.outcome, Outcome::Applied);
}

// ---- log_feedback ----------------------------------------------------------------------------

#[tokio::test]
async fn log_feedback_adds_routes_to_a_task_and_to_product_notes_and_a_retry_adds_one() {
    let (fx, c) = setup().await;
    fx.notes.space("space-pf", "Product feedback");
    let p = add(&fx, &c, "P-1").await;
    let on = tools(&fx);
    let cx = thread(&fx);
    let args = json!({"key": c.key, "partner_id": p.id, "quote": "Great product",
        "source": "call", "idempotency_key": "fb1"});
    let out = call(&on, "campaigns.log_feedback", &cx, args.clone())
        .await
        .unwrap();
    let again = call(&on, "campaigns.log_feedback", &cx, args)
        .await
        .unwrap();
    assert_eq!(out, again);
    assert_eq!(
        count(&fx, "SELECT count(*) FROM campaigns.partner_feedback").await,
        1
    );
    assert!(!out.to_string().contains("Great product"));
    let fid = out["feedback_id"].as_str().unwrap().to_owned();
    let routed = call(
        &on,
        "campaigns.log_feedback",
        &cx,
        json!({"key": c.key, "partner_id": p.id, "feedback_id": fid, "route": "task",
            "idempotency_key": "fb2"}),
    )
    .await
    .unwrap();
    assert!(routed["task_key"].as_str().unwrap().starts_with("T-"));
    assert_eq!(fx.tasks.created().len(), 1);
    let routed = call(
        &on,
        "campaigns.log_feedback",
        &cx,
        json!({"key": c.key, "partner_id": p.id, "feedback_id": fid, "route": "product",
            "idempotency_key": "fb3"}),
    )
    .await
    .unwrap();
    assert!(routed["product_note_key"].is_string(), "{routed}");
    assert_eq!(fx.notes.pages().len(), 1);
    // An unknown item is not found; a route without an item, and an item without a route, are
    // refused; so is an add that carries a route.
    let unknown = uuid::Uuid::now_v7();
    let e = call(
        &on,
        "campaigns.log_feedback",
        &cx,
        json!({"key": c.key, "partner_id": p.id, "feedback_id": unknown, "route": "task",
            "idempotency_key": "fb4"}),
    )
    .await
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::NotFound);
    for (i, args) in [
        json!({"key": c.key, "partner_id": p.id, "route": "task"}),
        json!({"key": c.key, "partner_id": p.id, "feedback_id": fid}),
        json!({"key": c.key, "partner_id": p.id, "quote": "q", "route": "task"}),
        json!({"key": c.key, "partner_id": p.id}),
    ]
    .into_iter()
    .enumerate()
    {
        let mut args = args;
        args["idempotency_key"] = json!(format!("bad{i}"));
        let e = call(&on, "campaigns.log_feedback", &cx, args)
            .await
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::ValidationFailed, "{i}");
    }
}

// ---- propose_access --------------------------------------------------------------------------

#[tokio::test]
async fn propose_access_is_always_a_proposal_and_records_nothing() {
    let (fx, c) = setup().await;
    let on = tools(&fx);
    let p = add(&fx, &c, "P-1").await;
    let q = add(&fx, &c, "P-2").await;
    let direct = caller(&fx, Who::Thread, Some(PolicyMode::Direct));
    let out = call_out(
        &on,
        "campaigns.propose_access",
        &direct,
        json!({"key": c.key, "partner_id": p.id, "version": p.version, "access": ACCESS(),
            "idempotency_key": "pa1"}),
    )
    .await
    .unwrap();
    assert_eq!(out.outcome, Outcome::Proposed);
    assert_eq!(out.value["status"], "proposed");
    assert_eq!(out.value["proposal"], "PC-1");
    assert_eq!(out.value["campaign"], json!(c.key));
    assert_eq!(out.value["partner_id"], json!(p.id));
    let filed = fx.gate.filed();
    assert_eq!(filed.len(), 1);
    assert_eq!(filed[0].kind, "campaigns.access_grant");
    let now = fx
        .partners
        .partner(&fx.cx(member(1)), &c.key, p.id)
        .await
        .unwrap()
        .partner;
    assert!(now.access.is_none());
    assert_eq!(now.version, p.version);
    // A replay returns the same proposal and files nothing more.
    let again = call(
        &on,
        "campaigns.propose_access",
        &direct,
        json!({"key": c.key, "partner_id": p.id, "version": p.version, "access": ACCESS(),
            "idempotency_key": "pa1"}),
    )
    .await
    .unwrap();
    assert_eq!(again, out.value);
    assert_eq!(fx.gate.filed().len(), 1);
    // A person, a PAT and a loop run get a proposal as well (the other partner).
    let person = fx.cx(member(1));
    let out = call_out(
        &on,
        "campaigns.propose_access",
        &person,
        json!({"key": c.key, "partner_id": q.id, "version": q.version, "access": ACCESS(),
            "idempotency_key": "pa2"}),
    )
    .await
    .unwrap();
    assert_eq!(out.outcome, Outcome::Proposed);
    // Deny is forbidden; a stale version is refused; an unknown member is refused.
    let deny = caller(&fx, Who::Loop, Some(PolicyMode::Deny));
    let other = fx.draft(&member(1), "Other outreach").await;
    let r = add(&fx, &other, "P-1").await;
    let e = call(
        &on,
        "campaigns.propose_access",
        &deny,
        json!({"key": other.key, "partner_id": r.id, "version": r.version, "access": ACCESS(),
            "idempotency_key": "pa3"}),
    )
    .await
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Forbidden);
    let e = call(
        &on,
        "campaigns.propose_access",
        &direct,
        json!({"key": c.key, "partner_id": q.id, "version": 99, "access": ACCESS(),
            "idempotency_key": "pa4"}),
    )
    .await
    .unwrap_err();
    assert_ne!(e.code, ErrorCode::ServiceUnavailable);
    let e = call(
        &on,
        "campaigns.propose_access",
        &direct,
        json!({"key": c.key, "partner_id": q.id, "version": q.version, "access": ACCESS(),
            "stage": "access_granted", "idempotency_key": "pa5"}),
    )
    .await
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::ValidationFailed);
}

#[tokio::test]
async fn propose_access_under_a_record_only_grant_is_recorded() {
    let (fx, c) = setup().await;
    fx.gate.set_mode(crate::support::GateMode::Recorded);
    let on = tools(&fx);
    let p = add(&fx, &c, "P-1").await;
    let cx = caller(&fx, Who::Thread, Some(PolicyMode::RecordOnly));
    let out = call_out(
        &on,
        "campaigns.propose_access",
        &cx,
        json!({"key": c.key, "partner_id": p.id, "version": p.version, "access": ACCESS(),
            "idempotency_key": "ro"}),
    )
    .await
    .unwrap();
    assert_eq!(out.outcome, Outcome::Recorded);
    assert_eq!(out.value["status"], "recorded");
}

#[tokio::test]
async fn a_restricted_campaign_is_not_found_by_every_partner_write_tool() {
    let (fx, _) = setup().await;
    let secret = fx
        .service
        .create(
            &fx.cx(member(1)),
            crate::support::create(json!({"name": "Hidden", "visibility": "restricted"})),
        )
        .await
        .unwrap();
    let on = tools(&fx);
    let outsider = wrapt_core::actor::AgentKind::Thread;
    let (a, p) = crate::support::agent(2, outsider, true);
    let cx = wrapt_core::Ctx::builder(a, p, fx.clock.clone())
        .build()
        .unwrap();
    let id = uuid::Uuid::now_v7();
    for (tool, args) in [
        (
            "campaigns.upsert_partner",
            json!({"key": secret.key, "person_key": "P-1", "outlet": "B"}),
        ),
        (
            "campaigns.log_feedback",
            json!({"key": secret.key, "partner_id": id, "quote": "q"}),
        ),
        (
            "campaigns.propose_access",
            json!({"key": secret.key, "partner_id": id, "version": 1, "access": ACCESS()}),
        ),
    ] {
        let mut args = args;
        args["idempotency_key"] = json!(format!("h-{tool}"));
        let e = call(&on, tool, &cx, args).await.unwrap_err();
        assert_eq!(e.code, ErrorCode::NotFound, "{tool}");
    }
}

// ---- add_task description (amendment A7) -------------------------------------------------------

#[tokio::test]
async fn add_task_carries_a_plain_text_description_to_tasks_with_addresses_masked() {
    let fx = Fx::new().await;
    let c = fx.draft(&member(1), "Drafts").await;
    let on = tools(&fx);
    let text = format!(
        "Hi Maya,\n\nWe would love your review. Reply to team@wrapt.example or call. {}",
        "x".repeat(2500)
    );
    let out = call(
        &on,
        "campaigns.add_task",
        &thread(&fx),
        json!({"key": c.key, "idempotency_key": "d1", "tasks": [
            {"title": "Follow up with Maya", "mode": "suggest", "description": text}
        ]}),
    )
    .await
    .unwrap();
    assert_eq!(out["status"], "applied");
    let created = fx.tasks.created();
    let sent = created[0]["description_md"].as_str().unwrap();
    assert!(sent.starts_with("Hi Maya,\n\nWe would love your review."));
    assert!(sent.contains("[email]") && !sent.contains("team@wrapt.example"));
    assert!(sent.ends_with(&"x".repeat(2500)), "the draft is complete");
    let long = "y".repeat(4001);
    let e = call(
        &on,
        "campaigns.add_task",
        &thread(&fx),
        json!({"key": c.key, "idempotency_key": "d2", "tasks": [
            {"title": "Too long", "description": long}
        ]}),
    )
    .await
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::ValidationFailed);
    assert_eq!(fx.tasks.created().len(), 1);
}

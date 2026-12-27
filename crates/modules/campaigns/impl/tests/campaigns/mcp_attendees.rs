//! `campaigns.import_attendees` (CM5b group D, amendments A1 and A2): direct for every caller
//! type within the grant, the 20-row agent ceiling, counts-only stored and returned results, and
//! nothing personal in any table.

use serde_json::{Value, json};
use wrapt_campaigns_api::Campaign;
use wrapt_core::principal::{DataClass, DataClassSet, PolicyMode};
use wrapt_core::{Ctx, ErrorCode};
use wrapt_mcp_api::{Access, Outcome, Toolset};

use crate::mcp_write::{Who, call, call_out, caller, tools};
use crate::support::{Fx, member};

const TOOL: &str = "campaigns.import_attendees";
const CSV: &str = "Name,Email\nJane Rowan,jane.rowan@orchard.example\nSam Lee,sam.lee@harbor.example\nNo One,no.one@nowhere.example\n";

/// The caller with `dc:crm.pii` added (an agent grant that may read people).
fn with_pii(fx: &Fx, cx: &Ctx, on: bool) -> Ctx {
    let classes = if on {
        DataClassSet::from_iter([DataClass::CrmPii])
    } else {
        DataClassSet::from_iter([])
    };
    Ctx::builder(
        cx.actor().clone(),
        cx.principal().clone().with_data_classes(classes),
        fx.clock.clone(),
    )
    .build()
    .unwrap()
}

async fn setup() -> (Fx, Campaign) {
    let fx = Fx::new().await;
    fx.emails
        .add("jane.rowan@orchard.example", "P-1", "Jane Rowan");
    fx.emails.add("sam.lee@harbor.example", "P-2", "Sam Lee");
    fx.keys.person("P-1");
    fx.keys.person("P-2");
    let c = fx.live(&member(1), "Summit").await;
    (fx, c)
}

fn args(key: &str, csv: &str, idem: &str) -> Value {
    json!({"key": key, "csv": csv, "source_label": "Autumn summit",
        "url": "https://events.example/summit", "idempotency_key": idem})
}

async fn links(fx: &Fx) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM campaigns.lead_link")
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

fn csv_of(n: usize) -> String {
    std::iter::once("email,name\n".to_owned())
        .chain((0..n).map(|i| format!("guest{i}@event.example,Guest {i}\n")))
        .collect()
}

#[tokio::test]
async fn the_tool_is_a_write_in_the_partners_toolset_with_a_bounded_description() {
    let fx = Fx::new().await;
    let all = tools(&fx);
    let t = all.iter().find(|t| t.name == TOOL).unwrap();
    assert_eq!(t.access, Access::Write);
    assert_eq!(t.toolset, Toolset::CampaignsPartners);
    assert_eq!(t.scopes, &["campaigns:write"]);
    assert!(t.name.len() <= 48);
    assert!(t.description.chars().count() <= 1000);
    for word in [
        "product:read",
        "direct",
        "review",
        "dc:crm.pii",
        "campaigns.leads",
        "20",
    ] {
        assert!(t.description.contains(word), "lacks {word}");
    }
    let schema = serde_json::to_value((t.input)()).unwrap();
    let required = schema["required"].as_array().unwrap();
    for r in ["key", "csv", "source_label", "idempotency_key"] {
        assert!(required.iter().any(|x| x == r), "{r}");
    }
}

#[tokio::test]
async fn every_caller_type_imports_direct_and_gets_counts_only() {
    let (fx, c) = setup().await;
    let on = tools(&fx);
    for (i, who) in [Who::Pat, Who::Thread, Who::Loop].into_iter().enumerate() {
        let cx = with_pii(&fx, &caller(&fx, who, Some(PolicyMode::Direct)), true);
        let out = call_out(&on, TOOL, &cx, args(&c.key, CSV, &format!("i{i}")))
            .await
            .unwrap();
        assert_eq!(out.outcome, Outcome::Applied, "{i}");
        let v = out.value;
        assert_eq!(v["status"], "applied");
        assert_eq!(v["campaign"], c.key);
        assert_eq!(v["dry_run"], false);
        assert_eq!(v["rows"], 3);
        assert_eq!(v["suggested"], 1);
        assert_eq!(v["invalid"], 0);
        assert_eq!(v["erased"], 0);
        // The first call links two people; the rest find them already linked.
        assert_eq!(v["linked"], if i == 0 { 2 } else { 0 }, "{i}");
        assert_eq!(v["already_linked"], if i == 0 { 0 } else { 2 }, "{i}");
        let text = v.to_string();
        assert!(
            !text.contains("P-1") && !text.contains('@') && !text.contains("Jane"),
            "{text}"
        );
    }
    assert_eq!(links(&fx).await, 2);
    // A person caller needs no token policy.
    let out = call_out(
        &on,
        TOOL,
        &with_pii(&fx, &fx.cx(member(1)), true),
        args(&c.key, CSV, "person"),
    )
    .await
    .unwrap();
    assert_eq!(out.outcome, Outcome::Applied);
}

#[tokio::test]
async fn the_token_policy_refuses_deny_review_and_no_policy_and_record_only_answers() {
    let (fx, c) = setup().await;
    let on = tools(&fx);
    for (i, mode) in [Some(PolicyMode::Deny), Some(PolicyMode::Review), None]
        .into_iter()
        .enumerate()
    {
        let cx = with_pii(&fx, &caller(&fx, Who::Thread, mode), true);
        let e = call(&on, TOOL, &cx, args(&c.key, CSV, &format!("p{i}")))
            .await
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::Forbidden, "{i}");
    }
    let cx = with_pii(
        &fx,
        &caller(&fx, Who::Loop, Some(PolicyMode::RecordOnly)),
        true,
    );
    let out = call_out(&on, TOOL, &cx, args(&c.key, CSV, "ro"))
        .await
        .unwrap();
    assert_eq!(out.outcome, Outcome::Recorded);
    assert_eq!(links(&fx).await, 0);
}

#[tokio::test]
async fn it_needs_crm_pii_and_an_open_campaign() {
    let (fx, c) = setup().await;
    let on = tools(&fx);
    let no_pii = with_pii(
        &fx,
        &caller(&fx, Who::Thread, Some(PolicyMode::Direct)),
        false,
    );
    let e = call(&on, TOOL, &no_pii, args(&c.key, CSV, "n1"))
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::Forbidden);
    assert_eq!(links(&fx).await, 0);
    fx.force_status(&c.key, "closed").await;
    let cx = with_pii(
        &fx,
        &caller(&fx, Who::Thread, Some(PolicyMode::Direct)),
        true,
    );
    let e = call(&on, TOOL, &cx, args(&c.key, CSV, "n2"))
        .await
        .unwrap_err();
    assert_ne!(e.code, ErrorCode::Internal);
    assert_eq!(links(&fx).await, 0);
}

#[tokio::test]
async fn an_agent_may_send_20_rows_and_21_are_refused_with_no_link_created() {
    let (fx, c) = setup().await;
    let on = tools(&fx);
    let cx = with_pii(
        &fx,
        &caller(&fx, Who::Thread, Some(PolicyMode::Direct)),
        true,
    );
    let mut twenty_one = csv_of(19);
    twenty_one.push_str("jane.rowan@orchard.example,Jane\nsam.lee@harbor.example,Sam\n");
    let e = call(&on, TOOL, &cx, args(&c.key, &twenty_one, "big"))
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::ValidationFailed, "{e:?}");
    assert_eq!(links(&fx).await, 0);
    let mut twenty = csv_of(18);
    twenty.push_str("jane.rowan@orchard.example,Jane\nsam.lee@harbor.example,Sam\n");
    let v = call(&on, TOOL, &cx, args(&c.key, &twenty, "ok"))
        .await
        .unwrap();
    assert_eq!(
        (v["rows"].as_u64(), v["linked"].as_u64()),
        (Some(20), Some(2))
    );
    // Blank lines do not count, as the parser reads them.
    let blanks = format!("{}\n\n\n", csv_of(20));
    let v = call(&on, TOOL, &cx, args(&c.key, &blanks, "blanks"))
        .await
        .unwrap();
    assert_eq!(v["rows"], 20);
}

#[tokio::test]
async fn a_replay_returns_the_same_counts_and_a_dry_run_writes_nothing() {
    let (fx, c) = setup().await;
    let on = tools(&fx);
    let cx = with_pii(
        &fx,
        &caller(&fx, Who::Thread, Some(PolicyMode::Direct)),
        true,
    );
    let mut dry = args(&c.key, CSV, "d1");
    dry["dry_run"] = json!(true);
    let v = call(&on, TOOL, &cx, dry).await.unwrap();
    assert_eq!(
        (v["dry_run"].clone(), v["linked"].clone()),
        (json!(true), json!(2))
    );
    assert_eq!(links(&fx).await, 0);
    let first = call(&on, TOOL, &cx, args(&c.key, CSV, "r1")).await.unwrap();
    let again = call(&on, TOOL, &cx, args(&c.key, CSV, "r1")).await.unwrap();
    assert_eq!(first, again);
    assert_eq!(links(&fx).await, 2);
}

#[tokio::test]
async fn a_lost_response_after_a_committed_import_replays_the_first_counts() {
    let (fx, c) = setup().await;
    let on = tools(&fx);
    let cx = with_pii(
        &fx,
        &caller(&fx, Who::Thread, Some(PolicyMode::Direct)),
        true,
    );
    let e = wrapt_campaigns::testkit::failing(
        wrapt_campaigns::testkit::FailAt::AfterImport,
        call(&on, TOOL, &cx, args(&c.key, CSV, "lost1")),
    )
    .await
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::ServiceUnavailable);
    assert_eq!(links(&fx).await, 2, "the import committed");
    // The retry is answered from the row stored with the import: the first counts, not
    // `already_linked`.
    let again = call(&on, TOOL, &cx, args(&c.key, CSV, "lost1"))
        .await
        .unwrap();
    assert_eq!(again["linked"], 2);
    assert_eq!(again["already_linked"], 0);
    assert_eq!(links(&fx).await, 2);
}

#[tokio::test]
async fn a_replay_after_losing_the_campaign_is_refused_and_after_losing_pii_is_counts_only() {
    let (fx, c) = setup().await;
    let on = tools(&fx);
    let cx = with_pii(
        &fx,
        &caller(&fx, Who::Thread, Some(PolicyMode::Direct)),
        true,
    );
    let first = call(&on, TOOL, &cx, args(&c.key, CSV, "k1")).await.unwrap();
    // The data class is revoked: the replay is the stored counts, nothing personal.
    let no_pii = with_pii(&fx, &cx, false);
    let again = call(&on, TOOL, &no_pii, args(&c.key, CSV, "k1"))
        .await
        .unwrap();
    assert_eq!(first, again);
    assert!(!again.to_string().contains('@') && !again.to_string().contains("P-"));
    // The campaign is lost: refused, and nothing leaks.
    sqlx::query(
        "UPDATE campaigns.campaign SET visibility = 'restricted', owner_id = $1, acl_principals = ARRAY[$1]::uuid[]",
    )
    .bind(crate::support::user(2).as_uuid())
    .execute(fx.test.admin())
    .await
    .unwrap();
    let e = call(&on, TOOL, &cx, args(&c.key, CSV, "k1"))
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::NotFound);
}

#[tokio::test]
async fn no_table_holds_an_unmatched_email_or_a_person_key_in_an_agent_result() {
    let (fx, c) = setup().await;
    let on = tools(&fx);
    let cx = with_pii(
        &fx,
        &caller(&fx, Who::Thread, Some(PolicyMode::Direct)),
        true,
    );
    call(&on, TOOL, &cx, args(&c.key, CSV, "t1")).await.unwrap();
    let mut dry = args(&c.key, CSV, "t2");
    dry["dry_run"] = json!(true);
    call(&on, TOOL, &cx, dry).await.unwrap();
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT table_name::text FROM information_schema.tables \
         WHERE table_schema = 'campaigns' AND table_type = 'BASE TABLE'",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert!(tables.len() > 10, "{tables:?}");
    for t in tables {
        let hits: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT count(*) FROM campaigns.{t} x WHERE to_jsonb(x)::text ILIKE '%nowhere.example%' \
             OR to_jsonb(x)::text ILIKE '%no.one%' OR to_jsonb(x)::text ILIKE '%orchard.example%' \
             OR to_jsonb(x)::text ILIKE '%harbor.example%'"
        )))
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
        assert_eq!(hits, 0, "{t} stores an attendee email");
    }
    let stored: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM campaigns.agent_request WHERE result::text ~ 'P-[0-9]' OR result::text LIKE '%@%'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(stored, 0);
}

//! Partners, second group (CM4 P2b): feedback and its two routes, the access-expiry reminders,
//! erasure and export of partner text (C15), and the CRM merge consumer.

use serde_json::{Value, json};
use sqlx::Row;
use wrapt_campaigns::ACCESS_REMINDERS;
use wrapt_campaigns_api::{Campaign, CampaignsError, Partner, PartnerFeedback};
use wrapt_core::principal::Principal;

use crate::support::{Fx, agent_member, cmd, member, user};

const NAME: &str = "Maya Fictional";
const EMAIL: &str = "maya.fictional@blog.example";

async fn setup() -> (Fx, Principal, Campaign) {
    let fx = Fx::new().await;
    fx.people.person("P-1", NAME);
    fx.people.person("P-2", "Omar Fictional");
    for k in ["P-1", "P-2"] {
        fx.keys.person(k);
    }
    let owner = member(1);
    let c = fx.draft(&owner, "Partner outreach").await;
    (fx, owner, c)
}

async fn add(fx: &Fx, owner: &Principal, c: &Campaign, person: &str, outlet: &str) -> Partner {
    fx.partners
        .create_partner(
            &fx.cx(owner.clone()),
            &c.key,
            cmd(json!({"person_key": person, "outlet": outlet})),
        )
        .await
        .unwrap()
}

async fn quote(
    fx: &Fx,
    owner: &Principal,
    c: &Campaign,
    p: &Partner,
    text: &str,
) -> PartnerFeedback {
    fx.partners
        .add_feedback(
            &fx.cx(owner.clone()),
            &c.key,
            p.id,
            cmd(json!({"quote": text, "source": "Call on 2026-11-02"})),
        )
        .await
        .unwrap()
}

async fn partner_events(fx: &Fx, change: &str) -> Vec<Value> {
    fx.events("campaigns.partner.updated")
        .await
        .iter()
        .map(|r| r.get::<Value, _>("payload"))
        .filter(|p| p["change"] == change)
        .collect()
}

// ------------------------------------------------------------------------------------ feedback

#[tokio::test]
async fn feedback_is_recorded_listed_counted_and_deleted_by_people_only() {
    let (fx, owner, c) = setup().await;
    let cx = fx.cx(owner.clone());
    let p = add(&fx, &owner, &c, "P-1", "Fictional Blog").await;
    for bad in [
        json!({"quote": "  "}),
        json!({"quote": "x".repeat(2001)}),
        json!({"quote": "ok", "source": "s".repeat(501)}),
    ] {
        let e = fx
            .partners
            .add_feedback(&cx, &c.key, p.id, cmd(bad))
            .await
            .unwrap_err();
        assert!(matches!(e, CampaignsError::Invalid(_)), "{e:?}");
    }
    let f = quote(&fx, &owner, &c, &p, "  Onboarding was smooth  ").await;
    assert_eq!(f.quote, "Onboarding was smooth");
    assert_eq!(f.created_by.id, user(1));
    assert!(f.task_key.is_none() && !f.product_feedback && f.product_note_key.is_none());
    let d = fx.partners.partner(&cx, &c.key, p.id).await.unwrap();
    assert_eq!(d.partner.feedback_count, 1);
    assert_eq!(d.feedback.len(), 1);
    assert_eq!(d.events[0].kind.as_str(), "feedback");
    let added = partner_events(&fx, "feedback_added").await;
    assert_eq!(added.len(), 1);
    assert_eq!(added[0]["feedback_id"], json!(f.id));

    // A direct agent adds; an agent without the grant does not; an agent cannot delete.
    let (agent, _) = agent_member(&fx, 1, true);
    fx.partners
        .add_feedback(&agent, &c.key, p.id, cmd(json!({"quote": "Agent note"})))
        .await
        .unwrap();
    let (review, _) = agent_member(&fx, 1, false);
    assert_eq!(
        fx.partners
            .add_feedback(&review, &c.key, p.id, cmd(json!({"quote": "No"})))
            .await
            .unwrap_err(),
        CampaignsError::Forbidden
    );
    assert_eq!(
        fx.partners
            .delete_feedback(&agent, &c.key, p.id, f.id)
            .await
            .unwrap_err(),
        CampaignsError::AgentUnsupported
    );
    // Another partner's feedback id is not found through this partner.
    let other = add(&fx, &owner, &c, "P-2", "Other Blog").await;
    assert_eq!(
        fx.partners
            .delete_feedback(&cx, &c.key, other.id, f.id)
            .await
            .unwrap_err(),
        CampaignsError::NotFound
    );
    fx.partners
        .delete_feedback(&cx, &c.key, p.id, f.id)
        .await
        .unwrap();
    let d = fx.partners.partner(&cx, &c.key, p.id).await.unwrap();
    assert_eq!((d.partner.feedback_count, d.feedback.len()), (1, 1));
}

#[tokio::test]
async fn feedback_of_a_closed_campaign_cannot_change() {
    let (fx, owner, c) = setup().await;
    let cx = fx.cx(owner.clone());
    let p = add(&fx, &owner, &c, "P-1", "Fictional Blog").await;
    let f = quote(&fx, &owner, &c, &p, "Nice").await;
    fx.force_status(&c.key, "closed").await;
    assert_eq!(
        fx.partners
            .add_feedback(&cx, &c.key, p.id, cmd(json!({"quote": "More"})))
            .await
            .unwrap_err(),
        CampaignsError::Closed
    );
    assert_eq!(
        fx.partners
            .delete_feedback(&cx, &c.key, p.id, f.id)
            .await
            .unwrap_err(),
        CampaignsError::Closed
    );
    assert_eq!(
        fx.partners
            .feedback_to_task(&cx, &c.key, p.id, f.id, cmd(json!({})))
            .await
            .unwrap_err(),
        CampaignsError::Closed
    );
    assert_eq!(
        fx.partners
            .feedback_to_product(&cx, &c.key, p.id, f.id)
            .await
            .unwrap_err(),
        CampaignsError::Closed
    );
}

#[tokio::test]
async fn feedback_to_task_makes_one_task_of_the_campaign_with_the_plain_source() {
    let (fx, owner, c) = setup().await;
    let cx = fx.cx(owner.clone());
    let p = add(&fx, &owner, &c, "P-1", "Fictional Blog").await;
    let long = format!("{} tail", "q".repeat(80));
    let f = quote(&fx, &owner, &c, &p, &long).await;
    let routed = fx
        .partners
        .feedback_to_task(&cx, &c.key, p.id, f.id, cmd(json!({})))
        .await
        .unwrap();
    let key = routed.task_key.clone().unwrap();
    let created = fx.tasks.created();
    assert_eq!(created.len(), 1);
    let body = &created[0];
    assert_eq!(body["type"], "dev");
    assert_eq!(
        body["title"],
        format!("Feedback from Fictional Blog: {}", "q".repeat(80))
    );
    assert_eq!(body["source"]["ref"], c.key.as_str());
    assert_eq!(body["assignee_id"], json!(user(1)));
    assert_eq!(
        body["idempotency_key"],
        format!("campaigns.feedback_task:{}", f.id)
    );
    let short = &f.id.to_string()[..8];
    assert_eq!(
        body["description_md"],
        format!("Feedback {short} from partner P-1, {}", c.key)
    );
    // The same call again returns the same task and makes no second one.
    let again = fx
        .partners
        .feedback_to_task(&cx, &c.key, p.id, f.id, cmd(json!({})))
        .await
        .unwrap();
    assert_eq!(again.task_key.as_deref(), Some(key.as_str()));
    assert_eq!(fx.tasks.created().len(), 1);
    // It is the campaign's task: indexed, and the consumer keeps it there.
    assert_eq!(fx.indexed(&c.key).await, vec![key.clone()]);
    fx.task_event("tasks.task.created", &key).await;
    assert_eq!(fx.indexed(&c.key).await, vec![key.clone()]);
    let routed = partner_events(&fx, "feedback_routed").await;
    assert_eq!(routed.len(), 1);
    assert_eq!(routed[0]["route"], "task");
    assert_eq!(routed[0]["feedback_id"], json!(f.id));
}

#[tokio::test]
async fn feedback_to_task_names_the_partner_when_there_is_no_outlet_and_honours_a_title() {
    let (fx, owner, c) = setup().await;
    let cx = fx.cx(owner.clone());
    let p = add(&fx, &owner, &c, "P-1", "").await;
    let f = quote(&fx, &owner, &c, &p, "Line one\n\nline   two").await;
    fx.partners
        .feedback_to_task(&cx, &c.key, p.id, f.id, cmd(json!({})))
        .await
        .unwrap();
    assert_eq!(
        fx.tasks.created()[0]["title"],
        "Feedback from P-1: Line one line two"
    );
    let g = quote(&fx, &owner, &c, &p, "Second").await;
    fx.partners
        .feedback_to_task(
            &cx,
            &c.key,
            p.id,
            g.id,
            cmd(json!({"title": "Fix the importer"})),
        )
        .await
        .unwrap();
    assert_eq!(fx.tasks.created()[1]["title"], "Fix the importer");
}

#[tokio::test]
async fn a_failed_task_creation_leaves_the_feedback_unrouted_and_a_retry_makes_one_task() {
    let (fx, owner, c) = setup().await;
    let cx = fx.cx(owner.clone());
    let p = add(&fx, &owner, &c, "P-1", "Fictional Blog").await;
    let f = quote(&fx, &owner, &c, &p, "Needs work").await;
    fx.tasks.fail_create(true);
    assert_eq!(
        fx.partners
            .feedback_to_task(&cx, &c.key, p.id, f.id, cmd(json!({})))
            .await
            .unwrap_err(),
        CampaignsError::Unavailable
    );
    fx.tasks.fail_create(false);
    let ok = fx
        .partners
        .feedback_to_task(&cx, &c.key, p.id, f.id, cmd(json!({})))
        .await
        .unwrap();
    assert!(ok.task_key.is_some());
    assert_eq!(fx.tasks.created().len(), 1);
    // A lost bookkeeping write after the task was made: the retry finds the same task through
    // the idempotency key.
    let g = quote(&fx, &owner, &c, &p, "Another").await;
    sqlx::query("UPDATE campaigns.partner_feedback SET task_key = NULL WHERE id = $1")
        .bind(g.id)
        .execute(fx.test.admin())
        .await
        .unwrap();
    let first = fx
        .partners
        .feedback_to_task(&cx, &c.key, p.id, g.id, cmd(json!({})))
        .await
        .unwrap();
    sqlx::query("UPDATE campaigns.partner_feedback SET task_key = NULL WHERE id = $1")
        .bind(g.id)
        .execute(fx.test.admin())
        .await
        .unwrap();
    let second = fx
        .partners
        .feedback_to_task(&cx, &c.key, p.id, g.id, cmd(json!({})))
        .await
        .unwrap();
    assert_eq!(first.task_key, second.task_key);
    assert_eq!(fx.tasks.created().len(), 2);
}

#[tokio::test]
async fn a_feedback_task_follows_the_campaigns_access_and_stop() {
    let (fx, owner, c) = setup().await;
    let cx = fx.cx(owner.clone());
    let live = fx.live(&owner, "Live outreach").await;
    let p = add(&fx, &owner, &live, "P-1", "Fictional Blog").await;
    let f = quote(&fx, &owner, &live, &p, "Slow import").await;
    let key = fx
        .partners
        .feedback_to_task(&cx, &live.key, p.id, f.id, cmd(json!({})))
        .await
        .unwrap()
        .task_key
        .unwrap();
    let _ = c;
    fx.service
        .update(
            &cx,
            &live.key,
            crate::support::patch(json!({"visibility": "restricted", "team": [member(2).user_id]})),
            None,
        )
        .await
        .unwrap();
    fx.run_jobs(false).await;
    let t = fx.tasks.task(&key).unwrap();
    assert_eq!(t.visibility, "restricted");
    assert!(
        fx.deps
            .tasks
            .get()
            .unwrap()
            .get(&fx.cx(member(4)), &key)
            .await
            .is_err()
    );
    assert!(
        fx.deps
            .tasks
            .get()
            .unwrap()
            .get(&fx.cx(member(2)), &key)
            .await
            .is_ok()
    );
    fx.service
        .update(
            &cx,
            &live.key,
            crate::support::patch(json!({"team": []})),
            None,
        )
        .await
        .unwrap();
    fx.run_jobs(false).await;
    assert!(
        fx.deps
            .tasks
            .get()
            .unwrap()
            .get(&fx.cx(member(2)), &key)
            .await
            .is_err()
    );
    // Stopping with cancel cancels it.
    fx.service
        .act(
            &cx,
            &live.key,
            wrapt_campaigns_api::LifecycleCommand::Stop(wrapt_campaigns_api::StopCampaign {
                reason: wrapt_campaigns_api::StopReason::Budget,
                note: None,
                open_tasks: wrapt_campaigns_api::OpenTasks::Cancel,
            }),
            None,
        )
        .await
        .unwrap();
    fx.run_jobs(false).await;
    assert_eq!(fx.tasks.task(&key).unwrap().status, "canceled");
}

#[tokio::test]
async fn an_agent_routes_feedback_directly() {
    let (fx, owner, c) = setup().await;
    let p = add(&fx, &owner, &c, "P-1", "Fictional Blog").await;
    let f = quote(&fx, &owner, &c, &p, "Agent route").await;
    let (agent, _) = agent_member(&fx, 1, true);
    let r = fx
        .partners
        .feedback_to_task(&agent, &c.key, p.id, f.id, cmd(json!({})))
        .await
        .unwrap();
    assert!(r.task_key.is_some());
    let body = &fx.tasks.created()[0];
    assert!(body.get("assignee_id").is_none_or(Value::is_null));
}

// -------------------------------------------------------------------------- feedback to product

const PRODUCT_SPACE_SETTING: &str = "campaigns.product_feedback_space";

#[tokio::test]
async fn product_feedback_is_a_page_in_the_named_space_attached_to_the_campaign() {
    let (fx, owner, c) = setup().await;
    let cx = fx.cx(owner.clone());
    fx.notes.space("space-other", "Playbooks");
    fx.notes.space("space-pf", "Product feedback");
    let p = add(&fx, &owner, &c, "P-1", "Fictional Blog").await;
    let text = format!("{NAME} said the importer is slow {}", "z".repeat(70));
    let f = fx
        .partners
        .add_feedback(
            &cx,
            &c.key,
            p.id,
            cmd(json!({"quote": text, "source": format!("Email from {EMAIL}")})),
        )
        .await
        .unwrap();
    let routed = fx
        .partners
        .feedback_to_product(&cx, &c.key, p.id, f.id)
        .await
        .unwrap();
    assert!(routed.product_feedback);
    assert_eq!(routed.product_note_key.as_deref(), Some("N-1"));
    let pages = fx.notes.pages();
    assert_eq!(pages.len(), 1);
    let page = &pages[0].1;
    assert_eq!(page.space, "space-pf");
    assert_eq!(page.attach_to, c.key);
    let simple = f.id.simple().to_string();
    let short = &simple[simple.len() - 8..];
    let first60: String = text.chars().take(60).collect();
    assert_eq!(
        page.title,
        format!("Feedback {first60} ({}/{short})", c.key)
    );
    assert_eq!(
        page.idempotency_key,
        format!("campaigns.feedback_note:{}", f.id)
    );
    assert!(page.markdown.contains("P-1"));
    assert!(page.markdown.contains(&f.quote));
    // The partner is named by key only; the quote and source are the partner's own words.
    assert!(!page.markdown.contains("Maya Fictional said") || page.markdown.contains("> "));
    assert!(!page.markdown.contains("Fictional Blog"));
    // Again: the same page, no second.
    let again = fx
        .partners
        .feedback_to_product(&cx, &c.key, p.id, f.id)
        .await
        .unwrap();
    assert_eq!(again.product_note_key, routed.product_note_key);
    assert_eq!(fx.notes.pages().len(), 1);
    let ev = partner_events(&fx, "feedback_routed").await;
    assert_eq!(ev.len(), 1);
    assert_eq!(ev[0]["route"], "product");
}

#[tokio::test]
async fn the_space_comes_from_the_setting_else_the_name_else_the_request_is_refused() {
    let (fx, owner, c) = setup().await;
    let cx = fx.cx(owner.clone());
    let p = add(&fx, &owner, &c, "P-1", "Fictional Blog").await;
    let f = quote(&fx, &owner, &c, &p, "Needs a space").await;
    assert_eq!(
        fx.partners
            .feedback_to_product(&cx, &c.key, p.id, f.id)
            .await
            .unwrap_err(),
        CampaignsError::FeedbackSpaceMissing
    );
    assert!(fx.notes.pages().is_empty());
    // A configured space that is not listed is as good as none.
    fx.setting(PRODUCT_SPACE_SETTING, json!("space-gone")).await;
    fx.notes.space("space-pf", "product FEEDBACK");
    assert_eq!(
        fx.partners
            .feedback_to_product(&cx, &c.key, p.id, f.id)
            .await
            .unwrap_err(),
        CampaignsError::FeedbackSpaceMissing
    );
    fx.notes.space("space-cfg", "Anything");
    fx.setting(PRODUCT_SPACE_SETTING, json!("space-cfg")).await;
    fx.partners
        .feedback_to_product(&cx, &c.key, p.id, f.id)
        .await
        .unwrap();
    assert_eq!(fx.notes.pages()[0].1.space, "space-cfg");
    // Empty setting: the name lookup (case-insensitive).
    let g = quote(&fx, &owner, &c, &p, "Second").await;
    fx.setting(PRODUCT_SPACE_SETTING, json!("")).await;
    fx.partners
        .feedback_to_product(&cx, &c.key, p.id, g.id)
        .await
        .unwrap();
    assert_eq!(fx.notes.pages()[1].1.space, "space-pf");
}

#[tokio::test]
async fn a_notes_success_followed_by_a_local_failure_is_finished_by_a_retry_with_one_page() {
    let (fx, owner, c) = setup().await;
    fx.notes.space("space-pf", "Product feedback");
    let p = add(&fx, &owner, &c, "P-1", "Fictional Blog").await;
    let f = quote(&fx, &owner, &c, &p, "Retry me").await;
    sqlx::query(
        "CREATE FUNCTION campaigns.boom() RETURNS trigger LANGUAGE plpgsql AS \
         $$ BEGIN RAISE EXCEPTION 'boom'; END $$",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "CREATE TRIGGER boom BEFORE UPDATE ON campaigns.partner_feedback FOR EACH ROW \
         EXECUTE FUNCTION campaigns.boom()",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
    let first = fx.cx(owner.clone());
    assert_eq!(
        fx.partners
            .feedback_to_product(&first, &c.key, p.id, f.id)
            .await
            .unwrap_err(),
        CampaignsError::Unavailable
    );
    assert_eq!(fx.notes.pages().len(), 1);
    sqlx::query("DROP TRIGGER boom ON campaigns.partner_feedback")
        .execute(fx.test.admin())
        .await
        .unwrap();
    // Another caller (the idempotency key is per caller in Notes) finishes it.
    let second = fx.cx(member(2));
    let (agent, _) = agent_member(&fx, 2, true);
    let _ = agent;
    let done = fx
        .partners
        .feedback_to_product(&second, &c.key, p.id, f.id)
        .await;
    // Member 2 is not on the team: they cannot write; the owner retries instead.
    assert_eq!(done.unwrap_err(), CampaignsError::Forbidden);
    let done = fx
        .partners
        .feedback_to_product(&first, &c.key, p.id, f.id)
        .await
        .unwrap();
    assert_eq!(done.product_note_key.as_deref(), Some("N-1"));
    assert_eq!(fx.notes.pages().len(), 1);
}

#[tokio::test]
async fn a_second_caller_finds_the_page_the_first_made_by_its_title() {
    let (fx, owner, c) = setup().await;
    fx.notes.space("space-pf", "Product feedback");
    let p = add(&fx, &owner, &c, "P-1", "Fictional Blog").await;
    let f = quote(&fx, &owner, &c, &p, "Two callers").await;
    fx.service
        .update(
            &fx.cx(owner.clone()),
            &c.key,
            crate::support::patch(json!({"team": [member(2).user_id]})),
            None,
        )
        .await
        .unwrap();
    // The first caller's page exists, but the feedback row was never updated.
    sqlx::query(
        "CREATE FUNCTION campaigns.boom() RETURNS trigger LANGUAGE plpgsql AS \
         $$ BEGIN RAISE EXCEPTION 'boom'; END $$",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "CREATE TRIGGER boom BEFORE UPDATE ON campaigns.partner_feedback FOR EACH ROW \
         EXECUTE FUNCTION campaigns.boom()",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
    assert!(
        fx.partners
            .feedback_to_product(&fx.cx(owner.clone()), &c.key, p.id, f.id)
            .await
            .is_err()
    );
    sqlx::query("DROP TRIGGER boom ON campaigns.partner_feedback")
        .execute(fx.test.admin())
        .await
        .unwrap();
    let done = fx
        .partners
        .feedback_to_product(&fx.cx(member(2)), &c.key, p.id, f.id)
        .await
        .unwrap();
    assert_eq!(done.product_note_key.as_deref(), Some("N-1"));
    assert_eq!(fx.notes.pages().len(), 1, "one page, not two");
}

#[tokio::test]
async fn a_notes_failure_is_unavailable_and_changes_nothing() {
    let (fx, owner, c) = setup().await;
    fx.notes.space("space-pf", "Product feedback");
    let p = add(&fx, &owner, &c, "P-1", "Fictional Blog").await;
    let f = quote(&fx, &owner, &c, &p, "Down").await;
    fx.notes.fail(true);
    assert_eq!(
        fx.partners
            .feedback_to_product(&fx.cx(owner.clone()), &c.key, p.id, f.id)
            .await
            .unwrap_err(),
        CampaignsError::Unavailable
    );
    fx.notes.fail(false);
    let d = fx
        .partners
        .partner(&fx.cx(owner), &c.key, p.id)
        .await
        .unwrap();
    assert!(!d.feedback[0].product_feedback);
}

// ---------------------------------------------------------------------------- access reminders

async fn run_access_reminders(fx: &Fx) {
    let cx = wrapt_core::Ctx::system("campaigns.tests", fx.clock.clone());
    let mut tx = wrapt_db::Tx::begin(fx.test.db(), wrapt_campaigns::SCHEMA, &cx)
        .await
        .unwrap();
    fx.jobs
        .enqueue(
            &mut tx,
            wrapt_jobs::JobDraft::new(ACCESS_REMINDERS, &json!({})),
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    fx.run_jobs(false).await;
}

async fn grant(fx: &Fx, owner: &Principal, c: &Campaign, p: &Partner, days: i64, on: &str) {
    fx.partners
        .record_access(
            &fx.cx(owner.clone()),
            &c.key,
            p.id,
            cmd(
                json!({"kind": "trial", "workspace": "Fictional workspace", "granted_at": on,
                "length_days": days}),
            ),
            None,
        )
        .await
        .unwrap();
}

async fn reminder_state(fx: &Fx, p: &Partner) -> (Option<String>, bool, i64) {
    let r = sqlx::query(
        "SELECT reminder_task_key, reminder_notified_at IS NOT NULL AS notified, version \
         FROM campaigns.partner WHERE id = $1",
    )
    .bind(p.id)
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    (
        r.get("reminder_task_key"),
        r.get("notified"),
        r.get("version"),
    )
}

async fn fail_updates_when(fx: &Fx, condition: &str) {
    sqlx::query(
        "CREATE OR REPLACE FUNCTION campaigns.boom() RETURNS trigger LANGUAGE plpgsql AS \
         $$ BEGIN RAISE EXCEPTION 'boom'; END $$",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "CREATE TRIGGER boom BEFORE UPDATE ON campaigns.partner FOR EACH ROW WHEN ({condition}) \
         EXECUTE FUNCTION campaigns.boom()"
    )))
    .execute(fx.test.admin())
    .await
    .unwrap();
}

async fn heal(fx: &Fx) {
    sqlx::query("DROP TRIGGER boom ON campaigns.partner")
        .execute(fx.test.admin())
        .await
        .unwrap();
}

#[tokio::test]
async fn a_partner_whose_access_ends_within_two_weeks_gets_one_task_and_one_inbox_item() {
    let (fx, owner, c) = setup().await;
    let p = add(&fx, &owner, &c, "P-1", "Fictional Blog").await;
    // The clock starts on 2026-10-20: a 7-day trial ends on the 27th.
    grant(&fx, &owner, &c, &p, 7, "2026-10-20").await;
    let version = reminder_state(&fx, &p).await.2;
    run_access_reminders(&fx).await;
    let created = fx.tasks.created();
    assert_eq!(created.len(), 1);
    let t = &created[0];
    assert_eq!(t["type"], "mkt");
    assert_eq!(t["due_date"], "2026-10-27");
    assert_eq!(t["source"]["ref"], c.key.as_str());
    assert_eq!(t["assignee_id"], json!(user(1)));
    assert_eq!(
        t["title"],
        "Trial access ends for Fictional Blog: extend or close"
    );
    assert_eq!(
        t["idempotency_key"],
        format!("campaigns.access_reminder:{}:2026-10-27", p.id)
    );
    assert!(!t.to_string().contains(NAME));
    let drafts = fx.inbox.drafts();
    assert_eq!(drafts.len(), 1);
    assert_eq!(drafts[0].type_id, "campaigns.access_expiring");
    assert_eq!(drafts[0].recipients, vec![owner.user_id]);
    assert_eq!(
        drafts[0].dedupe_key.as_deref(),
        Some(&*format!("campaigns.access_expiring:{}:2026-10-27", p.id))
    );
    assert_eq!(drafts[0].subject_ref.as_ref().unwrap().to_string(), c.key);
    assert!(!drafts[0].title.contains(NAME) && !drafts[0].body_md.contains(NAME));
    let (key, notified, after) = reminder_state(&fx, &p).await;
    assert!(key.is_some() && notified);
    assert_eq!(after, version, "bookkeeping does not move the version");
    // A rerun, and a run a day later, make nothing more.
    run_access_reminders(&fx).await;
    fx.days(1);
    run_access_reminders(&fx).await;
    assert_eq!((fx.tasks.created().len(), fx.inbox.drafts().len()), (1, 1));
}

#[tokio::test]
async fn the_title_names_the_partner_by_key_when_there_is_no_outlet() {
    let (fx, owner, c) = setup().await;
    let p = add(&fx, &owner, &c, "P-1", "").await;
    grant(&fx, &owner, &c, &p, 7, "2026-10-20").await;
    run_access_reminders(&fx).await;
    assert_eq!(
        fx.tasks.created()[0]["title"],
        "Trial access ends for P-1: extend or close"
    );
}

#[tokio::test]
async fn a_partner_is_reminded_only_inside_the_two_week_window() {
    let (fx, owner, c) = setup().await;
    let p = add(&fx, &owner, &c, "P-1", "Fictional Blog").await;
    // No expiry at all: never.
    fx.partners
        .record_access(
            &fx.cx(owner.clone()),
            &c.key,
            p.id,
            cmd(json!({"kind": "free_plan", "granted_at": "2026-10-20"})),
            None,
        )
        .await
        .unwrap();
    run_access_reminders(&fx).await;
    assert!(fx.tasks.created().is_empty());
    // Ends in 20 days: not yet; a week later it is 13 days away and is raised.
    grant(&fx, &owner, &c, &p, 20, "2026-10-20").await;
    run_access_reminders(&fx).await;
    assert!(fx.tasks.created().is_empty());
    fx.days(7);
    run_access_reminders(&fx).await;
    assert_eq!(fx.tasks.created().len(), 1);
}

#[tokio::test]
async fn a_failure_after_the_task_was_made_is_finished_by_the_next_run() {
    let (fx, owner, c) = setup().await;
    let p = add(&fx, &owner, &c, "P-1", "Fictional Blog").await;
    grant(&fx, &owner, &c, &p, 7, "2026-10-20").await;
    fail_updates_when(&fx, "NEW.reminder_task_key IS NOT NULL").await;
    run_access_reminders(&fx).await;
    assert_eq!(fx.tasks.created().len(), 1);
    assert_eq!(reminder_state(&fx, &p).await.0, None);
    assert!(fx.inbox.drafts().is_empty(), "the item waits for the key");
    heal(&fx).await;
    run_access_reminders(&fx).await;
    run_access_reminders(&fx).await;
    assert_eq!(fx.tasks.created().len(), 1, "the same task, found again");
    let (key, notified, _) = reminder_state(&fx, &p).await;
    assert!(key.is_some() && notified);
    assert_eq!(fx.inbox.drafts().len(), 1);
}

#[tokio::test]
async fn a_failure_after_the_inbox_item_before_the_bookkeeping_is_finished_by_the_next_run() {
    let (fx, owner, c) = setup().await;
    let p = add(&fx, &owner, &c, "P-1", "Fictional Blog").await;
    grant(&fx, &owner, &c, &p, 7, "2026-10-20").await;
    fail_updates_when(&fx, "NEW.reminder_notified_at IS NOT NULL").await;
    run_access_reminders(&fx).await;
    assert_eq!(fx.tasks.created().len(), 1);
    assert!(reminder_state(&fx, &p).await.0.is_some());
    assert!(!reminder_state(&fx, &p).await.1);
    let raised = fx.inbox.drafts().len();
    assert!(raised >= 1);
    heal(&fx).await;
    run_access_reminders(&fx).await;
    assert!(reminder_state(&fx, &p).await.1);
    let drafts = fx.inbox.drafts();
    // The item may have been raised again, under the same dedupe key (the Inbox updates it).
    assert!(drafts.iter().all(|d| d.dedupe_key == drafts[0].dedupe_key));
    let after = drafts.len();
    run_access_reminders(&fx).await;
    assert_eq!(fx.inbox.drafts().len(), after, "complete: nothing more");
    assert_eq!(fx.tasks.created().len(), 1);
}

#[tokio::test]
async fn a_closed_campaign_is_skipped_and_the_module_switch_silences_the_job() {
    let (fx, owner, c) = setup().await;
    let p = add(&fx, &owner, &c, "P-1", "Fictional Blog").await;
    grant(&fx, &owner, &c, &p, 7, "2026-10-20").await;
    fx.gate(false).await;
    run_access_reminders(&fx).await;
    assert!(fx.tasks.created().is_empty());
    fx.gate(true).await;
    fx.force_status(&c.key, "closed").await;
    run_access_reminders(&fx).await;
    assert!(fx.tasks.created().is_empty() && fx.inbox.drafts().is_empty());
    assert_eq!(reminder_state(&fx, &p).await.0, None);
}

#[tokio::test]
async fn recording_access_again_arms_a_new_reminder() {
    let (fx, owner, c) = setup().await;
    let p = add(&fx, &owner, &c, "P-1", "Fictional Blog").await;
    grant(&fx, &owner, &c, &p, 7, "2026-10-20").await;
    run_access_reminders(&fx).await;
    assert_eq!(fx.tasks.created().len(), 1);
    // Extended by five days: a new expiry, a new reminder.
    grant(&fx, &owner, &c, &p, 12, "2026-10-20").await;
    assert_eq!(reminder_state(&fx, &p).await.0, None);
    run_access_reminders(&fx).await;
    let created = fx.tasks.created();
    assert_eq!(created.len(), 2);
    assert_eq!(created[1]["due_date"], "2026-11-01");
    assert_eq!(fx.inbox.drafts().len(), 2);
    assert_ne!(
        fx.inbox.drafts()[0].dedupe_key,
        fx.inbox.drafts()[1].dedupe_key
    );
}

// ------------------------------------------------------------------------------------ privacy

mod erasure {
    use uuid::Uuid;
    use wrapt_campaigns::CampaignsPrivacy;
    use wrapt_privacy_api::{
        EraseAction, EraseMode, LegalHolds, PrivacyCtx, PrivacyHandler, SubjectIdentifiers,
        SubjectKind,
    };

    use super::*;

    const WHO: &str = "Jane Rowan";
    const MAIL: &str = "jane.rowan@orchard.example";

    fn subject() -> SubjectIdentifiers {
        let mut s = SubjectIdentifiers::new(SubjectKind::ExternalPerson);
        s.names = vec![WHO.to_owned()];
        s.emails = vec![MAIL.to_owned()];
        s.person_refs = vec!["P-7".to_owned()];
        s
    }

    fn pcx(fx: &Fx, holds: LegalHolds) -> PrivacyCtx {
        PrivacyCtx::system("campaigns", fx.clock.clone(), holds, None)
    }

    /// A partner of `person` whose every text field names the subject.
    async fn full(fx: &Fx, owner: &Principal, c: &Campaign, person: &str) -> Partner {
        let cx = fx.cx(owner.clone());
        let p = fx
            .partners
            .create_partner(
                &cx,
                &c.key,
                cmd(
                    json!({"person_key": person, "outlet": format!("{WHO}'s Orchard Blog"),
                    "outlet_url": format!("https://orchard.example/?by={MAIL}"),
                    "notes": format!("Met {WHO} ({MAIL}) at a talk")}),
                ),
            )
            .await
            .unwrap();
        fx.partners
            .update_partner(
                &cx,
                &c.key,
                p.id,
                cmd(json!({
                    "reach": {"audience": 900, "source": format!("{WHO}'s own stats"), "as_of": "2026-10-20"},
                    "fee": {"amount_minor": 1000, "currency": "USD"},
                    "deliverables": [
                        {"kind": "post", "title": format!("{WHO} reviews us"), "url": format!("https://orchard.example/{MAIL}")},
                        {"kind": "video", "title": "Walkthrough"}]})),
                None,
            )
            .await
            .unwrap();
        fx.partners
            .move_partner(
                &cx,
                &c.key,
                p.id,
                cmd(json!({"stage": "contacted", "note": format!("Emailed {MAIL}")})),
                None,
            )
            .await
            .unwrap();
        fx.partners
            .record_access(
                &cx,
                &c.key,
                p.id,
                cmd(
                    json!({"kind": "trial", "length_days": 14, "granted_at": "2026-10-20",
                    "workspace": format!("{WHO} workspace"), "note": format!("Sent to {MAIL}")}),
                ),
                None,
            )
            .await
            .unwrap();
        fx.partners
            .add_feedback(
                &cx,
                &c.key,
                p.id,
                cmd(json!({"quote": format!("{WHO} says it is great"), "source": format!("Mail from {MAIL}")})),
            )
            .await
            .unwrap();
        p
    }

    async fn partner_text(fx: &Fx, id: Uuid) -> String {
        sqlx::query_scalar(
            "SELECT concat_ws(' ', p.notes, p.outlet, p.outlet_url, p.access::text, p.reach::text, \
                p.deliverables::text, \
                (SELECT string_agg(e.detail, ' ') FROM campaigns.partner_event e WHERE e.partner_id = p.id), \
                (SELECT string_agg(concat_ws(' ', f.quote, f.source), ' ') FROM campaigns.partner_feedback f WHERE f.partner_id = p.id)) \
             FROM campaigns.partner p WHERE p.id = $1",
        )
        .bind(id)
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
    }

    async fn world() -> (Fx, Principal, Campaign, Partner, Partner) {
        let fx = Fx::new().await;
        for (k, n) in [("P-7", WHO), ("P-2", "Omar Fictional")] {
            fx.people.person(k, n);
            fx.keys.person(k);
        }
        sqlx::query(
            "INSERT INTO graph.entity (id, prefix, number, module, entity_type, title, visibility) \
             VALUES ($1, 'P', 7, 'crm', 'person', 'Jane', 'org')",
        )
        .bind(Uuid::now_v7())
        .execute(fx.test.admin())
        .await
        .unwrap();
        let owner = member(1);
        let c = fx.draft(&owner, "Orchard outreach").await;
        let mine = full(&fx, &owner, &c, "P-7").await;
        let other = full(&fx, &owner, &c, "P-2").await;
        (fx, owner, c, mine, other)
    }

    async fn campaign_id(fx: &Fx, c: &Campaign) -> Uuid {
        sqlx::query_scalar("SELECT id FROM campaigns.campaign WHERE number = $1")
            .bind(c.key.trim_start_matches("MC-").parse::<i64>().unwrap())
            .fetch_one(fx.test.admin())
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn erasure_anonymises_the_subjects_partner_and_redacts_everyone_elses() {
        let (fx, owner, c, mine, other) = world().await;
        let handler = CampaignsPrivacy::new(&fx.deps);
        let cx = pcx(&fx, LegalHolds::empty());
        assert!(partner_text(&fx, mine.id).await.contains(WHO));
        let links = "SELECT count(*) FROM graph.link WHERE kind = 'partner_of'";
        let linked: i64 = sqlx::query_scalar(links)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
        assert_eq!(linked, 1, "only P-7 has a graph entity here");

        // Find and export see the rows before the erasure.
        let found = handler.find(&cx, &subject()).await.unwrap();
        let n = |store: &str, relation: &str| {
            found
                .iter()
                .find(|f| f.store == store && f.relation == relation)
                .map_or(0, |f| f.count)
        };
        assert_eq!(n("campaigns.partner", "person"), 1, "{found:?}");
        assert_eq!(n("campaigns.partner_feedback", "person"), 1, "{found:?}");
        assert_eq!(n("campaigns.partner", "text"), 2, "{found:?}");
        assert!(n("campaigns.partner_event", "text") >= 1, "{found:?}");
        assert!(n("campaigns.partner_feedback", "text") >= 1, "{found:?}");
        let bundle = handler.export(&cx, &subject()).await.unwrap();
        for store in [
            "campaigns.partner",
            "campaigns.partner_event",
            "campaigns.partner_feedback",
        ] {
            let s = bundle.sections.iter().find(|s| s.store == store);
            assert!(s.is_some_and(|s| !s.rows.is_empty()), "{store}");
        }
        let exported = serde_json::to_string(
            &bundle
                .sections
                .iter()
                .flat_map(|s| s.rows.iter().map(|r| r.data.clone()))
                .collect::<Vec<_>>(),
        )
        .unwrap();
        assert!(exported.contains("Orchard Blog") && exported.contains("talk"));

        let version: i64 =
            sqlx::query_scalar("SELECT version FROM campaigns.partner WHERE id = $1")
                .bind(mine.id)
                .fetch_one(fx.test.admin())
                .await
                .unwrap();
        let report = handler
            .erase(&cx, &subject(), EraseMode::Pseudonymize)
            .await
            .unwrap();
        let did = |store: &str, action: EraseAction| {
            report
                .entries
                .iter()
                .find(|e| e.store == store && e.action == action)
                .map_or(0, |e| e.count)
        };
        assert_eq!(did("campaigns.partner_feedback", EraseAction::Deleted), 1);
        assert!(
            did("campaigns.partner", EraseAction::Redacted) >= 2,
            "{report:?}"
        );

        // The subject's partner survives anonymous, with its counts.
        let d = fx
            .partners
            .partner(&fx.cx(owner.clone()), &c.key, mine.id)
            .await
            .unwrap();
        assert_eq!(d.partner.person.key, None);
        assert_eq!(d.partner.person.name, "Erased partner");
        assert_eq!(d.partner.deliverables.len(), 2);
        assert_eq!(d.partner.cost.len(), 1);
        assert_eq!(d.partner.feedback_count, 0);
        assert!(d.feedback.is_empty());
        assert!(!d.events.is_empty());
        let text = partner_text(&fx, mine.id).await;
        assert!(!text.contains(WHO) && !text.contains(MAIL), "{text}");
        let v: i64 = sqlx::query_scalar("SELECT version FROM campaigns.partner WHERE id = $1")
            .bind(mine.id)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
        assert_eq!(v, version + 1);
        assert_eq!(
            sqlx::query_scalar::<_, i64>(links)
                .fetch_one(fx.test.admin())
                .await
                .unwrap(),
            0,
            "the partner_of link is gone"
        );

        // The other partner keeps its person and loses the subject from every field.
        let d = fx
            .partners
            .partner(&fx.cx(owner), &c.key, other.id)
            .await
            .unwrap();
        assert_eq!(d.partner.person.key.as_deref(), Some("P-2"));
        assert_eq!(d.feedback.len(), 1);
        let text = partner_text(&fx, other.id).await;
        assert!(!text.contains(WHO) && !text.contains(MAIL), "{text}");
        assert!(text.contains("[erased]"), "{text}");

        // Nothing is left to do, and nothing is found.
        let again = handler
            .erase(&cx, &subject(), EraseMode::Pseudonymize)
            .await
            .unwrap();
        assert_eq!(
            (again.total_changed(), again.total_retained()),
            (0, 0),
            "{again:?}"
        );
        assert!(
            handler
                .find(&cx, &subject())
                .await
                .unwrap()
                .iter()
                .all(|f| !f.store.starts_with("campaigns.partner"))
        );
    }

    /// The log of a merge holds a deleted partner whole (notes, outlet) and the evidence of lead
    /// links: erasing either merged person deletes the rows of the merge, except where a legal hold
    /// covers the campaign; the log of other people stays.
    #[tokio::test]
    async fn erasing_a_person_deletes_the_merge_log_of_their_merges_and_a_hold_keeps_its_rows() {
        let (fx, owner, c) = setup().await;
        let held = fx.draft(&owner, "Held outreach").await;
        let (c_id, held_id) = (campaign_id(&fx, &c).await, campaign_id(&fx, &held).await);
        let insert = |keys: [&'static str; 2], campaign: Uuid| {
            let pool = fx.test.admin().clone();
            async move {
                sqlx::query(
                    "INSERT INTO campaigns.merge_move \
                       (merge_record_id, table_name, row_id, campaign_id, person_keys, action, before) \
                     VALUES ($1, 'partner', $2, $3, $4, 'deleted', $5)",
                )
                .bind(Uuid::now_v7())
                .bind(Uuid::now_v7().to_string())
                .bind(campaign)
                .bind(keys.as_slice())
                .bind(json!({"notes": format!("Met {WHO} at a talk")}))
                .execute(&pool)
                .await
                .unwrap();
            }
        };
        insert(["P-7", "P-8"], c_id).await;
        insert(["P-7", "P-8"], held_id).await;
        insert(["P-1", "P-2"], c_id).await;
        let handler = CampaignsPrivacy::new(&fx.deps);
        let found = handler
            .find(&pcx(&fx, LegalHolds::empty()), &subject())
            .await
            .unwrap();
        let line = found
            .iter()
            .find(|f| f.store == "campaigns.merge_move")
            .expect("the log is found");
        assert_eq!(line.count, 2);
        let report = handler
            .erase(
                &pcx(&fx, LegalHolds::new([held_id])),
                &subject(),
                EraseMode::Delete,
            )
            .await
            .unwrap();
        let gone = report
            .entries
            .iter()
            .find(|e| e.store == "campaigns.merge_move" && e.action == EraseAction::Deleted)
            .expect("the deletion is reported");
        assert_eq!(gone.count, 1);
        assert!(
            report
                .entries
                .iter()
                .any(|e| e.store == "campaigns.merge_move"
                    && matches!(e.action, EraseAction::Retained { .. })),
            "{report:?}"
        );
        let left: Vec<Vec<String>> =
            sqlx::query_scalar("SELECT person_keys FROM campaigns.merge_move ORDER BY person_keys")
                .fetch_all(fx.test.admin())
                .await
                .unwrap();
        assert_eq!(
            left,
            vec![
                vec!["P-1".to_owned(), "P-2".to_owned()],
                vec!["P-7".to_owned(), "P-8".to_owned()]
            ],
            "the held campaign's row and the other people's row stay"
        );
    }

    #[tokio::test]
    async fn a_campaign_under_legal_hold_keeps_its_partners_and_is_reported_retained() {
        let (fx, _, c, mine, other) = world().await;
        let held = campaign_id(&fx, &c).await;
        let handler = CampaignsPrivacy::new(&fx.deps);
        let report = handler
            .erase(
                &pcx(&fx, LegalHolds::new([held])),
                &subject(),
                EraseMode::Delete,
            )
            .await
            .unwrap();
        for id in [mine.id, other.id] {
            let t = partner_text(&fx, id).await;
            assert!(t.contains(WHO) && t.contains(MAIL), "{t}");
        }
        let key: Option<String> =
            sqlx::query_scalar("SELECT person_key FROM campaigns.partner WHERE id = $1")
                .bind(mine.id)
                .fetch_one(fx.test.admin())
                .await
                .unwrap();
        assert_eq!(key.as_deref(), Some("P-7"));
        assert!(
            report
                .entries
                .iter()
                .any(|e| matches!(e.action, EraseAction::Retained { .. })
                    && e.store.starts_with("campaigns.partner")),
            "{report:?}"
        );
    }
}

// ----------------------------------------------------------------------------------- CRM merge

mod merging {
    use super::*;
    use uuid::Uuid;

    async fn person_entity(fx: &Fx, n: i64) -> Uuid {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO graph.entity (id, prefix, number, module, entity_type, title, visibility) \
             VALUES ($1, 'P', $2, 'crm', 'person', 'Fictional', 'org')",
        )
        .bind(id)
        .bind(n)
        .execute(fx.test.admin())
        .await
        .unwrap();
        id
    }

    /// The `directory.person.merged` event the Directory's merge emits, as the consumers read it.
    async fn merged(fx: &Fx, loser: (i64, Uuid), winner: (i64, Uuid)) -> Uuid {
        let record = Uuid::now_v7();
        fx.merged_ids(
            &format!("P-{}", loser.0),
            &format!("P-{}", winner.0),
            record,
            loser.1,
            winner.1,
        )
        .await;
        record
    }

    async fn keys(fx: &Fx, c: &Campaign) -> Vec<Option<String>> {
        sqlx::query_scalar(
            "SELECT p.person_key FROM campaigns.partner p JOIN campaigns.campaign c ON c.id = p.campaign_id \
             WHERE c.number = $1 ORDER BY p.id",
        )
        .bind(c.key.trim_start_matches("MC-").parse::<i64>().unwrap())
        .fetch_all(fx.test.admin())
        .await
        .unwrap()
    }

    async fn world() -> (Fx, Principal, Campaign) {
        let (fx, owner, c) = setup().await;
        fx.people.person("P-3", "Lena Fictional");
        fx.keys.person("P-3");
        (fx, owner, c)
    }

    #[tokio::test]
    async fn a_merged_person_is_repointed_to_the_survivor() {
        let (fx, owner, c) = world().await;
        let (l, w) = (person_entity(&fx, 1).await, person_entity(&fx, 2).await);
        let p = add(&fx, &owner, &c, "P-1", "Fictional Blog").await;
        let other = fx.draft(&owner, "Other").await;
        let q = add(&fx, &owner, &other, "P-1", "Second Blog").await;
        let version = fx
            .partners
            .partner(&fx.cx(owner.clone()), &c.key, p.id)
            .await
            .unwrap()
            .partner
            .version;
        fx.people.merge("P-1", "P-2");
        merged(&fx, (1, l), (2, w)).await;
        assert_eq!(keys(&fx, &c).await, vec![Some("P-2".to_owned())]);
        assert_eq!(keys(&fx, &other).await, vec![Some("P-2".to_owned())]);
        let d = fx
            .partners
            .partner(&fx.cx(owner.clone()), &c.key, p.id)
            .await
            .unwrap();
        assert_eq!(d.partner.person.key.as_deref(), Some("P-2"));
        assert_eq!(d.partner.person.name, "Omar Fictional");
        assert!(d.partner.version.get() > version.get());
        assert_eq!(d.events[0].kind.as_str(), "merged");
        let ev = partner_events(&fx, "merged").await;
        assert_eq!(ev.len(), 2);
        assert!(!ev[0].to_string().contains("P-"));
        let _ = q;
        // The merged person's key can no longer be added; the survivor is already a partner.
        assert_eq!(
            fx.partners
                .create_partner(
                    &fx.cx(owner),
                    &c.key,
                    cmd(json!({"person_key": "P-1", "outlet": "Again"}))
                )
                .await
                .unwrap_err(),
            CampaignsError::PartnerExists
        );
    }

    #[tokio::test]
    async fn when_the_survivor_is_a_partner_too_the_rows_are_combined() {
        let (fx, owner, c) = world().await;
        let cx = fx.cx(owner.clone());
        let (l, w) = (person_entity(&fx, 1).await, person_entity(&fx, 2).await);
        let loser = add(&fx, &owner, &c, "P-1", "Loser Blog").await;
        let keep = add(&fx, &owner, &c, "P-2", "Survivor Blog").await;
        fx.partners
            .update_partner(
                &cx,
                &c.key,
                loser.id,
                cmd(json!({"notes": "Loser note",
                    "deliverables": [{"kind": "post", "title": "Loser post"}]})),
                None,
            )
            .await
            .unwrap();
        fx.partners
            .update_partner(
                &cx,
                &c.key,
                keep.id,
                cmd(json!({"notes": "Survivor note",
                    "deliverables": [{"kind": "video", "title": "Survivor video"}]})),
                None,
            )
            .await
            .unwrap();
        let f = quote(&fx, &owner, &c, &loser, "From the loser").await;
        fx.partners
            .create_partner_link(
                &cx,
                &c.key,
                loser.id,
                cmd(json!({"destination_url": "https://example.com/start"})),
            )
            .await
            .unwrap();
        fx.people.merge("P-1", "P-2");
        merged(&fx, (1, l), (2, w)).await;
        assert_eq!(keys(&fx, &c).await, vec![Some("P-2".to_owned())]);
        let d = fx.partners.partner(&cx, &c.key, keep.id).await.unwrap();
        assert_eq!(d.partner.outlet, "Survivor Blog");
        assert_eq!(d.partner.notes, "Survivor note\n\nLoser note");
        let titles: Vec<_> = d
            .partner
            .deliverables
            .iter()
            .map(|x| x.title.clone())
            .collect();
        assert_eq!(titles, ["Survivor video", "Loser post"]);
        assert_eq!(d.feedback.len(), 1);
        assert_eq!(d.feedback[0].id, f.id);
        assert!(d.events.iter().any(|e| e.kind.as_str() == "merged"));
        assert!(d.events.iter().any(|e| e.kind.as_str() == "created"));
        // The loser's tracked link now belongs to the survivor's row, and the survivor has it.
        let refs: Vec<Option<String>> = sqlx::query_scalar(
            "SELECT partner_ref FROM campaigns.tracked_link WHERE partner_ref IS NOT NULL",
        )
        .fetch_all(fx.test.admin())
        .await
        .unwrap();
        assert_eq!(refs, vec![Some(keep.id.to_string())]);
        assert!(d.partner.link.is_some());
        assert_eq!(
            fx.partners
                .partner(&cx, &c.key, loser.id)
                .await
                .unwrap_err(),
            CampaignsError::NotFound
        );
        assert_eq!(partner_events(&fx, "merged").await.len(), 1);
    }

    /// Every row the partner merge touches is logged with its before-image: the loser's deleted
    /// row whole (so the deliverables the cap dropped are still there), the survivor's row before
    /// and after, the moved history, feedback and tracked link, the new `merged` history row, and a
    /// partner that simply moved to the survivor.
    #[tokio::test]
    async fn merge_move_logs_before_images() {
        let (fx, owner, c) = world().await;
        let cx = fx.cx(owner.clone());
        let (lid, wid) = (person_entity(&fx, 1).await, person_entity(&fx, 2).await);
        let loser = add(&fx, &owner, &c, "P-1", "Loser Blog").await;
        let keep = add(&fx, &owner, &c, "P-2", "Survivor Blog").await;
        let other = fx.draft(&owner, "Other outreach").await;
        let lone = add(&fx, &owner, &other, "P-1", "Lone Blog").await;
        for (p, n, tag, note) in [
            (&loser, 15, "L", "Loser note"),
            (&keep, 12, "S", "Survivor note"),
        ] {
            let list: Vec<Value> = (0..n)
                .map(|i| json!({"kind": "post", "title": format!("{tag}{i}")}))
                .collect();
            fx.partners
                .update_partner(
                    &cx,
                    &c.key,
                    p.id,
                    cmd(json!({"notes": note, "deliverables": list})),
                    None,
                )
                .await
                .unwrap();
        }
        let f = quote(&fx, &owner, &c, &loser, "From the loser").await;
        fx.partners
            .create_partner_link(
                &cx,
                &c.key,
                loser.id,
                cmd(json!({"destination_url": "https://example.com/start"})),
            )
            .await
            .unwrap();
        let link: Uuid =
            sqlx::query_scalar("SELECT id FROM campaigns.tracked_link WHERE partner_ref = $1")
                .bind(loser.id.to_string())
                .fetch_one(fx.test.admin())
                .await
                .unwrap();
        let history: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM campaigns.partner_event WHERE partner_id = $1 ORDER BY id",
        )
        .bind(loser.id)
        .fetch_all(fx.test.admin())
        .await
        .unwrap();
        assert!(history.len() >= 2, "{history:?}");

        fx.people.merge("P-1", "P-2");
        let record = merged(&fx, (1, lid), (2, wid)).await;
        let log = fx.moves(record).await;
        let find = |table: &str, row: Uuid| {
            log.iter()
                .find(|m| m.0 == table && m.1 == row.to_string())
                .unwrap_or_else(|| panic!("{table} {row}: {log:?}"))
        };
        // The loser's row is deleted whole.
        let l = find("partner", loser.id);
        assert_eq!(l.2, "deleted");
        let before = l.3.as_ref().unwrap();
        assert_eq!(before["person_key"], "P-1");
        assert_eq!(before["notes"], "Loser note");
        assert_eq!(before["outlet"], "Loser Blog");
        assert_eq!(before["deliverables"].as_array().unwrap().len(), 15);
        assert_eq!(l.4, None);
        // The survivor's row, before and after: the deliverables are capped at 20.
        let l = find("partner", keep.id);
        assert_eq!(l.2, "coalesced");
        let (before, after) = (l.3.as_ref().unwrap(), l.4.as_ref().unwrap());
        assert_eq!(before["notes"], "Survivor note");
        assert_eq!(before["deliverables"].as_array().unwrap().len(), 12);
        assert_eq!(after["notes"], "Survivor note\n\nLoser note");
        assert_eq!(after["deliverables"].as_array().unwrap().len(), 20);
        // A partner whose campaign has no row of the survivor's moves.
        let l = find("partner", lone.id);
        assert_eq!(l.2, "moved");
        assert_eq!(l.3.as_ref().unwrap()["person_key"], "P-1");
        assert_eq!(l.4.as_ref().unwrap()["person_key"], "P-2");
        // The children moved onto the survivor's row.
        for h in &history {
            let l = find("partner_event", *h);
            assert_eq!(l.2, "moved");
            assert_eq!(l.3.as_ref().unwrap()["partner_id"], json!(loser.id));
            assert_eq!(l.4.as_ref().unwrap()["partner_id"], json!(keep.id));
        }
        let l = find("partner_feedback", f.id);
        assert_eq!(l.2, "moved");
        assert_eq!(l.3.as_ref().unwrap()["partner_id"], json!(loser.id));
        assert_eq!(l.4.as_ref().unwrap()["partner_id"], json!(keep.id));
        let l = find("tracked_link", link);
        assert_eq!(l.2, "moved");
        assert_eq!(l.3.as_ref().unwrap()["partner_ref"], loser.id.to_string());
        assert_eq!(l.4.as_ref().unwrap()["partner_ref"], keep.id.to_string());
        // The `merged` history rows the merge wrote (one per partner it changed).
        let created: Vec<_> = log
            .iter()
            .filter(|m| m.0 == "partner_event" && m.2 == "created")
            .collect();
        assert_eq!(created.len(), 2, "{log:?}");
        assert!(created.iter().all(|m| m.3.is_none()));
        assert!(
            created
                .iter()
                .all(|m| m.4.as_ref().unwrap()["kind"] == "merged")
        );
        // Nothing else: the three partner rows, the children, the two new history rows and the
        // person redirect the lead links' consumer records for the same event.
        assert_eq!(log.len(), 3 + history.len() + 1 + 1 + 2 + 1, "{log:?}");
        // Delivering the same merge record again logs nothing more.
        fx.merged_ids("P-1", "P-2", record, lid, wid).await;
        assert_eq!(fx.moves(record).await.len(), log.len());
    }

    #[tokio::test]
    async fn deliverables_are_appended_only_up_to_twenty() {
        let (fx, owner, c) = world().await;
        let cx = fx.cx(owner.clone());
        let (l, w) = (person_entity(&fx, 1).await, person_entity(&fx, 2).await);
        let loser = add(&fx, &owner, &c, "P-1", "Loser Blog").await;
        let keep = add(&fx, &owner, &c, "P-2", "Survivor Blog").await;
        for (p, n, tag) in [(&loser, 15, "L"), (&keep, 12, "S")] {
            let list: Vec<Value> = (0..n)
                .map(|i| json!({"kind": "post", "title": format!("{tag}{i}")}))
                .collect();
            fx.partners
                .update_partner(&cx, &c.key, p.id, cmd(json!({"deliverables": list})), None)
                .await
                .unwrap();
        }
        fx.people.merge("P-1", "P-2");
        merged(&fx, (1, l), (2, w)).await;
        let d = fx.partners.partner(&cx, &c.key, keep.id).await.unwrap();
        assert_eq!(d.partner.deliverables.len(), 20);
        assert_eq!(d.partner.deliverables[12].title, "L0");
        assert_eq!(d.partner.deliverables[19].title, "L7");
    }

    #[tokio::test]
    async fn a_deleted_campaign_does_not_block_the_merge_of_live_ones() {
        let (fx, owner, c) = world().await;
        let (l, w) = (person_entity(&fx, 1).await, person_entity(&fx, 2).await);
        add(&fx, &owner, &c, "P-1", "Live Blog").await;
        let gone = fx.draft(&owner, "Deleted").await;
        add(&fx, &owner, &gone, "P-1", "Old Blog").await;
        sqlx::query("UPDATE campaigns.campaign SET deleted_at = now() WHERE number = $1")
            .bind(gone.key.trim_start_matches("MC-").parse::<i64>().unwrap())
            .execute(fx.test.admin())
            .await
            .unwrap();
        fx.people.merge("P-1", "P-2");
        merged(&fx, (1, l), (2, w)).await;
        assert_eq!(keys(&fx, &c).await, vec![Some("P-2".to_owned())]);
        // The deleted campaign's partner is left as it was.
        assert_eq!(keys(&fx, &gone).await, vec![Some("P-1".to_owned())]);
    }

    #[tokio::test]
    async fn chained_merges_follow_the_chain_and_a_replay_changes_nothing() {
        let (fx, owner, c) = world().await;
        let (a, b, d3) = (
            person_entity(&fx, 1).await,
            person_entity(&fx, 2).await,
            person_entity(&fx, 3).await,
        );
        let p = add(&fx, &owner, &c, "P-1", "Fictional Blog").await;
        fx.people.merge("P-1", "P-2");
        merged(&fx, (1, a), (2, b)).await;
        assert_eq!(keys(&fx, &c).await, vec![Some("P-2".to_owned())]);
        fx.people.merge("P-2", "P-3");
        merged(&fx, (2, b), (3, d3)).await;
        assert_eq!(keys(&fx, &c).await, vec![Some("P-3".to_owned())]);
        let version = fx
            .partners
            .partner(&fx.cx(owner.clone()), &c.key, p.id)
            .await
            .unwrap()
            .partner
            .version;
        // The same events again (a replay, with new event ids): nothing changes.
        merged(&fx, (1, a), (2, b)).await;
        merged(&fx, (2, b), (3, d3)).await;
        let after = fx
            .partners
            .partner(&fx.cx(owner), &c.key, p.id)
            .await
            .unwrap();
        assert_eq!(after.partner.version, version);
        assert_eq!(keys(&fx, &c).await, vec![Some("P-3".to_owned())]);
        assert_eq!(partner_events(&fx, "merged").await.len(), 2);
        // The same event delivered twice is applied once: the dedupe row holds.
        let n: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM campaigns.processed_event WHERE consumer = 'campaigns.partner_merge'",
        )
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
        assert_eq!(n, 4);
    }

    #[tokio::test]
    async fn a_merge_of_people_who_are_not_partners_does_nothing() {
        let (fx, owner, c) = world().await;
        let (a, b) = (person_entity(&fx, 1).await, person_entity(&fx, 2).await);
        let _ = add(&fx, &owner, &c, "P-3", "Fictional Blog").await;
        fx.people.merge("P-1", "P-2");
        merged(&fx, (1, a), (2, b)).await;
        assert_eq!(keys(&fx, &c).await, vec![Some("P-3".to_owned())]);
        assert!(partner_events(&fx, "merged").await.is_empty());
    }
}

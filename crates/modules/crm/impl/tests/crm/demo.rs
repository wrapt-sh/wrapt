//! The demo dataset in CRM (OS6f, ADR-0120 section 7): apply, tags, removal and what a person
//! changed. Fictional data only.
use crate::support::{Fx, admin, cmd, member};
use serde_json::json;
use wrapt_crm_api::{CompanyPatch, CrmError};

/// Three companies, their three deals and four contacts.
const COMPANIES: i64 = 3;
const DEALS: i64 = 3;
const PEOPLE: i64 = 4;
const COUNT: u32 = 10;

async fn tags(f: &Fx) -> i64 {
    f.scalar("SELECT count(*) FROM crm.demo_record").await
}

async fn live(f: &Fx, table: &'static str) -> i64 {
    match table {
        "company" => {
            f.scalar("SELECT count(*) FROM crm.company WHERE deleted_at IS NULL")
                .await
        }
        "deal" => {
            f.scalar("SELECT count(*) FROM crm.deal WHERE deleted_at IS NULL")
                .await
        }
        _ => {
            f.scalar("SELECT count(*) FROM crm.person WHERE deleted_at IS NULL")
                .await
        }
    }
}

async fn key_of(f: &Fx, slug: &str) -> String {
    sqlx::query_scalar("SELECT entity_key FROM crm.demo_record WHERE slug = $1")
        .bind(slug)
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

async fn first_slug(f: &Fx, kind: &str) -> String {
    sqlx::query_scalar(
        "SELECT slug FROM crm.demo_record WHERE kind = $1 ORDER BY created_at LIMIT 1",
    )
    .bind(kind)
    .fetch_one(f.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn apply_creates_the_documented_records_all_tagged_in_the_first_project() {
    let f = Fx::new().await;
    let cx = f.cx(admin(1));
    let created = wrapt_crm::apply_demo(&f.deps, &cx).await.unwrap();
    assert_eq!(created, COUNT);
    assert_eq!(tags(&f).await, i64::from(COUNT));
    assert_eq!(live(&f, "company").await, COMPANIES);
    assert_eq!(live(&f, "deal").await, DEALS);
    assert_eq!(live(&f, "person").await, PEOPLE);
    let outside: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM crm.company WHERE project_id IS DISTINCT FROM $1) \
         + (SELECT count(*) FROM crm.deal d JOIN crm.company c ON c.id = d.company_id \
            WHERE c.project_id IS DISTINCT FROM $1) \
         + (SELECT count(*) FROM crm.person WHERE project_id IS DISTINCT FROM $1)",
    )
    .bind(wrapt_projects_api::DEFAULT_PROJECT_ID)
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert_eq!(outside, 0);
    // The deals sit in more than one stage; no person has an email; no company a domain.
    let stages: i64 = f
        .scalar("SELECT count(DISTINCT stage_id) FROM crm.deal")
        .await;
    assert!(stages >= 3, "deals across stages");
    assert_eq!(f.count("person_email").await, 0);
    assert_eq!(f.count("company_domain").await, 0);
    // Each tag holds the version the seeder left.
    let stale: i64 = f
        .scalar(
            "SELECT count(*) FROM crm.demo_record d WHERE d.version IS DISTINCT FROM CASE d.kind \
             WHEN 'company' THEN (SELECT version FROM crm.company WHERE 'C-' || number = d.entity_key) \
             WHEN 'deal' THEN (SELECT version FROM crm.deal WHERE 'D-' || number = d.entity_key) \
             ELSE (SELECT version FROM crm.person WHERE 'P-' || number = d.entity_key) END",
        )
        .await;
    assert_eq!(stale, 0);
    assert_eq!(
        wrapt_crm::demo_status(&f.deps).await.unwrap(),
        u64::from(COUNT)
    );
}

#[tokio::test]
async fn a_second_apply_creates_nothing() {
    let f = Fx::new().await;
    let cx = f.cx(admin(1));
    wrapt_crm::apply_demo(&f.deps, &cx).await.unwrap();
    assert_eq!(wrapt_crm::apply_demo(&f.deps, &cx).await.unwrap(), 0);
    assert_eq!(tags(&f).await, i64::from(COUNT));
    assert_eq!(live(&f, "company").await, COMPANIES);
    assert_eq!(live(&f, "person").await, PEOPLE);
}

#[tokio::test]
async fn two_concurrent_applies_create_each_slug_once() {
    let f = Fx::new().await;
    let (a, b) = (f.cx(admin(1)), f.cx(admin(1)));
    let (x, y) = tokio::join!(
        wrapt_crm::apply_demo(&f.deps, &a),
        wrapt_crm::apply_demo(&f.deps, &b)
    );
    assert_eq!(x.unwrap() + y.unwrap(), COUNT);
    assert_eq!(tags(&f).await, i64::from(COUNT));
    assert_eq!(live(&f, "company").await, COMPANIES);
    assert_eq!(live(&f, "deal").await, DEALS);
}

#[tokio::test]
async fn remove_leaves_no_active_demo_record_and_no_tag() {
    let f = Fx::new().await;
    let cx = f.cx(admin(1));
    wrapt_crm::apply_demo(&f.deps, &cx).await.unwrap();
    let out = wrapt_crm::remove_demo(&f.deps, &cx).await.unwrap();
    assert_eq!((out.removed, out.kept), (COUNT, 0));
    assert_eq!(tags(&f).await, 0);
    assert_eq!(live(&f, "company").await, 0);
    assert_eq!(live(&f, "deal").await, 0);
    assert_eq!(live(&f, "person").await, 0);
    assert_eq!(f.count("affiliation").await, 0);
    // A re-apply after removal creates fresh records.
    assert_eq!(wrapt_crm::apply_demo(&f.deps, &cx).await.unwrap(), COUNT);
    assert_eq!(live(&f, "company").await, COMPANIES);
    assert_eq!(live(&f, "person").await, PEOPLE);
}

#[tokio::test]
async fn an_edited_company_is_kept_whole_with_its_deals_and_contacts() {
    let f = Fx::new().await;
    let cx = f.cx(admin(1));
    wrapt_crm::apply_demo(&f.deps, &cx).await.unwrap();
    let slug = first_slug(&f, "company").await;
    let key = key_of(&f, &slug).await;
    f.service
        .update_company(
            &cx,
            &key,
            CompanyPatch {
                source: Some(Some("Added by hand".into())),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    let out = wrapt_crm::remove_demo(&f.deps, &cx).await.unwrap();
    assert!(out.kept >= 2, "the company and its deal are reported kept");
    assert_eq!(tags(&f).await, 0);
    assert_eq!(live(&f, "company").await, 1);
    assert_eq!(live(&f, "deal").await, 1);
    assert!(live(&f, "person").await >= 1, "its contacts stay too");
    assert!(f.service.company(&cx, &key).await.is_ok());
}

#[tokio::test]
async fn a_company_with_an_edited_demo_deal_is_kept_whole() {
    let f = Fx::new().await;
    let cx = f.cx(admin(1));
    wrapt_crm::apply_demo(&f.deps, &cx).await.unwrap();
    let slug = first_slug(&f, "deal").await;
    let deal = key_of(&f, &slug).await;
    f.service
        .update_deal(&cx, &deal, cmd(json!({"source": "Edited by hand"})), None)
        .await
        .unwrap();
    let out = wrapt_crm::remove_demo(&f.deps, &cx).await.unwrap();
    assert!(out.kept >= 2);
    assert_eq!(tags(&f).await, 0);
    assert_eq!(live(&f, "company").await, 1);
    assert_eq!(live(&f, "deal").await, 1);
    assert!(f.service.deal(&cx, &deal).await.is_ok());
}

#[tokio::test]
async fn a_company_with_a_person_made_deal_is_kept_whole() {
    let f = Fx::new().await;
    let cx = f.cx(admin(1));
    wrapt_crm::apply_demo(&f.deps, &cx).await.unwrap();
    // A company holds one open deal, so a deal a person made is a live deal without a tag: drop
    // the demo deal's tag to stand for it.
    let slug = first_slug(&f, "deal").await;
    let deal = key_of(&f, &slug).await;
    sqlx::query("DELETE FROM crm.demo_record WHERE slug = $1")
        .bind(&slug)
        .execute(f.test.admin())
        .await
        .unwrap();
    let out = wrapt_crm::remove_demo(&f.deps, &cx).await.unwrap();
    assert!(out.kept >= 1);
    assert_eq!(tags(&f).await, 0);
    assert_eq!(live(&f, "company").await, 1);
    assert_eq!(live(&f, "deal").await, 1);
    assert!(f.service.deal(&cx, &deal).await.is_ok());
}

#[tokio::test]
async fn a_company_and_a_person_made_by_a_person_are_untouched() {
    let f = Fx::new().await;
    let cx = f.cx(admin(1));
    let mine = f
        .service
        .create_company(
            &f.cx(member(2)),
            cmd(json!({"name": "A company of my own", "deal": {"stage": "inbound"}})),
        )
        .await
        .unwrap();
    wrapt_crm::apply_demo(&f.deps, &cx).await.unwrap();
    wrapt_crm::remove_demo(&f.deps, &cx).await.unwrap();
    let after = f.service.company(&cx, &mine.key).await.unwrap();
    assert_eq!(after.version, mine.version);
    assert_eq!(live(&f, "company").await, 1);
    assert_eq!(live(&f, "deal").await, 1);
}

#[tokio::test]
async fn a_fenced_module_answers_disabled() {
    let f = Fx::new().await;
    let cx = f.cx(admin(1));
    sqlx::query("UPDATE crm.purge_fence SET purging_since = now()")
        .execute(f.test.admin())
        .await
        .unwrap();
    assert_eq!(
        wrapt_crm::apply_demo(&f.deps, &cx).await,
        Err(CrmError::Disabled)
    );
    assert_eq!(
        wrapt_crm::remove_demo(&f.deps, &cx).await.map(|_| ()),
        Err(CrmError::Disabled)
    );
    assert_eq!(
        wrapt_crm::demo_status(&f.deps).await,
        Err(CrmError::Disabled)
    );
    assert_eq!(tags(&f).await, 0);
}

/// A person edits the first company (SQL stands in for a service update) while apply is still
/// adding contacts.
#[tokio::test]
async fn an_edit_made_while_apply_is_still_creating_is_not_adopted_by_its_tag() {
    let f = Fx::new().await;
    let cx = f.cx(admin(1));
    sqlx::raw_sql(
        "CREATE FUNCTION crm.test_person_edit() RETURNS trigger LANGUAGE plpgsql AS $$ \
         BEGIN \
           UPDATE crm.company SET version = version + 1 \
            WHERE 'C-' || number = (SELECT entity_key FROM crm.demo_record \
                                    WHERE kind = 'company' ORDER BY created_at LIMIT 1); \
           RETURN NEW; \
         END $$; \
         CREATE TRIGGER test_person_edit AFTER INSERT ON crm.demo_record \
           FOR EACH ROW WHEN (NEW.kind = 'person') EXECUTE FUNCTION crm.test_person_edit()",
    )
    .execute(f.test.admin())
    .await
    .unwrap();
    wrapt_crm::apply_demo(&f.deps, &cx).await.unwrap();
    let slug = first_slug(&f, "company").await;
    let key = key_of(&f, &slug).await;
    let out = wrapt_crm::remove_demo(&f.deps, &cx).await.unwrap();
    assert!(
        out.kept >= 1,
        "the edited company is reported kept: {out:?}"
    );
    assert!(
        f.service.company(&cx, &key).await.is_ok(),
        "the edit is not deleted"
    );
    assert_eq!(tags(&f).await, 0);
}

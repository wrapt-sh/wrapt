//! The CRM writes the Directory's copy of its base rows in the same transaction (DR3, ADR-0126
//! section 4): after every write path, through the CRM service API, the Directory's rows equal
//! the CRM's (same id, number, values, status mapping, project, identifiers asserted by `crm`,
//! relations), and a rolled-back CRM transaction leaves no Directory row. One comparison helper
//! serves every case. Fictional data only.

use serde_json::json;
use sqlx::AssertSqlSafe;
use uuid::Uuid;
use wrapt_crm_api::{CompanyFact, FeedOutcome};
use wrapt_privacy_api::LegalHolds;

use crate::signals_rules::{account, apply, id};
use crate::support::{Fx, admin, cmd, member, pii_admin, pii_member};

/// Rows of `crm` side that the `directory` side lacks, and the other way round. A pair of
/// queries with the same column list.
async fn differences(fx: &Fx, what: &str, crm: &str, directory: &str) {
    for (label, sql) in [
        ("only in the CRM", format!("({crm}) EXCEPT ({directory})")),
        (
            "only in the Directory",
            format!("({directory}) EXCEPT ({crm})"),
        ),
    ] {
        let count = sqlx::query(AssertSqlSafe(sql))
            .fetch_all(fx.test.admin())
            .await
            .unwrap()
            .len();
        assert_eq!(count, 0, "{what}: {count} rows {label}");
    }
}

/// The one comparison: every base table of the CRM against its Directory copy.
pub(crate) async fn assert_mirrors(fx: &Fx, step: &str) {
    let standard = "id, number, project_id, version, visibility, acl_principals, data_class, \
         created_at, updated_at, created_by, updated_by, created_via, updated_via, archived_at, \
         deleted_at";
    differences(
        fx,
        &format!("{step}: people"),
        &format!(
            "SELECT {standard}, full_name AS name, merged_into_id AS merged, \
             CASE WHEN status = 'active' AND deleted_at IS NOT NULL THEN 'trashed' ELSE status END AS state \
             FROM crm.person"
        ),
        &format!(
            "SELECT {standard}, display_name, merged_into, status FROM directory.person"
        ),
    )
    .await;
    differences(
        fx,
        &format!("{step}: companies"),
        &format!(
            "SELECT {standard}, name, website, merged_into_id AS merged, \
             CASE WHEN status IN ('active', 'hidden') AND deleted_at IS NOT NULL THEN 'trashed' ELSE status END AS state \
             FROM crm.company"
        ),
        &format!(
            "SELECT {standard}, name, website, merged_into, status FROM directory.organization"
        ),
    )
    .await;
    differences(
        fx,
        &format!("{step}: emails"),
        "SELECT project_id, email, match_key, person_id, is_primary FROM crm.person_email",
        "SELECT project_id, value_norm, match_key, entity_id, is_primary \
         FROM directory.identifier WHERE kind = 'email' AND valid_to IS NULL",
    )
    .await;
    differences(
        fx,
        &format!("{step}: domains"),
        "SELECT project_id, domain, NULL::text, company_id, is_primary FROM crm.company_domain",
        "SELECT project_id, value_norm, match_key, entity_id, is_primary \
         FROM directory.identifier WHERE kind = 'domain' AND valid_to IS NULL",
    )
    .await;
    differences(
        fx,
        &format!("{step}: assertions"),
        // Every current identifier is supported by exactly the CRM's assertion.
        "SELECT i.id, 'crm' FROM directory.identifier i WHERE i.valid_to IS NULL",
        "SELECT i.id, a.source_plugin FROM directory.identifier i \
         JOIN directory.identifier_assertion a ON a.identifier_id = i.id AND a.valid_to IS NULL \
         WHERE i.valid_to IS NULL",
    )
    .await;
    differences(
        fx,
        &format!("{step}: works_at"),
        "SELECT pe.project_id, a.person_id, a.company_id FROM crm.affiliation a \
         JOIN crm.person pe ON pe.id = a.person_id WHERE a.is_current",
        "SELECT project_id, from_id, to_id FROM directory.relation \
         WHERE kind = 'works_at' AND valid_to IS NULL",
    )
    .await;
    differences(
        fx,
        &format!("{step}: relation assertions"),
        "SELECT r.id, 'crm' FROM directory.relation r WHERE r.valid_to IS NULL",
        "SELECT r.id, a.source_plugin FROM directory.relation r \
         JOIN directory.relation_assertion a ON a.relation_id = r.id AND a.valid_to IS NULL \
         WHERE r.valid_to IS NULL",
    )
    .await;
    differences(
        fx,
        &format!("{step}: accounts"),
        // A link may name an account the CRM has heard nothing of: the Directory still has the
        // account the relation points at, with no name.
        "SELECT namespace, namespace || ':' || account_id, name FROM crm.product_account \
         UNION SELECT ca.namespace, ca.namespace || ':' || ca.account_id, NULL FROM crm.company_account ca \
         WHERE NOT EXISTS (SELECT 1 FROM crm.product_account pa \
           WHERE pa.namespace = ca.namespace AND pa.account_id = ca.account_id)",
        "SELECT namespace, external_key, name FROM directory.account",
    )
    .await;
    differences(
        fx,
        &format!("{step}: billed_as"),
        "SELECT c.project_id, ca.company_id, ca.namespace || ':' || ca.account_id \
         FROM crm.company_account ca JOIN crm.company c ON c.id = ca.company_id \
         WHERE ca.status = 'linked'",
        "SELECT r.project_id, r.from_id, a.external_key FROM directory.relation r \
         JOIN directory.account a ON a.id = r.to_id \
         WHERE r.kind = 'billed_as' AND r.valid_to IS NULL",
    )
    .await;
}

/// The merge records, which the plain comparison leaves out (a person's go with an erasure).
pub(crate) async fn assert_merges_mirror(fx: &Fx, step: &str) {
    differences(
        fx,
        &format!("{step}: merge records"),
        "SELECT id, CASE entity WHEN 'company' THEN 'organization' ELSE entity END, from_id, into_id \
         FROM crm.merge_record",
        "SELECT id, entity, from_id, into_id FROM directory.merge_record",
    )
    .await;
}

async fn count_of(fx: &Fx, table: &str) -> i64 {
    sqlx::query_scalar(AssertSqlSafe(format!("SELECT count(*) FROM {table}")))
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

async fn number_of(fx: &Fx, table: &'static str, key_number: i64) -> Uuid {
    sqlx::query_scalar(AssertSqlSafe(format!(
        "SELECT id FROM crm.{table} WHERE number = $1"
    )))
    .bind(key_number)
    .fetch_one(fx.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn company_writes_mirror_into_the_directory() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    assert_mirrors(&fx, "empty").await;

    fx.service
        .create_company(
            &cx,
            cmd(
                json!({"name": "Kestrel Robotics", "website": "kestrel-robotics.example",
                "domains": ["kestrel.example"], "deal": {}}),
            ),
        )
        .await
        .unwrap();
    assert_mirrors(&fx, "create company").await;
    let in_directory: i64 = sqlx::query_scalar("SELECT count(*) FROM directory.organization")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(in_directory, 1);

    fx.service
        .update_company(
            &cx,
            "C-1",
            cmd(json!({"name": "Kestrel Robotics Inc", "website": "https://kestrel-robotics.example/about"})),
            None,
        )
        .await
        .unwrap();
    assert_mirrors(&fx, "rename and website").await;
    fx.service
        .update_company(&cx, "C-1", cmd(json!({"status": "hidden"})), None)
        .await
        .unwrap();
    assert_mirrors(&fx, "hide").await;
    fx.service
        .update_company(&cx, "C-1", cmd(json!({"status": "active"})), None)
        .await
        .unwrap();

    fx.service
        .add_domain(
            &cx,
            "C-1",
            cmd(json!({"domain": "kestrel-labs.example"})),
            None,
        )
        .await
        .unwrap();
    assert_mirrors(&fx, "add domain").await;
    fx.service
        .add_domain(
            &cx,
            "C-1",
            cmd(json!({"domain": "kestrel-labs.example", "primary": true})),
            None,
        )
        .await
        .unwrap();
    assert_mirrors(&fx, "make a domain primary").await;
    fx.service
        .remove_domain(&cx, "C-1", "kestrel.example", None)
        .await
        .unwrap();
    assert_mirrors(&fx, "remove domain").await;

    fx.service.delete_company(&cx, "C-1", None).await.unwrap();
    assert_mirrors(&fx, "trash company").await;
    let state: String = sqlx::query_scalar("SELECT status FROM directory.organization")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(state, "trashed");
    fx.service.restore_company(&cx, "C-1").await.unwrap();
    assert_mirrors(&fx, "restore company").await;
}

#[tokio::test]
async fn people_and_contact_writes_mirror_into_the_directory() {
    let fx = Fx::new().await;
    let cx = fx.cx(pii_member(1));
    for name in ["Kestrel Robotics", "Northwind Logistics"] {
        fx.service
            .create_company(&cx, cmd(json!({"name": name})))
            .await
            .unwrap();
    }
    assert_mirrors(&fx, "companies").await;

    // Addresses that differ only by a plus tag, and Gmail dots: the CRM keeps them apart (its
    // uniqueness is the stored address), so the Directory must too.
    fx.service
        .create_person(
            &cx,
            cmd(json!({"full_name": "Jonas Example", "emails": [
                {"email": "jonas@gmail.com", "primary": true},
                {"email": "Jonas+Demo@Gmail.com"}]})),
        )
        .await
        .unwrap();
    assert_mirrors(&fx, "create person").await;
    fx.service
        .create_person(
            &cx,
            cmd(
                json!({"full_name": "Another Jonas", "emails": [{"email": "j.o.n.a.s@gmail.com"}]}),
            ),
        )
        .await
        .unwrap();
    assert_mirrors(&fx, "dotted address").await;
    let kept: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM directory.identifier WHERE kind = 'email' AND valid_to IS NULL",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(kept, 3, "no conflict the CRM does not have");
    let conflicts: i64 = sqlx::query_scalar("SELECT count(*) FROM directory.decision")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(conflicts, 0);

    fx.service
        .ensure_person(
            &cx,
            cmd(json!({"full_name": "Mira Example", "email": "mira@northwind.example"})),
        )
        .await
        .unwrap();
    assert_mirrors(&fx, "ensure person").await;
    fx.service
        .ensure_person(
            &cx,
            cmd(json!({"full_name": "Mira Example", "email": "mira@northwind.example"})),
        )
        .await
        .unwrap();
    assert_mirrors(&fx, "ensure again").await;

    fx.service
        .update_person(
            &cx,
            "P-1",
            cmd(json!({"full_name": "Jonas B. Example",
                "emails": [{"email": "jonas.b@gmail.com", "primary": true}]})),
            None,
        )
        .await
        .unwrap();
    assert_mirrors(&fx, "update person").await;

    fx.service
        .add_contact(
            &cx,
            "C-1",
            cmd(json!({"person": "P-1", "title": "CTO", "is_primary_contact": true})),
        )
        .await
        .unwrap();
    assert_mirrors(&fx, "add existing contact").await;
    fx.service
        .add_contact(
            &cx,
            "C-1",
            cmd(json!({"person": {"full_name": "New Contact", "emails": [{"email": "new@kestrel.example"}]}})),
        )
        .await
        .unwrap();
    assert_mirrors(&fx, "add new contact").await;
    fx.service
        .update_contact(&cx, "C-1", "P-1", cmd(json!({"title": "Founder"})))
        .await
        .unwrap();
    assert_mirrors(&fx, "update contact").await;
    fx.service
        .update_contact(&cx, "C-1", "P-1", cmd(json!({"is_current": false})))
        .await
        .unwrap();
    assert_mirrors(&fx, "end affiliation").await;
    let ended: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM directory.relation WHERE kind = 'works_at' AND valid_to IS NOT NULL",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(ended, 1, "the closed affiliation keeps its history");
    fx.service
        .update_contact(&cx, "C-1", "P-1", cmd(json!({"is_current": true})))
        .await
        .unwrap();
    assert_mirrors(&fx, "start again").await;
    fx.service.remove_contact(&cx, "C-1", "P-1").await.unwrap();
    assert_mirrors(&fx, "remove contact").await;

    // A person found by a meeting address gains an affiliation (matching).
    fx.service
        .add_contact(&cx, "C-2", cmd(json!({"person": "P-3"})))
        .await
        .unwrap();
    assert_mirrors(&fx, "contact of the second company").await;
}

pub(crate) fn product_account_fact(n: u32, admin_domain: Option<&str>) -> CompanyFact {
    let admins: Vec<serde_json::Value> = admin_domain
        .map(|d| vec![json!({"domain": d, "admins": 2})])
        .unwrap_or_default();
    cmd(json!({
        "kind": "product_account", "fact_id": id(), "account": account(n), "name": "Kestrel QA",
        "created": true, "admin_domains": admins, "members": 5,
        "occurred_at": "2026-10-28T09:00:00Z",
    }))
}

#[tokio::test]
async fn product_account_writes_mirror_into_the_directory() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    for (name, site) in [
        ("Kestrel Robotics", "kestrel-robotics.example"),
        ("Orbit Labs", "orbit.example"),
    ] {
        fx.service
            .create_company(&cx, cmd(json!({"name": name, "website": site})))
            .await
            .unwrap();
    }
    fx.clock.set("2026-10-28T12:00:00Z".parse().unwrap());

    // An account nobody links: the account row only.
    assert_eq!(
        apply(&fx, product_account_fact(1, None)).await,
        FeedOutcome::Applied
    );
    assert_mirrors(&fx, "unlinked account").await;
    // An account that links itself by its admin domains.
    assert_eq!(
        apply(
            &fx,
            product_account_fact(2, Some("kestrel-robotics.example"))
        )
        .await,
        FeedOutcome::Applied
    );
    assert_mirrors(&fx, "auto link").await;
    // A health fact that creates a row for an unseen account.
    let health = crate::signals_rules::health(&account(3), "healthy", "2026-10-28T10:00:00Z");
    apply(&fx, health).await;
    assert_mirrors(&fx, "health fact").await;

    // By hand: link, move to the other company, unlink.
    fx.service
        .link_account(&cx, "C-1", cmd(json!({"account_ref": "quince:ws-1"})))
        .await
        .unwrap();
    assert_mirrors(&fx, "manual link").await;
    fx.service
        .link_account(&cx, "C-2", cmd(json!({"account_ref": "quince:ws-1"})))
        .await
        .unwrap();
    assert_mirrors(&fx, "move the link").await;
    fx.service
        .unlink_account(&cx, "C-2", "quince:ws-1")
        .await
        .unwrap();
    assert_mirrors(&fx, "unlink").await;
    let closed: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM directory.relation WHERE kind = 'billed_as' AND valid_to IS NOT NULL",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert!(closed >= 1, "the closed links keep their history");
}

#[tokio::test]
async fn merges_mirror_into_the_directory() {
    let fx = Fx::new().await;
    let cx = fx.cx(pii_admin(1));
    for (name, site) in [
        ("Kestrel Robotics", "kestrel-robotics.example"),
        ("Kestrel Duplicate", "kestrel-dup.example"),
        ("Orbit Labs", "orbit.example"),
    ] {
        fx.service
            .create_company(&cx, cmd(json!({"name": name, "website": site})))
            .await
            .unwrap();
    }
    fx.clock.set("2026-10-28T12:00:00Z".parse().unwrap());
    for (name, email, company) in [
        ("Ada Example", "ada@kestrel-robotics.example", "C-1"),
        ("Ada E. Example", "ada@kestrel-dup.example", "C-2"),
        ("Orbit Person", "op@orbit.example", "C-3"),
    ] {
        fx.service
            .add_contact(
                &cx,
                company,
                cmd(
                    json!({"person": {"full_name": name, "emails": [{"email": email}]},
                    "is_primary_contact": true}),
                ),
            )
            .await
            .unwrap();
    }
    apply(&fx, product_account_fact(7, Some("kestrel-dup.example"))).await;
    assert_mirrors(&fx, "before merges").await;

    // A person merge: the loser's address moves to the survivor.
    fx.service
        .merge_person(&cx, "P-2", cmd(json!({"into": "P-1"})), None)
        .await
        .unwrap();
    assert_mirrors(&fx, "merge person").await;
    assert_merges_mirror(&fx, "merge person").await;
    // A company merge: domains, contacts and the account link move to the survivor.
    fx.service
        .merge_company(&cx, "C-2", cmd(json!({"into": "C-1"})), None)
        .await
        .unwrap();
    assert_mirrors(&fx, "merge company").await;
    assert_merges_mirror(&fx, "merge company").await;
    // A second merge into the same survivor repoints the earlier tombstones.
    fx.service
        .merge_company(&cx, "C-1", cmd(json!({"into": "C-3"})), None)
        .await
        .unwrap();
    assert_mirrors(&fx, "merge again").await;
    assert_merges_mirror(&fx, "merge again").await;
    let merged: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM directory.organization WHERE status = 'merged' AND merged_into IS NOT NULL",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(merged, 2);
}

#[tokio::test]
async fn erasure_and_purges_mirror_into_the_directory() {
    let fx = Fx::new().await;
    let cx = fx.cx(pii_admin(1));
    fx.service
        .create_company(
            &cx,
            cmd(json!({"name": "Kestrel Robotics", "website": "kestrel-robotics.example"})),
        )
        .await
        .unwrap();
    for (name, email) in [
        ("Ada Example", "ada@kestrel-robotics.example"),
        ("Bo Example", "bo@kestrel-robotics.example"),
        ("Cy Example", "cy@kestrel-robotics.example"),
    ] {
        fx.service
            .add_contact(
                &cx,
                "C-1",
                cmd(json!({"person": {"full_name": name, "emails": [{"email": email}]}})),
            )
            .await
            .unwrap();
    }
    assert_mirrors(&fx, "people").await;

    // Erasure: the person stays as a marker with no values.
    wrapt_crm::privacy(fx.deps.clone())
        .erase(
            &fx.system_cx(),
            &wrapt_crm_api::SubjectIdentifiers {
                emails: Vec::new(),
                person_refs: vec!["P-1".to_owned()],
            },
            wrapt_crm_api::EraseMode::Delete,
        )
        .await
        .unwrap();
    assert_mirrors(&fx, "erase person").await;
    let (state, name): (String, Option<String>) =
        sqlx::query_as("SELECT status, display_name FROM directory.person WHERE number = 1")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!((state.as_str(), name), ("erased", None));

    // The person trash: a trashed person past the horizon is deleted with what hangs off them.
    let bo = number_of(&fx, "person", 2).await;
    sqlx::query(
        "UPDATE crm.person SET deleted_at = $2::timestamptz - interval '40 days' WHERE id = $1",
    )
    .bind(bo)
    .bind(fx.system_cx().now())
    .execute(fx.test.admin())
    .await
    .unwrap();
    purge_person_trash(&fx).await;
    assert_mirrors(&fx, "purge person").await;
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM directory.person WHERE id = $1")
        .bind(bo)
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(left, 0);

    // The company trash.
    fx.service.delete_company(&cx, "C-1", None).await.unwrap();
    assert_mirrors(&fx, "trash company").await;
    sqlx::query("UPDATE crm.company SET deleted_at = $1::timestamptz - interval '40 days'")
        .bind(fx.system_cx().now())
        .execute(fx.test.admin())
        .await
        .unwrap();
    fx.sweep_trash(LegalHolds::default()).await;
    let companies: i64 = count_of(&fx, "crm.company").await;
    assert_eq!(companies, 0, "the company was purged");
    assert_mirrors(&fx, "purge company").await;
}

async fn purge_person_trash(fx: &Fx) {
    use wrapt_privacy_api::{Cutoffs, PrivacyCtx, PrivacyHandler};
    let handler = wrapt_crm::CrmPrivacyHandler::new(wrapt_crm::privacy(fx.deps.clone()));
    let now = fx.system_cx().now();
    let cut = now.as_jiff() - jiff::SignedDuration::from_hours(24 * 30);
    let mut before = std::collections::BTreeMap::new();
    before.insert(
        "crm.person_trash".to_owned(),
        wrapt_core::Timestamp::from_jiff(cut),
    );
    let holds = LegalHolds::default();
    let pcx = PrivacyCtx::system("crm", fx.clock.clone(), holds.clone(), None);
    handler
        .expire(&pcx, &Cutoffs { now, before, holds })
        .await
        .unwrap();
}

#[tokio::test]
async fn the_demo_dataset_mirrors_into_the_directory() {
    let fx = Fx::new().await;
    let cx = fx.cx(admin(1));
    wrapt_crm::apply_demo(&fx.deps, &cx).await.unwrap();
    assert_mirrors(&fx, "apply the demo").await;
    wrapt_crm::remove_demo(&fx.deps, &cx).await.unwrap();
    assert_mirrors(&fx, "remove the demo").await;
}

#[tokio::test]
async fn a_rolled_back_crm_transaction_leaves_no_directory_row() {
    let fx = Fx::new().await;
    let cx = fx.cx(pii_member(1));
    // The commit fails after every write of the transaction ran, the mirror's included.
    sqlx::raw_sql(
        "CREATE FUNCTION public.dir_fail() RETURNS trigger LANGUAGE plpgsql AS \
         $$ BEGIN RAISE EXCEPTION 'forced rollback at commit'; END $$; \
         CREATE CONSTRAINT TRIGGER dir_fail AFTER INSERT ON crm.person_email \
         DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION public.dir_fail()",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
    let failed = fx
        .service
        .create_person(
            &cx,
            cmd(
                json!({"full_name": "Mara Example", "emails": [{"email": "mara@kestrel.example"}]}),
            ),
        )
        .await;
    assert!(failed.is_err());
    for table in [
        "crm.person",
        "directory.person",
        "directory.identifier",
        "directory.identifier_assertion",
    ] {
        assert_eq!(count_of(&fx, table).await, 0, "{table}");
    }
    assert_mirrors(&fx, "after the rollback").await;
}

/// A deadlock in the Directory's mirror (forced once) aborts the CRM transaction; the whole write
/// runs again and succeeds on the caller's first call (DR5c part 1).
#[tokio::test]
async fn a_deadlock_in_the_directory_mirror_reruns_the_crm_write() {
    let fx = Fx::new().await;
    let cx = fx.cx(pii_member(1));
    wrapt_testkit::faults::raise_once(fx.test.admin(), "directory.person", "40P01")
        .await
        .unwrap();
    fx.service
        .create_person(
            &cx,
            cmd(json!({"full_name": "Jonas Example", "emails": [{"email": "jonas@contacts.example"}]})),
        )
        .await
        .unwrap();
    assert_mirrors(&fx, "rerun after a deadlock").await;
    assert_eq!(count_of(&fx, "crm.person").await, 1);
    assert_eq!(count_of(&fx, "directory.person").await, 1);
}

/// The same for the account mirror of a manual link: the link is written once and is `manual`.
#[tokio::test]
async fn a_deadlock_in_the_account_mirror_reruns_the_manual_link() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    fx.service
        .create_company(&cx, cmd(json!({"name": "Kestrel Robotics"})))
        .await
        .unwrap();
    fx.clock.set("2026-10-28T12:00:00Z".parse().unwrap());
    apply(&fx, product_account_fact(1, None)).await;
    wrapt_testkit::faults::raise_once(fx.test.admin(), "directory.account", "40P01")
        .await
        .unwrap();
    fx.service
        .link_account(&cx, "C-1", cmd(json!({"account_ref": "quince:ws-1"})))
        .await
        .unwrap();
    assert_mirrors(&fx, "manual link after a deadlock").await;
    let source: String = sqlx::query_scalar("SELECT link_source FROM crm.company_account")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(source, "manual");
}

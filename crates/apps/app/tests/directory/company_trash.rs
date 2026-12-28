//! A company the CRM deletes while another plugin still asserts it (ADR-0126 sections 10 and 11):
//! the CRM's part goes, the organization and its graph entity stay, a restore within the CRM's 30
//! days brings the CRM's part back, and the CRM's sweeper and a purge of either plugin leave the
//! same state. Needs `WRAPT_TEST_DATABASE_URL`.

use serde_json::json;
use uuid::Uuid;
use wrapt_directory::DriftMode;
use wrapt_directory_api::{DirectoryError, DirectoryReads, PurgeCounts};
use wrapt_plugins_api::{PluginState, PluginsService};
use wrapt_privacy_api::LegalHolds;

use crate::extensions_revenue::back_fill;
use crate::merge::{W, force_state};
use crate::merge_plugins::{key_of, linked_customer, revenue_world};
use crate::purge_trash::{crm_handler, sweep};

const STRIPE: &str = "revenue.stripe_customer";

/// What the Directory and the graph say about a company: its status, whether it carries a
/// deletion time, its sources and the state of its graph entity.
type Standing = (String, bool, Vec<String>, String);

async fn standing(w: &W, id: Uuid) -> Standing {
    sqlx::query_as(
        "SELECT o.status, o.deleted_at IS NOT NULL, o.sources, g.state \
         FROM directory.organization o JOIN graph.entity g ON g.id = o.id WHERE o.id = $1",
    )
    .bind(id)
    .fetch_one(w.t.test.admin())
    .await
    .unwrap()
}

fn stands(status: &str, sources: &[&str], graph: &str) -> Standing {
    (
        status.to_owned(),
        status == "trashed",
        sources.iter().map(|s| (*s).to_owned()).collect(),
        graph.to_owned(),
    )
}

/// What `plugin` says about the company now: identifiers as `kind=value`, relations as
/// `kind other-end`.
async fn asserted(w: &W, id: Uuid, plugin: &str) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT i.kind || '=' || i.value_norm FROM directory.identifier i \
           JOIN directory.identifier_assertion a ON a.identifier_id = i.id \
         WHERE i.entity_id = $1 AND i.valid_to IS NULL AND a.valid_to IS NULL \
           AND a.source_plugin = $2 \
         UNION ALL \
         SELECT r.kind || ' ' || CASE WHEN r.from_id = $1 THEN r.to_id ELSE r.from_id END \
         FROM directory.relation r JOIN directory.relation_assertion a ON a.relation_id = r.id \
         WHERE (r.from_id = $1 OR r.to_id = $1) AND r.valid_to IS NULL AND a.valid_to IS NULL \
           AND a.source_plugin = $2 ORDER BY 1",
    )
    .bind(id)
    .bind(plugin)
    .fetch_all(w.t.test.admin())
    .await
    .unwrap()
}

async fn delete(w: &W, id: Uuid) {
    w.crm
        .delete_company(&w.admin, &key_of(w, id).await, None)
        .await
        .unwrap();
}

async fn restore(w: &W, id: Uuid) {
    w.crm
        .restore_company(&w.admin, &key_of(w, id).await)
        .await
        .unwrap();
}

/// The CRM's sweeper after its 30 days. Returns how many records it deleted.
async fn sweep_crm(w: &W) -> u64 {
    sweep(
        w,
        &crm_handler(w),
        "crm",
        "crm.trash",
        LegalHolds::default(),
        1,
    )
    .await
    .entries
    .iter()
    .map(|e| e.deleted)
    .sum()
}

async fn purge(w: &W, plugin: &str) {
    if plugin == "revenue" {
        // The fixture's Stripe source never had a warehouse, so the purge needs no ClickHouse.
        sqlx::query("UPDATE revenue.source SET warehouse_id = 'purged:' || id")
            .execute(w.t.test.admin())
            .await
            .unwrap();
    }
    force_state(&w.t, plugin, PluginState::Maintenance).await;
    w.t.app
        .platform
        .plugins
        .purge(&w.admin, plugin, plugin)
        .await
        .unwrap();
}

async fn drift(w: &W) -> u64 {
    wrapt_app::modules::directory::drift_checker(&w.t.app.platform)
        .check(&w.cx, DriftMode::Full)
        .await
        .unwrap()
        .drift
}

async fn counts(w: &W, plugin: &str) -> PurgeCounts {
    wrapt_directory::DirectoryReader::new(w.t.test.db().clone())
        .purge_counts(&w.cx, plugin)
        .await
        .unwrap()
}

/// A company the CRM and Revenue know, with a contact and a product account, and one only the CRM
/// knows.
struct Both {
    w: W,
    both: Uuid,
    only: Uuid,
    contact: Uuid,
}

async fn both() -> Both {
    let (w, both, only) = revenue_world().await;
    linked_customer(&w, "cus_one", both).await;
    back_fill(&w).await;
    let (contact_key, contact) = w.person("Ada Contact", "ada@kestrel-ltd.example").await;
    let person = serde_json::from_value(json!({"person": contact_key})).unwrap();
    w.crm
        .add_contact(&w.admin, &key_of(&w, both).await, person)
        .await
        .unwrap();
    Both {
        w,
        both,
        only,
        contact,
    }
}

#[tokio::test]
async fn crm_delete_keeps_company_another_plugin_asserts() {
    let f = both().await;
    let (w, id) = (&f.w, f.both);
    assert_eq!(
        standing(w, id).await,
        stands("active", &["crm", "revenue"], "active")
    );
    let before = asserted(w, id, "crm").await;
    assert_eq!(
        before,
        [
            "domain=kestrel-ltd.example".to_owned(),
            format!("works_at {}", f.contact)
        ]
    );

    delete(w, id).await;

    assert_eq!(
        w.count(&format!(
            "SELECT count(*) FROM crm.company WHERE id = '{id}' AND deleted_at IS NOT NULL"
        ))
        .await,
        1,
        "the CRM's own row is in its trash as before"
    );
    assert_eq!(
        standing(w, id).await,
        stands("active", &["revenue"], "active")
    );
    assert!(asserted(w, id, "crm").await.is_empty());
    assert_eq!(
        asserted(w, id, "revenue").await,
        [format!("{STRIPE}=quince:cus_one")]
    );
    assert_eq!(drift(w).await, 0, "the CRM's trash and the Directory agree");

    // Whatever the CRM writes meanwhile about its contact does not bring the company back.
    let contact = key_of(w, f.contact).await;
    let title = serde_json::from_value(json!({"full_name": "Ada Contact-Example"})).unwrap();
    w.crm
        .update_person(&w.admin, &contact, title, None)
        .await
        .unwrap();
    assert_eq!(
        standing(w, id).await,
        stands("active", &["revenue"], "active")
    );
    assert_eq!(drift(w).await, 0);
}

#[tokio::test]
async fn a_restore_brings_the_crms_part_of_a_kept_company_back() {
    let f = both().await;
    let (w, id) = (&f.w, f.both);
    let before = asserted(w, id, "crm").await;
    delete(w, id).await;

    restore(w, id).await;

    assert_eq!(
        standing(w, id).await,
        stands("active", &["crm", "revenue"], "active")
    );
    assert_eq!(asserted(w, id, "crm").await, before);
    assert_eq!(drift(w).await, 0);
    let company = w.crm.company(&w.admin, &key_of(w, id).await).await.unwrap();
    assert_eq!(company.name, "Kestrel Robotics Ltd");

    // And again: the cycle has no memory.
    delete(w, id).await;
    assert_eq!(
        standing(w, id).await,
        stands("active", &["revenue"], "active")
    );
    restore(w, id).await;
    assert_eq!(asserted(w, id, "crm").await, before);
}

#[tokio::test]
async fn the_sweeper_leaves_a_kept_company_to_the_plugin_that_asserts_it() {
    let f = both().await;
    let (w, id) = (&f.w, f.both);
    delete(w, id).await;

    assert_eq!(sweep_crm(w).await, 1);

    assert_eq!(
        w.count(&format!(
            "SELECT count(*) FROM crm.company WHERE id = '{id}'"
        ))
        .await,
        0
    );
    assert_eq!(
        standing(w, id).await,
        stands("active", &["revenue"], "active")
    );
    // The last plugin that knows it takes it along.
    purge(w, "revenue").await;
    assert_eq!(
        w.count(&format!(
            "SELECT count(*) FROM directory.organization WHERE id = '{id}'"
        ))
        .await,
        0
    );
    assert_eq!(
        w.count(&format!(
            "SELECT count(*) FROM graph.entity WHERE id = '{id}' AND state = 'purged'"
        ))
        .await,
        1
    );
}

#[tokio::test]
async fn a_company_only_the_crm_knows_is_trashed_restored_and_swept_as_before() {
    let f = both().await;
    let (w, id) = (&f.w, f.only);
    let before = asserted(w, id, "crm").await;
    delete(w, id).await;
    assert_eq!(
        standing(w, id).await,
        stands("trashed", &["crm"], "deleted")
    );
    restore(w, id).await;
    assert_eq!(standing(w, id).await, stands("active", &["crm"], "active"));
    assert_eq!(asserted(w, id, "crm").await, before);
    assert_eq!(drift(w).await, 0);

    delete(w, id).await;
    assert_eq!(sweep_crm(w).await, 1);
    assert_eq!(
        w.count(&format!(
            "SELECT count(*) FROM directory.organization WHERE id = '{id}'"
        ))
        .await,
        0
    );
    assert_eq!(
        w.count(&format!(
            "SELECT count(*) FROM graph.entity WHERE id = '{id}' AND state = 'purged'"
        ))
        .await,
        1
    );
}

/// Revenue goes while the CRM still holds the company in its trash: the company is in the trash
/// then, as if only the CRM had ever known it, so it can be restored for the rest of the 30 days.
#[tokio::test]
async fn a_company_in_the_crm_trash_outlives_the_purge_of_the_plugin_that_kept_it() {
    let f = both().await;
    let (w, id) = (&f.w, f.both);
    delete(w, id).await;
    let preview = counts(w, "revenue").await;
    assert_eq!(preview.organizations_deleted, 0);
    assert_eq!(preview.organizations_kept, 1, "the CRM's trash holds it");
    assert_eq!(
        preview
            .kept_by
            .iter()
            .map(|k| (k.plugin.as_str(), k.organizations))
            .collect::<Vec<_>>(),
        [("crm", 1)]
    );

    purge(w, "revenue").await;

    assert_eq!(
        standing(w, id).await,
        stands("trashed", &["crm"], "deleted")
    );
    restore(w, id).await;
    assert_eq!(standing(w, id).await, stands("active", &["crm"], "active"));
    assert!(
        asserted(w, id, "crm")
            .await
            .contains(&"domain=kestrel-ltd.example".to_owned())
    );
    assert_eq!(drift(w).await, 0);
}

/// The CRM's purge agrees with its sweeper: what Revenue knows stays, whether the company was in
/// the CRM's trash or not, and nothing the CRM alone knew is left.
#[tokio::test]
async fn the_crm_purge_agrees_with_the_sweeper() {
    let f = both().await;
    let (w, id) = (&f.w, f.both);
    delete(w, id).await;
    delete(w, f.only).await;
    let preview = counts(w, "crm").await;
    assert_eq!(preview.organizations_deleted, 1, "only the CRM knows it");

    purge(w, "crm").await;

    assert_eq!(
        standing(w, id).await,
        stands("active", &["revenue"], "active")
    );
    assert_eq!(
        w.count("SELECT count(*) FROM directory.organization").await,
        1
    );
    purge(w, "revenue").await;
    assert_eq!(
        w.count("SELECT count(*) FROM directory.organization").await,
        0
    );
}

/// Before this rule a delete left such a company trashed in the Directory with both plugins as its
/// sources, and its graph entity deleted. The sweeper and the purge bring it back for the plugin
/// that still asserts it, and a restore works as well.
#[tokio::test]
async fn a_company_deleted_before_the_rule_comes_back_for_the_plugin_that_asserts_it() {
    for way in ["sweep", "purge", "restore"] {
        let f = both().await;
        let (w, id) = (&f.w, f.both);
        delete(w, id).await;
        for sql in [
            "UPDATE directory.organization o SET status = 'trashed', deleted_at = c.deleted_at, \
               sources = '{crm,revenue}', trashed_by = '{}' FROM crm.company c \
             WHERE c.id = o.id AND o.id = $1",
            "UPDATE graph.entity SET state = 'deleted' WHERE id = $1",
        ] {
            sqlx::query(sql)
                .bind(id)
                .execute(w.t.test.admin())
                .await
                .unwrap();
        }
        let expected = match way {
            "sweep" => {
                sweep_crm(w).await;
                stands("active", &["revenue"], "active")
            }
            "purge" => {
                purge(w, "crm").await;
                stands("active", &["revenue"], "active")
            }
            _ => {
                restore(w, id).await;
                stands("active", &["crm", "revenue"], "active")
            }
        };
        assert_eq!(standing(w, id).await, expected, "{way}");
    }
}

/// A company in the CRM's trash cannot be merged or merged into, kept or not: the CRM could still
/// restore it.
#[tokio::test]
async fn a_kept_company_in_the_crm_trash_is_not_merged() {
    let f = both().await;
    let (w, id) = (&f.w, f.both);
    delete(w, id).await;
    for (from, into) in [(id, f.only), (f.only, id)] {
        assert_eq!(
            w.merges()
                .merge_organization(&w.admin, from, into)
                .await
                .unwrap_err(),
            DirectoryError::Refused("status".to_owned())
        );
    }
    restore(w, id).await;
    w.merges()
        .merge_organization(&w.admin, f.only, id)
        .await
        .unwrap();
}

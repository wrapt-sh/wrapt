//! The graph, event and registry-source registrations on a real database.

use futures_util::StreamExt;
use uuid::Uuid;
use wrapt_crm_api::{COMPANY, DEAL, PERSON};
use wrapt_events::Events;
use wrapt_graph::{EntityKey, EntityState, GraphRegistry};
use wrapt_testkit::TestDb;

const SYSTEM: &str = "00000000-0000-7000-8000-000000000001";
const INBOUND: &str = "019a1000-0000-7000-8000-000000000011";
const PIPELINE: &str = "019a1000-0000-7000-8000-000000000001";

#[test]
fn the_graph_registers_the_deal_prefix_and_two_link_kinds_and_the_directory_the_people_prefixes() {
    // The Directory owns `C` and `P` since release R2 (DR5b); the CRM keeps `D` and the link kinds,
    // whose allowed prefixes name the Directory's, so the registry needs both modules.
    let registry = GraphRegistry::builder()
        .module(wrapt_crm::module_graph())
        .module(wrapt_directory::module_graph())
        .build()
        .unwrap();
    for (prefix, entity, route, owner, previous) in [
        (
            COMPANY,
            "company",
            "/crm/companies/{key}",
            "directory",
            Some("crm"),
        ),
        (
            PERSON,
            "person",
            "/crm/people/{key}",
            "directory",
            Some("crm"),
        ),
        (DEAL, "deal", "/crm/deals/{key}", "crm", None),
    ] {
        let spec = registry.prefix(&prefix).unwrap();
        assert_eq!(spec.module, owner, "{prefix:?}");
        assert_eq!(spec.entity_type, entity);
        assert_eq!(spec.route, route);
        assert_eq!(spec.previous_owner, previous, "{prefix:?}");
        assert!(!spec.autodetect, "{prefix:?}");
    }
    assert_eq!(wrapt_crm::module_graph().prefixes.len(), 1);
    let deal_of = registry.link_kind("deal_of").unwrap();
    assert_eq!(deal_of.allowed_from, Some(&["D"][..]));
    assert_eq!(deal_of.allowed_to, Some(&["C"][..]));
    let works_at = registry.link_kind("works_at").unwrap();
    assert_eq!(works_at.allowed_from, Some(&["P"][..]));
    assert_eq!(works_at.allowed_to, Some(&["C"][..]));
}

#[test]
fn the_events_register_with_activity_on_the_write_events_only() {
    let events = Events::builder()
        .module(wrapt_graph::events::module_events())
        .module(wrapt_crm::module_events())
        .build()
        .unwrap();
    let catalog = events.catalog();
    let mine: Vec<_> = catalog.iter().filter(|e| e.module == "crm").collect();
    assert_eq!(mine.len(), 26);
    let activity: Vec<&str> = mine
        .iter()
        .filter(|e| e.activity)
        .map(|e| &*e.event_type)
        .collect();
    assert_eq!(
        activity,
        [
            "crm.company.created",
            "crm.company.deleted",
            "crm.company.merged",
            "crm.company.restored",
            "crm.company.updated",
            "crm.company_account.linked",
            "crm.company_account.unlinked",
            "crm.deal.created",
            "crm.deal.updated",
            "crm.person.created",
            "crm.person.merged",
            "crm.person.updated",
            "crm.signal.acknowledged",
        ]
    );
    for e in mine {
        assert_eq!(e.newest_version, 1, "{}", e.event_type);
    }
}

#[test]
fn deal_activity_lists_the_company_as_related() {
    let module = wrapt_crm::module_events();
    let describer = module.describer.clone().unwrap();
    let company_id = "019a0000-0000-7000-8000-000000000042";
    let envelope = |event_type: &str, payload: serde_json::Value| -> wrapt_events::Event {
        serde_json::from_value(serde_json::json!({
            "id":"019a0000-0000-7000-8000-000000000002","type":event_type,"schema_version":1,
            "occurred_at":"2026-10-26T12:00:00Z",
            "actor":{"type":"system","user_id":SYSTEM,"component":"crm.fixture"},
            "subject":{"ref":"D-40","id":"019a0000-0000-7000-8000-000000000041","version":2},
            "payload":payload,"facets":null,"causation_id":null,
            "correlation_id":"019a0000-0000-7000-8000-000000000003","client_key":null,
            "traceparent":null,
            "acl":{"visibility":"org","principals":[],"data_class":null},"feed_seq":0
        }))
        .unwrap()
    };
    let updated = envelope(
        "crm.deal.updated",
        serde_json::json!({"company_id":company_id,"changes":{"value_cents":{"from":null,"to":6000}}}),
    );
    let drafts = describer.describe(&updated);
    assert_eq!(drafts.len(), 1);
    assert!(
        format!("{:?}", drafts[0]).contains(company_id),
        "{:?}",
        drafts[0]
    );
    // A signal beside the write has no entry of its own.
    let signal = envelope(
        "crm.deal.stage_changed",
        serde_json::json!({"from_stage":"inbound","to_stage":"demo","from_kind":"open","to_kind":"open"}),
    );
    assert!(describer.describe(&signal).is_empty());
    // A payload that does not decode produces no entry.
    assert!(
        describer
            .describe(&envelope(
                "crm.deal.updated",
                serde_json::json!({"changes":7})
            ))
            .is_empty()
    );
}

#[tokio::test]
async fn the_registry_source_lists_companies_people_and_deals() {
    let test = TestDb::new().await.unwrap();
    let company = Uuid::now_v7();
    let person = Uuid::now_v7();
    let erased = Uuid::now_v7();
    let deal = Uuid::now_v7();
    for (sql, id, number) in [
        (
            "INSERT INTO crm.company (id, number, name, origin, created_by, updated_by, created_via, updated_via, project_id) VALUES ($1, $2, 'Kestrel Robotics', 'manual', $3::uuid, $3::uuid, '{}', '{}', '01930000-0000-7000-8000-00000000de01')",
            company,
            1_i64,
        ),
        (
            "INSERT INTO crm.person (id, number, full_name, origin, created_by, updated_by, created_via, updated_via, project_id) VALUES ($1, $2, 'Jonas Example', 'manual', $3::uuid, $3::uuid, '{}', '{}', '01930000-0000-7000-8000-00000000de01')",
            person,
            1,
        ),
        (
            "INSERT INTO crm.person (id, number, origin, status, created_by, updated_by, created_via, updated_via, deleted_at, project_id) VALUES ($1, $2, 'manual', 'erased', $3::uuid, $3::uuid, '{}', '{}', now(), '01930000-0000-7000-8000-00000000de01')",
            erased,
            2,
        ),
    ] {
        sqlx::query(sql)
            .bind(id)
            .bind(number)
            .bind(SYSTEM)
            .execute(test.admin())
            .await
            .unwrap();
    }
    sqlx::query("INSERT INTO crm.deal (id, number, company_id, pipeline_id, stage_id, rank, stage_entered_at, created_by, updated_by, created_via, updated_via) VALUES ($1, 1, $2, $3::uuid, $4::uuid, 'a0', now(), $5::uuid, $5::uuid, '{}', '{}')")
        .bind(deal).bind(company).bind(PIPELINE).bind(INBOUND).bind(SYSTEM)
        .execute(test.admin()).await.unwrap();

    let source = wrapt_crm::registry_source(test.db().clone());
    assert_eq!(source.module(), "crm");
    let rows: Vec<_> = source
        .registry_rows(None)
        .collect::<Vec<_>>()
        .await
        .into_iter()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(rows.len(), 4);
    let find = |id: Uuid| rows.iter().find(|r| r.id == id).unwrap();
    let c = find(company);
    assert_eq!(c.title, "Kestrel Robotics");
    assert_eq!(c.chip_state.as_deref(), Some("active"));
    assert_eq!(c.state, EntityState::Active);
    assert!(matches!(&c.key, EntityKey::Key(k) if k.to_string() == "C-1"));
    assert_eq!(find(person).title, "Jonas Example");
    let e = find(erased);
    // An erased person is a tombstone in the graph (title and chip cleared, state `erased`), which
    // is what the consistency job must expect; before DR5b it expected `Deleted` and reported an
    // erased person as a difference.
    assert_eq!(e.title, "");
    assert_eq!(e.chip_state, None);
    assert_eq!(e.state, EntityState::Erased);
    let d = find(deal);
    assert_eq!(d.title, "Kestrel Robotics");
    assert_eq!(d.chip_state.as_deref(), Some("inbound"));
    assert!(matches!(&d.key, EntityKey::Key(k) if k.to_string() == "D-1"));
    // `since` filters on updated_at.
    let none: Vec<_> = source
        .registry_rows(Some("2999-01-01T00:00:00Z".parse().unwrap()))
        .collect::<Vec<_>>()
        .await;
    assert!(none.is_empty());
}

/// The timeline consumer also reads the two events that start a back-fill (CC5 D12).
#[test]
fn the_timeline_consumer_reads_the_back_fill_triggers() {
    let spec = wrapt_crm::timeline_consumer(wrapt_crm::LateCrm::new());
    let wrapt_events::EventFilter::Types(types) = spec.filter else {
        panic!("the timeline consumer filters by type");
    };
    for wanted in ["crm.company.domain_added", "crm.company_account.linked"] {
        assert!(types.contains(&wanted), "{wanted} in {types:?}");
    }
}

/// The price consumer is named `crm.prices` and listens to Revenue's price events only.
#[test]
fn the_prices_consumer_reads_price_changes_only() {
    let spec = wrapt_crm::prices_consumer(wrapt_crm::LateCrm::new());
    assert_eq!(spec.name, wrapt_crm::PRICES_CONSUMER);
    assert_eq!(spec.name, "crm.prices");
    let wrapt_events::EventFilter::Types(types) = spec.filter else {
        panic!("the prices consumer filters by type");
    };
    assert_eq!(types, ["revenue.price.changed"]);
}

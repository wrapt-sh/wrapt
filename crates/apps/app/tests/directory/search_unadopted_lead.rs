//! A lead the Directory created while the CRM was off (an unadopted record: legacy origin
//! `directory`, no `crm` source) is known to Web alone, so the search shows it to those who read
//! Web and hold its data class, and to no reader of the CRM alone (ADR-0126 section 9). The CRM's
//! adoption gives it the `crm` source and the CRM's readers find it then.
//! Needs `WRAPT_TEST_DATABASE_URL`.

use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_crm_api::{IntakeVia, VisitorIdentified};
use wrapt_plugins_api::PluginState;

use super::search_results_equivalent::World;

/// The shapes that read Web and hold `crm.pii`.
const READERS_OF_WEB: [&str; 3] = ["admin_session", "member_session", "pat_web_read_only"];

async fn crm_state(w: &World, state: PluginState) {
    sqlx::query("UPDATE plugins.plugin SET state = $2 WHERE id = $1")
        .bind("crm")
        .bind(state.as_str())
        .execute(w.t.test.admin())
        .await
        .unwrap();
    w.t.app
        .platform
        .plugin_gate
        .refresh(&w.t.app.platform.plugins)
        .await
        .unwrap();
}

#[tokio::test]
async fn an_unadopted_directory_lead_is_found_through_web_until_the_crm_adopts_it() {
    let w = World::new().await;
    let p = &w.t.app.platform;
    let cx = Ctx::system("search.unadopted", p.clock.clone());
    // The Directory serves once the back-fill is complete and a drift run found nothing.
    assert!(
        wrapt_app::modules::crm::directory_backfill(p)
            .run(&cx, 7, || false)
            .await
            .unwrap()
            .done
    );
    assert_eq!(
        wrapt_app::modules::directory::drift_checker(p)
            .check(&cx, wrapt_directory::DriftMode::Full)
            .await
            .unwrap()
            .drift,
        0
    );
    crm_state(&w, PluginState::Disabled).await;
    let visitor = VisitorIdentified {
        event_id: Uuid::from_u128(77),
        namespace: "acme".to_owned(),
        email: "lead@zephyr-lead.example".to_owned(),
        name: Some("Quill Quartz".to_owned()),
        via: IntakeVia::Form,
        company_hint: None,
        first_touch: None,
        last_touch: None,
        self_reported: None,
    };
    let deps = wrapt_app::modules::web::deps(p);
    wrapt_web::hand_visitor_over(&deps, &cx, visitor, None)
        .await
        .unwrap();
    // The indexer runs while the CRM is off, and then the CRM is back but has not adopted the
    // record yet (its adoption runs with the next drain).
    w.drain().await;
    crm_state(&w, PluginState::Enabled).await;

    let (id, number, origin): (Uuid, i64, String) = sqlx::query_as(
        "SELECT p.id, p.number, c.origin FROM directory.person p JOIN crm.person c ON c.id = p.id \
         WHERE c.origin = 'directory'",
    )
    .fetch_one(w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(origin, "directory", "the record is unadopted");
    let key = format!("P-{number}");
    let of_crm: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM search.document WHERE entity_id = $1 AND NOT plain",
    )
    .bind(id)
    .fetch_one(w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(of_crm, 0, "an unadopted record has no document of the CRM");
    for q in ["Quill", "Quartz", "lead@zephyr-lead.example"] {
        let mut finders: Vec<&str> = Vec::new();
        for (shape, found) in w.found_by_shapes(q).await {
            if found.contains(&key) {
                finders.push(shape);
            }
        }
        assert_eq!(finders, READERS_OF_WEB, "{q}");
    }

    // The CRM adopts it: now it is an ordinary person.
    w.drain().await;
    wrapt_app::modules::crm::directory_adopt(p)
        .run(&cx, 0)
        .await
        .unwrap();
    w.drain().await;
    assert_eq!(
        w.found_by_shapes("Quill").await["pat_crm_read"],
        [key],
        "the adopted person is found"
    );
}

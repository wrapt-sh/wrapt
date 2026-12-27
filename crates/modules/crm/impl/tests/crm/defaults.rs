//! The defaults of a fresh instance: the `sales` pipeline and the "Existing customer" flag. Needs
//! `WRAPT_TEST_DATABASE_URL`.

use serde_json::json;
use sqlx::PgPool;
use wrapt_crm_api::DealCard;

use crate::support::{Fx, cmd, member};

async fn pipeline_names(pool: &PgPool) -> Vec<(String, String)> {
    sqlx::query_as("SELECT slug, name FROM crm.pipeline ORDER BY slug")
        .fetch_all(pool)
        .await
        .unwrap()
}

async fn field_names(pool: &PgPool) -> Vec<(String, String)> {
    sqlx::query_as(
        "SELECT key, label FROM crm.custom_field_def \
         WHERE entity_type = 'company' AND type = 'checkbox' ORDER BY key",
    )
    .fetch_all(pool)
    .await
    .unwrap()
}

async fn cards(fx: &Fx, slug: &str) -> Vec<DealCard> {
    let board = fx
        .service
        .board(&fx.cx(member(1)), slug, None, None)
        .await
        .unwrap();
    let mut cards: Vec<DealCard> = board.stages.into_iter().flat_map(|c| c.cards).collect();
    cards.sort_by(|a, b| a.company_name.cmp(&b.company_name));
    cards
}

fn card<'a>(cards: &'a [DealCard], name: &str) -> &'a DealCard {
    cards.iter().find(|c| c.company_name == name).unwrap()
}

/// The seeded stage ids are the ones they always were.
#[tokio::test]
async fn a_fresh_instance_has_the_sales_pipeline_and_the_existing_customer_flag() {
    let fx = Fx::new().await;
    let pool = fx.test.admin();
    assert_eq!(
        pipeline_names(pool).await,
        [("sales".to_owned(), "Sales".to_owned())]
    );
    assert_eq!(
        field_names(pool).await,
        [(
            "existing_customer".to_owned(),
            "Existing customer".to_owned()
        )]
    );
    let stages: Vec<(String, String)> =
        sqlx::query_as("SELECT id::text, key FROM crm.stage ORDER BY position")
            .fetch_all(pool)
            .await
            .unwrap();
    let ids: Vec<&str> = stages.iter().map(|(id, _)| id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "019a1000-0000-7000-8000-000000000011",
            "019a1000-0000-7000-8000-000000000012",
            "019a1000-0000-7000-8000-000000000013",
            "019a1000-0000-7000-8000-000000000014",
            "019a1000-0000-7000-8000-000000000015",
            "019a1000-0000-7000-8000-000000000016",
        ]
    );
    let pipeline = fx
        .service
        .pipeline(&fx.cx(member(1)), "sales")
        .await
        .unwrap();
    assert_eq!(pipeline.name, "Sales");
}

/// A company flagged with `existing_customer` has the badge; every other company has none.
#[tokio::test]
async fn a_board_shows_the_customer_badge() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    for body in [
        json!({"name": "Hollis Freight", "custom": {"existing_customer": true}, "deal": {}}),
        json!({"name": "Larkspur Labs", "custom": {"existing_customer": false}, "deal": {}}),
        json!({"name": "Quillfeather", "deal": {}}),
    ] {
        fx.service.create_company(&cx, cmd(body)).await.unwrap();
    }
    let cards = cards(&fx, "sales").await;
    let hollis = card(&cards, "Hollis Freight");
    assert!(hollis.existing_customer);
    assert_eq!(hollis.customer_badge.as_deref(), Some("Customer"));
    for name in ["Larkspur Labs", "Quillfeather"] {
        let c = card(&cards, name);
        assert!(!c.existing_customer, "{name}");
        assert_eq!(c.customer_badge, None, "{name}");
    }
}

/// A company created while a pristine-only replacement is in flight never stores a key the
/// replacement renames away: creation and replacement are serialized, and the seed re-checks
/// emptiness under that serialization.
#[tokio::test]
async fn a_company_created_during_the_replacement_keeps_a_defined_key() {
    use std::time::Duration;
    use wrapt_crm_api::{CrmSeed, FieldEntity, SeedField};

    let fx = Fx::new().await;
    let pool = fx.test.admin().clone();
    let seed = CrmSeed {
        pipelines: vec![],
        fields: vec![SeedField {
            entity: FieldEntity::Company,
            key: "key_account".to_owned(),
            label: "Key account".to_owned(),
            field_type: "checkbox".to_owned(),
            options: json!({}),
            required: false,
            replaces: Some("existing_customer".to_owned()),
        }],
    };
    // Hold the definition row so the seed stops at its rename, after it has looked for companies.
    let mut hold = pool.begin().await.unwrap();
    sqlx::query("SELECT id FROM crm.custom_field_def WHERE key = 'existing_customer' FOR UPDATE")
        .fetch_all(&mut *hold)
        .await
        .unwrap();
    let seeding = {
        let service = fx.service.clone();
        let cx = fx.cx(crate::support::admin(1));
        tokio::spawn(async move { service.apply_seed(&cx, seed).await })
    };
    tokio::time::sleep(Duration::from_millis(400)).await;
    let creating = {
        let service = fx.service.clone();
        let cx = fx.cx(member(1));
        tokio::spawn(async move {
            service
                .create_company(
                    &cx,
                    cmd(json!({"name": "Hollis Freight", "custom": {"existing_customer": true}})),
                )
                .await
        })
    };
    tokio::time::sleep(Duration::from_millis(400)).await;
    hold.rollback().await.unwrap();
    seeding.await.unwrap().unwrap();
    let created = creating.await.unwrap();

    let keys: Vec<String> =
        sqlx::query_scalar("SELECT k FROM crm.company c, jsonb_object_keys(c.custom) k")
            .fetch_all(&pool)
            .await
            .unwrap();
    let defined: Vec<String> =
        sqlx::query_scalar("SELECT key FROM crm.custom_field_def WHERE entity_type = 'company'")
            .fetch_all(&pool)
            .await
            .unwrap();
    for k in &keys {
        assert!(
            defined.contains(k),
            "stored key {k} has no definition: {defined:?}"
        );
    }
    if created.is_ok() {
        assert!(defined.contains(&"existing_customer".to_owned()));
    }
}

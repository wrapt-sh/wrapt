//! Development seed (plan DT6 D9): the dashboard "Product health" with two saved insights and the
//! mockup's four metric cards, all in the neutral namespace `demo`. Idempotent and fictional: it
//! adds only what is missing, and a metric card only when the catalog has a metric with that slug.

use serde_json::json;
use wrapt_analytics_api::ListMetrics;
use wrapt_core::Ctx;
use wrapt_product_api::{
    CreateDashboard, CreateInsight, DashboardCard, InsightKind, ListInsights, MAX_CARDS,
    ProductError, ProductService, UpdateDashboard,
};

use crate::service::{ProductDeps, service, unavailable};

/// The catalog slugs of the mockup's four metrics, in card order. Catalog slugs use underscores
/// (`weekly_active_workspaces`); the match ignores the difference between `-` and `_`.
const METRIC_SLUGS: [&str; 4] = [
    "weekly-active-workspaces",
    "activation-7d",
    "items-created-per-week",
    "item-completion-rate",
];

/// The namespace of everything the seed writes.
const NAMESPACE: &str = "demo";
/// The dashboard's slug.
const DASHBOARD: &str = "product-health";

const FUNNEL: &str = "Activation funnel";
const RETENTION: &str = "Weekly retention by signup cohort";

/// Seeds the dashboard and its insights as `cx` (Maya, an administrator).
///
/// # Errors
/// Any service failure.
pub async fn seed(deps: &ProductDeps, cx: &Ctx) -> Result<(), ProductError> {
    let s = service(deps.clone());
    let funnel = insight(
        &s,
        cx,
        FUNNEL,
        InsightKind::Funnel,
        json!({
            "kind": "funnel",
            "steps": [
                {"event": "signed_up"},
                {"event": "project_created"},
                {"event": "item_created"},
                {"event": "item_completed"},
                {"event": "teammate_invited"},
            ],
            "window": "30d",
            "unit": "account",
            "order": "ordered",
            "range": {"last": "30d"},
            "namespace": NAMESPACE,
        }),
    )
    .await?;
    let retention = insight(
        &s,
        cx,
        RETENTION,
        InsightKind::Retention,
        json!({
            "kind": "retention",
            "cohort": "workspace_created",
            "return": {"any_event": true},
            "period": "week",
            "periods": 8,
            "mode": "bounded",
            "unit": "account",
            "range": {"last": "90d"},
            "namespace": NAMESPACE,
        }),
    )
    .await?;

    let mut wanted = Vec::new();
    for slug in METRIC_SLUGS {
        let page = deps
            .catalog
            .list(
                cx,
                ListMetrics {
                    q: Some(slug.replace('-', "_")),
                    namespace: Some(NAMESPACE.to_owned()),
                    limit: Some(100),
                    ..ListMetrics::default()
                },
            )
            .await
            .map_err(unavailable)?;
        if let Some(m) = page
            .items
            .into_iter()
            .find(|m| m.slug.replace('_', "-") == slug)
        {
            wanted.push(DashboardCard::Metric { metric_key: m.key });
        }
    }
    wanted.push(DashboardCard::Insight { insight_id: funnel });
    wanted.push(DashboardCard::Insight {
        insight_id: retention,
    });

    let slug = DASHBOARD;
    match s.get_dashboard(cx, slug).await {
        Ok(existing) => {
            let mut cards = existing.cards.clone();
            for card in wanted {
                if !cards.contains(&card) && cards.len() < MAX_CARDS {
                    cards.push(card);
                }
            }
            if cards != existing.cards {
                s.update_dashboard(
                    cx,
                    slug,
                    UpdateDashboard {
                        cards: Some(cards),
                        ..UpdateDashboard::default()
                    },
                    None,
                )
                .await?;
            }
        }
        Err(ProductError::NotFound) => {
            s.create_dashboard(
                cx,
                CreateDashboard {
                    slug: Some(slug.to_owned()),
                    name: "Product health".to_owned(),
                    description: "Adoption, activation and quality of the product.".to_owned(),
                    notes_md: String::new(),
                    namespace: NAMESPACE.to_owned(),
                    cards: wanted,
                },
            )
            .await?;
        }
        Err(other) => return Err(other),
    }
    Ok(())
}

/// The id of the non-archived insight called `name`, created when there is none.
async fn insight(
    s: &impl ProductService,
    cx: &Ctx,
    name: &str,
    kind: InsightKind,
    query: serde_json::Value,
) -> Result<uuid::Uuid, ProductError> {
    let existing = s
        .list_insights(
            cx,
            ListInsights {
                kind: Some(kind),
                archived: false,
            },
        )
        .await?;
    if let Some(found) = existing
        .items
        .into_iter()
        .find(|i| i.name == name && i.namespace == NAMESPACE)
    {
        return Ok(found.id);
    }
    let made = s
        .create_insight(
            cx,
            CreateInsight {
                name: name.to_owned(),
                kind,
                query,
                namespace: NAMESPACE.to_owned(),
            },
        )
        .await?;
    Ok(made.id)
}

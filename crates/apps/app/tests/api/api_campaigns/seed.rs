//! The composed seed: five fictional campaigns through the service, once; a second run changes
//! nothing; destinations are `.example` domains.

use wrapt_app::seed::{self, Dataset};

use crate::api_campaigns::client::Api;

async fn state(api: &Api) -> (i64, i64, i64, i64) {
    let db = api.t.test.admin();
    let mut counts = Vec::new();
    for sql in [
        "SELECT count(*) FROM campaigns.campaign",
        "SELECT count(*) FROM campaigns.campaign WHERE status = 'planned'",
        "SELECT count(*) FROM campaigns.tracked_link",
        "SELECT coalesce(sum(version), 0)::bigint FROM campaigns.campaign",
    ] {
        counts.push(
            sqlx::query_scalar::<_, i64>(sql)
                .fetch_one(db)
                .await
                .unwrap(),
        );
    }
    (counts[0], counts[1], counts[2], counts[3])
}

#[tokio::test]
async fn the_composed_seed_makes_the_campaigns_once() {
    let api = Api::new().await;
    seed::run(&api.t.app, Dataset::Sample).await.unwrap();
    api.drain().await;
    let first = state(&api).await;
    assert_eq!((first.0, first.1, first.2), (5, 3, 1));
    let destinations: Vec<String> =
        sqlx::query_scalar("SELECT destination_url FROM campaigns.tracked_link")
            .fetch_all(api.t.test.admin())
            .await
            .unwrap();
    assert!(
        destinations.iter().all(|d| d.contains(".example/")),
        "{destinations:?}"
    );
    let r = api.get(&api.tom, "MC-4", "").await;
    assert_eq!(
        (r.status, r.body["owner"]["handle"].as_str()),
        (200, Some("@tom")),
        "{}",
        r.show()
    );

    seed::run(&api.t.app, Dataset::Sample).await.unwrap();
    assert_eq!(state(&api).await, first);
}

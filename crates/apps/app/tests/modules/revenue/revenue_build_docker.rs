//! A real dbt build through the Docker runner (plan DT7c D12, task F2). Opt-in: it runs only when
//! `WRAPT_TEST_DBT_IMAGE` names a built `wrapt-dbt` image and the lane ClickHouse
//! (`WRAPT_TEST_CLICKHOUSE_*`) holds the seed, and is skipped otherwise.
//!
//! The dbt project reads the databases `revenue_raw` and `revenue_dict` by name, so the seed is
//! the one `images/dbt/run.sh seed` loads there (this test only reads it and refuses to run when
//! it is missing). The build itself goes to a test-prefixed database, which the test drops. The
//! container reaches the host's ClickHouse through `host.docker.internal` (override with
//! `WRAPT_TEST_DBT_CH_HOST`); the password travels by environment variable name.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::print_stdout)]

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use wrapt_app::{DockerRunner, DockerSettings};
use wrapt_clickhouse::testing::TestClickHouse;
use wrapt_revenue::{
    DbtCommand, DbtInvocation, DbtRunner, RunnerState, isolation_settings, parse_run_results,
};

const PASSWORD_ENV: &str = "WRAPT_TEST_CLICKHOUSE_PASSWORD";

fn port_of(url: &str) -> u16 {
    url.trim_end_matches('/')
        .rsplit(':')
        .next()
        .and_then(|p| p.parse().ok())
        .expect("WRAPT_TEST_CLICKHOUSE_URL carries a port")
}

#[tokio::test]
async fn a_real_build_runs_in_docker_and_its_run_results_are_parsed() {
    let Ok(image) = std::env::var("WRAPT_TEST_DBT_IMAGE") else {
        println!("skipped: WRAPT_TEST_DBT_IMAGE is not set");
        return;
    };
    let Some(ch) = TestClickHouse::require("revenue_build_docker") else {
        return;
    };
    let dbs = ch.databases(&["revenue_raw"]);
    let handle = ch.handle(dbs.clone());
    let seeded: u64 = handle
        .client()
        .query_raw("SELECT count() FROM revenue_raw.stripe_customers WHERE source_id = 'demo'")
        .fetch_one()
        .await
        .unwrap_or(0);
    if seeded == 0 {
        println!("skipped: run `images/dbt/run.sh schema` and `seed` on the lane ClickHouse first");
        return;
    }
    let build_db = format!(
        "{}_b1",
        dbs.get("revenue_raw")
            .unwrap()
            .strip_suffix("_raw")
            .unwrap()
    );
    let url = std::env::var("WRAPT_TEST_CLICKHOUSE_URL").unwrap();
    let runner = DockerRunner::new(DockerSettings {
        image,
        network: None,
        host: std::env::var("WRAPT_TEST_DBT_CH_HOST")
            .unwrap_or_else(|_| "host.docker.internal".to_owned()),
        port: port_of(&url),
        user: std::env::var("WRAPT_TEST_CLICKHOUSE_USER").unwrap(),
        password_env: Some(PASSWORD_ENV.to_owned()),
    });
    let started = runner
        .start(DbtInvocation {
            build_db: build_db.clone(),
            command: DbtCommand::Build {
                exclude: "tag:real_data".to_owned(),
            },
            vars: BTreeMap::from([("raw_cutoff".to_owned(), "2100-01-01 00:00:00".to_owned())]),
            timezone: "Europe/London".to_owned(),
            settings: isolation_settings(),
        })
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(20 * 60);
    let code = loop {
        match runner.poll(&started).await.unwrap() {
            RunnerState::Exited { code } => break code,
            RunnerState::Running => {
                assert!(
                    Instant::now() < deadline,
                    "the build did not finish in 20 minutes"
                );
                tokio::time::sleep(Duration::from_secs(3)).await;
            }
        }
    };
    let artefacts = runner.artefacts(&started).await;
    runner.cleanup(&started).await.unwrap();
    let artefacts = artefacts.unwrap();
    let summary = parse_run_results(&artefacts.run_results).unwrap();
    let tables: u64 = handle
        .client()
        .query_raw(&format!(
            "SELECT count() FROM system.tables WHERE database = '{build_db}'"
        ))
        .fetch_one()
        .await
        .unwrap();
    handle
        .client()
        .query_raw(&format!("DROP DATABASE IF EXISTS {build_db}"))
        .execute()
        .await
        .unwrap();
    assert_eq!(code, 0, "dbt exited non-zero: {summary:?}");
    assert!(summary.models_ok > 0, "{summary:?}");
    assert_eq!(summary.tests_failed, 0, "{summary:?}");
    assert!(tables > 0, "the build database holds the marts");
    assert!(!artefacts.manifest.is_empty());
}

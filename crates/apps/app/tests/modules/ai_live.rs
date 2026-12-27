//! Explicitly opt-in; never run by the ordinary suite or against a key read by test code.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::fixture;
use crate::support;

use wrapt_ai_api::CallInput;
use wrapt_app::{Overrides, ProcessRole, build_with};
use wrapt_app::{config::AppConfig, env};
use wrapt_config::Loader;
use wrapt_core::Ctx;
use wrapt_testkit::TestDb;

#[tokio::test]
#[ignore = "opt-in real Anthropic smoke test; WRAPT_AI_LIVE=1 required"]
async fn real_wiring_text_and_web_search() {
    if std::env::var("WRAPT_AI_LIVE").as_deref() != Ok("1") {
        return;
    }
    let start = std::env::var_os("WRAPT_AI_LIVE_ENV_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::env::current_dir().unwrap());
    // The environment and config layers alone discover .env, derive and decode the key.
    let environment = env::environment_from(std::env::vars(), &start).expect("environment failed");
    let mut cfg = AppConfig::load(
        &Loader::new()
            .dir(support::repo_config())
            .environment(environment),
    )
    .expect("configuration failed");
    assert!(cfg.ai.anthropic_configured(), "AI is not configured");
    let test = TestDb::new().await.unwrap();
    cfg.files = None; // The smoke test needs only the provider and the lane's test database.
    let app = build_with(
        cfg,
        ProcessRole::Worker,
        Overrides {
            db: Some(support::app_pool(&test).await),
            extra: vec![Box::new(fixture::register)],
            ..Overrides::default()
        },
    )
    .await
    .expect("composition failed");
    let cx = Ctx::system("test.ai_live", app.platform.clock.clone());
    let text = app
        .platform
        .ai
        .service()
        .call(&cx, &fixture::ROUTE, CallInput::default())
        .await
        .expect("text call failed");
    assert!(text.value.as_str().is_some_and(|s| !s.trim().is_empty()));
    let results = app
        .platform
        .ai
        .web_search()
        .search(&cx, "fictional example domains documentation", 1)
        .await
        .expect("web search failed");
    assert!(
        results
            .iter()
            .any(|r| r.url.starts_with("https://") && !r.title.is_empty())
    );
}

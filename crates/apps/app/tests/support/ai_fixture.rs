#![allow(dead_code)]
use wrapt_ai_api::{Effort, Fallback, Model, PromptRef, PromptSet, PromptSource, RouteSpec};

pub const ROUTE: RouteSpec = RouteSpec {
    id: "smoke.text",
    prompt: PromptRef {
        id: "smoke.text",
        version: 1,
    },
    model: Model::Haiku5_5,
    effort: Effort::Low,
    max_tokens: 1_024,
    fallback: Fallback::None,
    ..wrapt_ai::web_search::WEB_SEARCH_ROUTE
};
pub const PROMPTS: PromptSet = PromptSet {
    lock: include_str!("../fixtures/ai-smoke/prompts.lock"),
    sources: &[PromptSource {
        path: "smoke/v1.md.j2",
        source: include_str!("../fixtures/ai-smoke/prompts/smoke/v1.md.j2"),
    }],
};

pub fn register(app: &mut wrapt_app::AppBuilder) {
    app.service("smoke", super::support::WIDGETS)
        .migrations(wrapt_fixture_widgets::migrator_spec())
        .ai_route(&ROUTE, PROMPTS);
}

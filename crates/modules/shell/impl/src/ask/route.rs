//! The `shell.ask` route and its hash-locked prompt (ADR-0129 decision 4; owner decisions Q3, Q4).

use std::time::Duration;

use wrapt_ai_api::{
    CachePolicy, Effort, Fallback, Lane, LoopLimits, Model, OnTruncated, Output, PromptRef,
    PromptSet, PromptSource, Residency, RouteSpec, Ttl,
};
use wrapt_core::principal::DataClass;

use super::AskLimits;

/// The restricted classes an Ask turn may send to the provider: every class the asker holds
/// within these four, never `secrets`.
pub(crate) const ASK_CLASSES: &[DataClass] = &[
    DataClass::Revenue,
    DataClass::CrmPii,
    DataClass::RecordingsPrivate,
    DataClass::AnalyticsPii,
];

/// Home's Ask: Claude Opus 5.5 at medium effort (Q3), a waiting person (interactive lane), text,
/// 8,000 output tokens with one retry at 16,000, 120 s per model request.
pub const ASK_ROUTE: RouteSpec = RouteSpec {
    id: "shell.ask",
    prompt: PromptRef {
        id: "shell.ask",
        version: 1,
    },
    model: Model::Opus5_5,
    effort: Effort::Medium,
    max_tokens: 8_000,
    output: Output::Text,
    cache: CachePolicy::StaticPrefix { ttl: Ttl::M5 },
    fallback: Fallback::ServerDefault,
    on_truncated: OnTruncated::RetryOnce { max_tokens: 16_000 },
    residency: Residency::Default,
    allowed_classes: ASK_CLASSES,
    lane: Lane::Interactive,
    batchable: false,
    timeout: Duration::from_secs(120),
};

/// The Ask prompt (`prompts/ask/v1.md.j2`): embedded and hash-locked (`prompts.lock`, verified by
/// `build.rs` and again when the route is registered).
pub const ASK_PROMPTS: PromptSet = PromptSet {
    lock: include_str!("../../prompts.lock"),
    sources: &[PromptSource {
        path: "ask/v1.md.j2",
        source: include_str!("../../prompts/ask/v1.md.j2"),
    }],
};

/// The loop limits of one turn: 12 model requests, 16 tool calls, 120 s (ADR-0129 decision 4).
#[must_use]
pub fn ask_loop_limits(limits: &AskLimits) -> LoopLimits {
    LoopLimits {
        max_turns: limits.model_turns,
        max_tool_calls: limits.tool_calls,
        wall_clock: limits.wall_clock,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_route_is_valid_its_prompt_locked_and_it_never_admits_secrets() {
        ASK_ROUTE.validate().unwrap();
        ASK_PROMPTS.verify().unwrap();
        assert_eq!(ASK_ROUTE.model, Model::Opus5_5);
        assert_eq!(ASK_ROUTE.effort, Effort::Medium);
        assert_eq!(ASK_ROUTE.lane, Lane::Interactive);
        assert!(!ASK_ROUTE.allowed_classes.contains(&DataClass::Secrets));
        assert_eq!(ASK_ROUTE.allowed_classes.len(), 4);
        let limits = ask_loop_limits(&AskLimits::default());
        assert_eq!(
            (limits.max_turns, limits.max_tool_calls, limits.wall_clock),
            (12, 16, Duration::from_secs(120))
        );
    }
}

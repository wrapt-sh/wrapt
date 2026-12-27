#![allow(clippy::unwrap_used)]

use crate::g3_support;

use g3_support::{CAPS, PROMPTS, ROUTE, SOURCE, registration};
use serde_json::json;
use wrapt_ai::{
    Capabilities,
    registry::{Registration, Registry},
    web_search::{PROMPTS as SEARCH_PROMPTS, WEB_SEARCH_ROUTE},
};
use wrapt_ai_api::{
    AiError, Fallback, Lane, Output, PromptRef, PromptSet, PromptSource, Residency,
};

fn errors(registrations: Vec<Registration>, caps: &Capabilities) -> Vec<String> {
    Registry::build(registrations, caps).err().unwrap()
}

#[test]
fn lookup_uses_registered_id_and_unknown_routes_are_typed() {
    let registry = Registry::build([registration(ROUTE)], &CAPS).unwrap();
    let registered = registry.lookup(&ROUTE).unwrap();
    assert_eq!(registered.spec.id, ROUTE.id);
    assert_eq!(
        registered
            .prompt
            .render(json!({"query":"fictional.example"}).as_object().unwrap())
            .unwrap()
            .user,
        "fictional.example"
    );
    const UNKNOWN: wrapt_ai_api::RouteSpec = wrapt_ai_api::RouteSpec {
        id: "tasks.unknown",
        ..ROUTE
    };
    assert!(matches!(
        registry.lookup(&UNKNOWN),
        Err(AiError::UnknownRoute)
    ));
}

#[test]
fn duplicate_route_wrong_origin_invalid_spec_and_missing_prompt_are_collected() {
    let invalid = wrapt_ai_api::RouteSpec {
        max_tokens: 0,
        prompt: PromptRef {
            id: "tasks.missing",
            version: 1,
        },
        ..ROUTE
    };
    let registrations = vec![
        registration(ROUTE),
        Registration {
            origin: "other".into(),
            ..registration(invalid)
        },
    ];
    let errors = errors(registrations, &CAPS);
    for expected in ["duplicate", "origin", "max_tokens", "prompt"] {
        assert!(
            errors.iter().any(|error| error.contains(expected)),
            "{errors:?}"
        );
    }
    assert!(
        errors
            .iter()
            .all(|error| error.starts_with("tasks.answer:"))
    );
}

#[test]
fn prompt_reference_must_match_both_id_and_version_in_its_own_registration() {
    for prompt in [
        PromptRef {
            id: "tasks.other",
            version: 1,
        },
        PromptRef {
            id: "tasks.answer",
            version: 2,
        },
    ] {
        assert!(
            errors(
                vec![registration(wrapt_ai_api::RouteSpec { prompt, ..ROUTE })],
                &CAPS
            )
            .iter()
            .any(|e| e.contains("prompt"))
        );
    }
    let mut missing = registration(wrapt_ai_api::RouteSpec {
        id: "tasks.second",
        ..ROUTE
    });
    missing.prompts = PromptSet {
        lock: "",
        sources: &[],
    };
    assert!(
        errors(vec![registration(ROUTE), missing], &CAPS)
            .iter()
            .any(|e| e.starts_with("tasks.second:") && e.contains("prompt"))
    );
}

#[test]
fn verifies_embedded_hashes_and_compiles_all_prompts() {
    let bad_hash = PromptSet {
        lock: "sample/v1.md.j2 sha256=0000000000000000000000000000000000000000000000000000000000000000",
        ..PROMPTS
    };
    let result = errors(
        vec![Registration {
            prompts: bad_hash,
            ..registration(ROUTE)
        }],
        &CAPS,
    );
    assert!(result.iter().any(|error| error.contains("immutable")));
    let bad_source = PromptSource {
        source: include_str!("../fixtures/invalid/v1.md.j2"),
        path: "invalid/v1.md.j2",
    };
    let sources = Box::leak(vec![SOURCE, bad_source].into_boxed_slice());
    let result = errors(
        vec![Registration {
            prompts: PromptSet {
                sources,
                lock: concat!(
                    "sample/v1.md.j2 sha256=4579db4f2d8508c22bedd8084e53998d483a43a69eeb3792446cc4bd52e4e9e5\n",
                    "invalid/v1.md.j2 sha256=92143d024cc8b25855bc83a9667ac057253d5e4d5fc26ac7e1acb3dc53fac81f\n"
                ),
            },
            ..registration(ROUTE)
        }],
        &CAPS,
    );
    assert!(result.iter().any(|error| error.contains("frontmatter")));
}

#[test]
fn refuses_duplicate_prompt_identity_even_at_different_paths() {
    let sources = Box::leak(
        vec![
            SOURCE,
            PromptSource {
                path: "alias/v1.md.j2",
                ..SOURCE
            },
        ]
        .into_boxed_slice(),
    );
    let prompts = PromptSet {
        sources,
        lock: concat!(
            "sample/v1.md.j2 sha256=4579db4f2d8508c22bedd8084e53998d483a43a69eeb3792446cc4bd52e4e9e5\n",
            "alias/v1.md.j2 sha256=4579db4f2d8508c22bedd8084e53998d483a43a69eeb3792446cc4bd52e4e9e5\n"
        ),
    };
    assert!(
        errors(
            vec![Registration {
                prompts,
                ..registration(ROUTE)
            }],
            &CAPS
        )
        .iter()
        .any(|e| e.contains("duplicate prompt"))
    );
}

#[test]
fn checks_fallback_batches_and_eu_against_provider_capabilities() {
    let spec = wrapt_ai_api::RouteSpec {
        fallback: Fallback::ServerDefault,
        lane: Lane::Bulk,
        batchable: true,
        residency: Residency::EuOnly,
        ..ROUTE
    };
    let errors = errors(vec![registration(spec)], &Capabilities::default());
    for expected in ["fallback", "batches", "EU"] {
        assert!(
            errors.iter().any(|error| error.contains(expected)),
            "{errors:?}"
        );
    }
    assert!(
        Registry::build(
            [registration(spec)],
            &Capabilities {
                eu_residency: true,
                ..CAPS
            }
        )
        .is_ok()
    );
}

#[test]
fn recursive_output_schema_is_a_startup_error() {
    let spec = wrapt_ai_api::RouteSpec {
        output: Output::Json(g3_support::recursive_schema),
        ..ROUTE
    };
    assert!(
        errors(vec![registration(spec)], &CAPS)
            .iter()
            .any(|e| e.contains("recursive"))
    );
}

#[test]
fn platform_web_search_prompt_lock_and_route_register_and_render() {
    SEARCH_PROMPTS.verify().unwrap();
    let registry = Registry::build(
        [Registration {
            origin: "ai".into(),
            spec: &WEB_SEARCH_ROUTE,
            prompts: SEARCH_PROMPTS,
        }],
        &CAPS,
    )
    .unwrap();
    let prompt = &registry.lookup(&WEB_SEARCH_ROUTE).unwrap().prompt;
    let rendered = prompt
        .render(
            json!({"query":"fictional.example sample"})
                .as_object()
                .unwrap(),
        )
        .unwrap();
    assert!(rendered.system.contains("exactly one web search"));
    assert!(rendered.system.contains("one sentence"));
    assert!(rendered.user.contains("fictional.example sample"));
    wrapt_ai_api::verify_lock(std::path::Path::new(env!("CARGO_MANIFEST_DIR"))).unwrap();
}

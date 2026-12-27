#![allow(clippy::unwrap_used)]

use crate::g3_support;

use g3_support::{SOURCE, source_with};
use serde_json::{Map, json};
use wrapt_ai::prompts::CompiledPrompt;

#[test]
fn renders_both_blocks_without_autoescaping_or_frontmatter() {
    let prompt = CompiledPrompt::compile(SOURCE).unwrap();
    let rendered = prompt
        .render(
            json!({"query":"<fictional.example> & {{ literal }}"})
                .as_object()
                .unwrap(),
        )
        .unwrap();
    assert_eq!(
        rendered.system,
        "Answer the fictional query exactly as written."
    );
    assert_eq!(rendered.user, "<fictional.example> & {{ literal }}");
}

#[test]
fn refuses_missing_extra_and_mistyped_frontmatter_fields() {
    for line in [
        "id = \"tasks.answer\"\n",
        "version = 1\n",
        "description = \"Answer a fictional sample query.\"\n",
        "variables = [\"query\"]\n",
    ] {
        assert!(
            CompiledPrompt::compile(source_with(SOURCE.source.replace(line, ""))).is_err(),
            "{line}"
        );
    }
    for text in [
        SOURCE.source.replacen("+++\n", "+++\nextra = true\n", 1),
        SOURCE.source.replace("version = 1", "version = \"1\""),
        SOURCE.source.replacen("+++", "---", 1),
        SOURCE.source.replacen("\n+++\n", "\n---\n", 1),
    ] {
        assert!(CompiledPrompt::compile(source_with(text)).is_err());
    }
}

#[test]
fn frontmatter_errors_keep_known_identity_and_discard_field_values() {
    let source = source_with(SOURCE.source.replace(
        "description = \"Answer a fictional sample query.\"",
        "description = [\"PRIVATE_CANARY\"]",
    ));
    let error = CompiledPrompt::compile(source).err().unwrap();
    let text = format!("{error:?} {error}");
    assert!(text.contains("tasks.answer"));
    assert!(text.contains("v1"));
    assert!(!text.contains("PRIVATE_CANARY"));
}

#[test]
fn refuses_invalid_id_path_version_duplicate_variables_blocks_and_syntax() {
    for text in [
        SOURCE.source.replace("tasks.answer", "Bad-id"),
        SOURCE.source.replace("version = 1", "version = 2"),
        SOURCE
            .source
            .replace("[\"query\"]", "[\"query\", \"query\"]"),
        SOURCE
            .source
            .replace("{% block system %}", "{% block other %}"),
        SOURCE
            .source
            .replace("{% block user %}", "{% block other %}"),
        SOURCE.source.replace("{{ query }}", "{{ query"),
        SOURCE.source.replace("{{ query }}", "{{ undeclared }}"),
        SOURCE
            .source
            .replace("{{ query }}", "{% if false %}{{ undeclared }}{% endif %}"),
    ] {
        assert!(CompiledPrompt::compile(source_with(text)).is_err());
    }
}

#[test]
fn static_system_refuses_variables_even_in_dead_branches_or_with_defaults() {
    for dynamic in [
        "{{ query }}",
        "{{ query | default('static') }}",
        "{% if query is defined %}static{% endif %}",
        "{% if false %}{{ query }}{% endif %}",
    ] {
        let error = CompiledPrompt::compile(source_with(
            SOURCE
                .source
                .replace("Answer the fictional query exactly as written.", dynamic),
        ))
        .err()
        .unwrap()
        .to_string();
        assert!(error.contains("tasks.answer"));
        assert!(error.contains("v1"));
        assert!(error.contains("query"));
    }
}

#[test]
fn variables_are_exact_and_errors_never_echo_values() {
    let prompt = CompiledPrompt::compile(SOURCE).unwrap();
    let missing = prompt.render(&Map::new()).unwrap_err().to_string();
    assert!(
        missing.contains("tasks.answer") && missing.contains("v1") && missing.contains("query")
    );
    let extra = prompt
        .render(
            json!({"query":"PRIVATE_CANARY", "extra":"PRIVATE_CANARY"})
                .as_object()
                .unwrap(),
        )
        .unwrap_err();
    assert!(extra.to_string().contains("extra"));
    assert!(!format!("{extra:?} {extra}").contains("PRIVATE_CANARY"));
}

#[test]
fn nested_undefined_is_strict_and_local_loop_variables_are_supported() {
    let prompt = CompiledPrompt::compile(source_with(
        SOURCE.source.replace("{{ query }}", "{{ query.missing }}"),
    ))
    .unwrap();
    let error = prompt
        .render(
            json!({"query":{"secret":"PRIVATE_CANARY"}})
                .as_object()
                .unwrap(),
        )
        .unwrap_err();
    assert!(!format!("{error:?} {error}").contains("PRIVATE_CANARY"));
    let prompt = CompiledPrompt::compile(source_with(SOURCE.source.replace(
        "{{ query }}",
        "{% for item in query %}{{ item }}{% endfor %}",
    )))
    .unwrap();
    assert_eq!(
        prompt
            .render(json!({"query":["one","two"]}).as_object().unwrap())
            .unwrap()
            .user,
        "onetwo"
    );
}

#[test]
fn block_parsing_respects_comments_raw_tags_and_quoted_tag_delimiters() {
    let text = SOURCE.source.replace(
        "Answer the fictional query exactly as written.",
        "{# {% endblock %} {{ query }} #}{% raw %}{% endblock %}{% endraw %}{{ '%}' }}",
    );
    let prompt = CompiledPrompt::compile(source_with(text)).unwrap();
    assert_eq!(
        prompt
            .render(json!({"query":"sample"}).as_object().unwrap())
            .unwrap()
            .system,
        "{% endblock %}%}"
    );
}

#[test]
fn follow_up_block_renders_with_exactly_its_declared_variables() {
    let prompt = CompiledPrompt::compile(g3_support::FOLLOW_SOURCE).unwrap();
    assert!(prompt.has_follow_up());
    let text = prompt
        .render_follow_up(json!({"question":"{{ why }}?"}).as_object().unwrap())
        .unwrap();
    assert_eq!(text, "Follow-up question: {{ why }}?");
    assert!(prompt.render_follow_up(&Map::new()).is_err());
    let extra = json!({"question":"a", "other":"b"});
    assert!(prompt.render_follow_up(extra.as_object().unwrap()).is_err());
    // The user block keeps its own variable set.
    assert!(prompt.render(&Map::new()).is_err());
    let plain = CompiledPrompt::compile(SOURCE).unwrap();
    assert!(!plain.has_follow_up());
    assert!(plain.render_follow_up(&Map::new()).is_err());
}

#[test]
fn follow_up_block_and_variables_must_agree() {
    let with_block = g3_support::FOLLOW_SOURCE.source;
    for text in [
        // Variables declared, no block.
        SOURCE.source.replace(
            "variables = [\"query\"]",
            "variables = [\"query\"]\nfollow_up_variables = [\"q\"]",
        ),
        // Block uses an undeclared variable.
        with_block.replace("{{ question }}", "{{ query }}"),
        // Block uses a variable but none are declared.
        with_block.replace("follow_up_variables = [\"question\"]\n", ""),
        with_block.replace("[\"question\"]", "[\"question\", \"question\"]"),
    ] {
        assert!(CompiledPrompt::compile(source_with(text)).is_err());
    }
    // A prompt without the block compiles as before.
    assert!(CompiledPrompt::compile(SOURCE).is_ok());
}

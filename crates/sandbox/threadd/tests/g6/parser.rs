use wrapt_threadd::thread_yaml::ThreadYaml;

#[test]
fn v1_parses_commands_ports_environment_and_ignores_unknown_fields() {
    let config = ThreadYaml::parse(
        r#"
version: 1
size: 8x32
setup: make deps
start: [echo ready, make serve]
ports:
  - {port: 3000, label: web, preview: true}
  - {port: 8123, label: database, preview: false}
images: [postgres:17]
env: {APP_ENV: dev}
secrets: [{name: EXAMPLE_KEY, from: dev/example}]
egress: [api.example]
harness: {acme: {warm: true}}
future: {ignored: true}
"#,
    )
    .unwrap();
    assert_eq!(config.version, 1);
    assert_eq!(config.size.as_deref(), Some("8x32"));
    assert_eq!(config.setup, ["make deps"]);
    assert_eq!(config.start, ["echo ready", "make serve"]);
    assert_eq!(config.ports[0].port, 3000);
    assert_eq!(config.ports[0].label.as_deref(), Some("web"));
    assert!(config.ports[0].preview);
    assert!(!config.ports[1].preview);
    assert_eq!(config.images, ["postgres:17"]);
    assert_eq!(config.env["APP_ENV"], "dev");
    assert_eq!(config.egress, ["api.example"]);
    assert!(config.harness_flag("acme", "warm"));
    let lists = ThreadYaml::parse("version: 1\nsetup: [one, two]\nstart: three\n").unwrap();
    assert_eq!(lists.setup, ["one", "two"]);
    assert_eq!(lists.start, ["three"]);
}

#[test]
fn wrong_version_fails_with_reason_and_parse_errors_do_not_echo_values() {
    let error = ThreadYaml::parse("version: 2\n").err().unwrap().to_string();
    assert!(error.contains("version 2"), "{error}");
    for input in [
        "version: 1\nports: fictional-secret\n",
        "version: 1\nenv: {'BAD;fictional-secret': value}\n",
    ] {
        let error = ThreadYaml::parse(input).err().unwrap().to_string();
        assert!(!error.contains("fictional-secret"));
    }
}

#[test]
fn devcontainer_maps_jsonc_commands_and_preserves_comment_markers_inside_strings() {
    let config = ThreadYaml::from_devcontainer(
        r#"{
          // a line comment
          "postCreateCommand": "echo https://service.example/a/*literal*/",
          "postStartCommand": {"a": ["echo", "two words"], "b": "echo start"},
          /* a block comment */
          "forwardPorts": [3000, "db:5432",],
          "containerEnv": {"APP_ENV": "dev", "QUOTED": "x\"//literal",},
          "image": "ignored", "features": {}, "dockerComposeFile": "ignored",
        }"#,
    )
    .unwrap();
    assert_eq!(config.setup, ["echo https://service.example/a/*literal*/"]);
    assert_eq!(config.start, ["'echo' 'two words'", "echo start"]);
    assert_eq!(
        config.ports.iter().map(|p| p.port).collect::<Vec<_>>(),
        [3000, 5432]
    );
    assert_eq!(config.env["APP_ENV"], "dev");
    assert_eq!(config.env["QUOTED"], "x\"//literal");
    assert!(config.images.is_empty());
    assert!(config.egress.is_empty());
    assert!(config.harness.is_empty());
    assert_eq!(
        ThreadYaml::from_devcontainer(r#"{"postCreateCommand":["echo","hello"]}"#)
            .unwrap()
            .setup,
        ["'echo' 'hello'"]
    );
}

#[test]
fn malformed_jsonc_is_a_configuration_error_including_an_empty_unclosed_comment() {
    for input in ["/*", "{} /*", "{ /* incomplete", "{\"env\":\"unclosed}"] {
        assert!(ThreadYaml::from_devcontainer(input).is_err());
    }
}

#[test]
fn harness_blocks_are_read_leniently() {
    let config = ThreadYaml::parse(
        "version: 1\nharness:\n  example-harness: {warm_cache: true, mode: fast}\n  other: {warm_cache: false}\n",
    )
    .unwrap();
    assert!(config.harness_flag("example-harness", "warm_cache"));
    assert!(
        !config.harness_flag("example-harness", "mode"),
        "a string is not true"
    );
    assert!(!config.harness_flag("other", "warm_cache"));
    assert!(!config.harness_flag("missing", "warm_cache"));
    assert_eq!(config.harness["example-harness"]["mode"], "fast");
}

#[test]
fn a_malformed_harness_block_is_ignored_and_never_an_error() {
    for text in [
        "version: 1\nharness: nope\n",
        "version: 1\nharness: [1, 2]\n",
        "version: 1\nharness:\n  a: 3\n  b: {k: true}\n",
    ] {
        let config = ThreadYaml::parse(text).unwrap();
        assert!(!config.harness_flag("a", "k"));
    }
    let config = ThreadYaml::parse("version: 1\nharness:\n  a: 3\n  b: {k: true}\n").unwrap();
    assert!(config.harness_flag("b", "k"));
    assert!(
        ThreadYaml::parse("version: 1\n")
            .unwrap()
            .harness
            .is_empty()
    );
}

/// OS7d T5: a harness block opts the repository in when one of its keys is `true`; the map is
/// keyed by harness id, and a block with no true key is not an opt-in.
#[test]
fn os7d_harness_opt_in_lists_the_blocks_with_a_true_key() {
    let config = ThreadYaml::parse(
        "version: 1\nharness:\n  acme: {warm: true, mode: fast}\n  idle: {warm: false}\n",
    )
    .unwrap();
    let opt_in = config.harness_opt_in();
    assert_eq!(opt_in.get("acme"), Some(&true));
    assert!(!opt_in.contains_key("idle"));
    assert!(
        ThreadYaml::parse("version: 1\n")
            .unwrap()
            .harness_opt_in()
            .is_empty()
    );
}

//! Content validation of an extracted plugin tree (PL6 plan section 3, task T2).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::{Path, PathBuf};

use wrapt_plugin_sdk::content::{self, CommandKind, ContentRefusal, Validated, limits};
use wrapt_plugin_sdk::manifest::{self, Manifest};
use wrapt_plugin_sdk::refusal::Refusal;

fn fixture(kind: &str, name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/content")
        .join(kind)
        .join(name)
}

fn read_manifest(dir: &Path) -> Manifest {
    manifest::read(dir.join("wrapt-plugin.json")).unwrap()
}

fn run(dir: &Path) -> Result<Validated, Vec<ContentRefusal>> {
    content::validate_tree(&read_manifest(dir), dir)
}

fn codes(r: &Result<Validated, Vec<ContentRefusal>>) -> Vec<&'static str> {
    match r {
        Ok(_) => vec![],
        Err(e) => e.iter().map(|x| x.code).collect(),
    }
}

/// A tree in a temporary directory with the given manifest content block and kind.
fn tree(kind: &str, content: &str) -> (tempfile::TempDir, Manifest) {
    let dir = tempfile::tempdir().unwrap();
    let text = format!(
        r#"{{"plugin":{{"id":"t-pack","name":"T","version":"1.0.0","kind":"{kind}","tier":"content","license":"MIT"}},
        "compat":{{"wrapt":">=1","plugin_api":"1"}},"content":{content}}}"#
    );
    let m = manifest::parse(&text).unwrap();
    (dir, m)
}

fn write(dir: &Path, rel: &str, text: &str) {
    let p = dir.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, text).unwrap();
}

const SKILL: &str = "---\nname: x\ndescription: d\n---\nbody\n";

#[test]
fn the_good_tree_validates_and_returns_every_piece() {
    let dir = fixture("good", "harness-all");
    let v = run(&dir).unwrap();
    assert_eq!(v.skills.len(), 1);
    let s = &v.skills[0];
    assert_eq!(s.name, "review");
    assert_eq!(s.description, "Review a change the Acme way.");
    assert_eq!(
        s.files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(),
        ["SKILL.md", "refs/notes.md"]
    );
    assert_eq!(s.digest.len(), 64);
    assert_eq!(v.agent_config.len(), 1);
    assert_eq!(v.agent_config[0].path, "agents/CONTEXT.md");
    let settings = v.settings.as_ref().unwrap();
    assert_eq!(settings.path, "agents/managed-settings.json");
    assert_eq!(settings.value["env"]["ACME_MODE"], "thread");
    assert_eq!(v.tokens.len(), 1);
    assert_eq!(v.tokens[0].declarations.len(), 3);
    assert_eq!(
        v.tokens[0].declarations[0],
        ("--bg".into(), "#ffffff".into())
    );
    // Block hook plus two files.
    assert_eq!(v.hooks.len(), 3);
    // Block server plus one file server.
    assert_eq!(v.mcp_servers.len(), 2);
    assert_eq!(v.templates.len(), 1);
    assert_eq!(v.templates[0].path, "templates/notes/meeting.json");
    assert_eq!(v.loop_templates.len(), 1);
    assert_eq!(v.loop_templates[0].path, "templates/loops/triage.toml");
    assert!(v.loop_templates[0].source.contains("id = \"triage\""));
    assert!(v.harness.is_some());
}

#[test]
fn the_skill_digest_is_stable() {
    let dir = fixture("good", "harness-all");
    let a = run(&dir).unwrap().skills[0].digest.clone();
    let b = run(&dir).unwrap().skills[0].digest.clone();
    assert_eq!(a, b);
}

#[test]
fn executable_commands_cover_every_source() {
    let v = run(&fixture("good", "harness-all")).unwrap();
    let cmds = content::executable_commands(&v);
    let find = |k: CommandKind, needle: &str| {
        cmds.iter()
            .filter(|c| c.kind == k && c.command.contains(needle))
            .count()
    };
    assert_eq!(find(CommandKind::Hook, "acme-hook stop"), 1); // block
    assert_eq!(find(CommandKind::Hook, "acme-hook start"), 1); // toml file
    assert_eq!(find(CommandKind::Hook, "acme-hook notify"), 1); // json file
    assert_eq!(find(CommandKind::Hook, "acme-guard check"), 1); // settings fragment
    assert_eq!(find(CommandKind::McpServer, "acme-mcp serve"), 1);
    assert_eq!(find(CommandKind::Step, "acme setup --quiet"), 1);
    assert_eq!(cmds.len(), 6, "{cmds:?}");
    // The url server is not a command, a builtin step is not either.
    let origins: Vec<&str> = cmds.iter().map(|c| c.origin.as_str()).collect();
    assert!(origins.contains(&"agents/managed-settings.json"));
    assert!(origins.contains(&"hooks/more.json"));
    assert!(origins.contains(&"wrapt-plugin.json"));
    // Deterministic order.
    assert_eq!(cmds, content::executable_commands(&v));
}

#[test]
fn commands_are_compared_exactly_and_a_newline_is_not_a_space() {
    let (dir, m) = tree("harness", r#"{"hooks":["h/*"]}"#);
    write(
        dir.path(),
        "h/a.json",
        r#"{"hooks":[{"event":"Stop","command":"true # note printf x"},{"event":"SessionStart","command":"true # note\nprintf x"},{"event":"Notification","command":"run  it\tnow"}]}"#,
    );
    let v = content::validate_tree(&m, dir.path()).unwrap();
    let cmds = content::executable_commands(&v);
    let get = |id: &str| {
        cmds.iter()
            .find(|c| c.id == id)
            .map(|c| c.command.clone())
            .unwrap()
    };
    assert_eq!(get("Stop"), "true # note printf x");
    assert_eq!(get("SessionStart"), "true # note\nprintf x");
    assert_ne!(get("Stop"), get("SessionStart"));
    assert_eq!(get("Notification"), "run  it\tnow");
}

#[test]
fn bad_fixtures_are_refused_with_their_code() {
    let table: &[(&str, &str)] = &[
        ("skill-bad-key", "content_invalid"),
        ("skill-name-mismatch", "content_invalid"),
        ("skill-no-skill-md", "content_invalid"),
        ("skill-no-description", "content_invalid"),
        ("tokens-url", "content_invalid"),
        ("tokens-import", "content_invalid"),
        ("tokens-nested", "content_invalid"),
        ("tokens-expression", "content_invalid"),
        ("tokens-property", "content_invalid"),
        ("agent-settings-key", "content_invalid"),
        ("agent-settings-event", "harness_command_not_allowed"),
        ("agent-settings-secret", "harness_secret_literal"),
        ("agent-config-binary", "content_invalid"),
        ("agent-config-ext", "content_invalid"),
        ("hooks-event", "harness_command_not_allowed"),
        ("hooks-unknown-key", "content_invalid"),
        ("hooks-bad-syntax", "content_invalid"),
        ("mcp-both", "content_invalid"),
        ("mcp-secret", "harness_secret_literal"),
        ("template-bad-toml", "content_invalid"),
        ("template-bad-json", "content_invalid"),
        ("template-loop-json", "content_invalid"),
        ("glob-dotdot", "content_unsafe_path"),
        ("glob-absolute", "content_unsafe_path"),
        ("glob-nothing", "content_invalid"),
    ];
    let on_disk = fs::read_dir(fixture("bad", "")).unwrap().count();
    assert_eq!(on_disk, table.len(), "every bad fixture is in the table");
    for (name, code) in table {
        let r = run(&fixture("bad", name));
        let c = codes(&r);
        assert_eq!(c, [*code], "bad/{name}: {r:?}");
        let e = &r.unwrap_err()[0];
        assert!(!e.reason.is_empty(), "bad/{name}");
        assert!(
            !e.path.starts_with('/'),
            "bad/{name}: path is plugin-relative"
        );
    }
}

#[test]
fn a_refusal_names_the_file_and_the_pointer() {
    let r = run(&fixture("bad", "hooks-event")).unwrap_err();
    assert_eq!(r[0].path, "hooks/a.toml");
    assert_eq!(r[0].pointer, "/hooks/0/event");
    let r = run(&fixture("bad", "mcp-both")).unwrap_err();
    assert_eq!(r[0].path, "mcp/a.json");
    assert_eq!(r[0].pointer, "/servers/0");
    let r = run(&fixture("bad", "tokens-url")).unwrap_err();
    assert_eq!(r[0].path, "tokens/a.css");
    assert_eq!(r[0].pointer, "line:1");
    let r = run(&fixture("bad", "glob-dotdot")).unwrap_err();
    assert_eq!(r[0].path, "wrapt-plugin.json");
    assert_eq!(r[0].pointer, "/content/tokens/0");
}

#[test]
fn several_problems_are_all_reported() {
    let (dir, m) = tree("skin", r#"{"tokens":["t/*.css"]}"#);
    write(dir.path(), "t/a.css", "--a: url(x);\n");
    write(dir.path(), "t/b.css", "@import 'x';\n");
    let e = content::validate_tree(&m, dir.path()).unwrap_err();
    assert_eq!(e.len(), 2);
    let refusal = Refusal::from_content(e);
    assert_eq!(refusal.code(), "content_invalid");
}

#[cfg(unix)]
#[test]
fn symlinks_are_refused() {
    let (dir, m) = tree("skin", r#"{"tokens":["t/*.css"]}"#);
    write(dir.path(), "real.css", "--a: 1;\n");
    fs::create_dir_all(dir.path().join("t")).unwrap();
    std::os::unix::fs::symlink(dir.path().join("real.css"), dir.path().join("t/a.css")).unwrap();
    let e = content::validate_tree(&m, dir.path()).unwrap_err();
    assert_eq!(e[0].code, "content_unsafe_path");

    // A symlinked skill folder and a link inside a skill folder.
    let (dir, m) = tree("skill-pack", r#"{"skills":["skills/*"]}"#);
    write(dir.path(), "elsewhere/SKILL.md", SKILL);
    fs::create_dir_all(dir.path().join("skills")).unwrap();
    std::os::unix::fs::symlink(dir.path().join("elsewhere"), dir.path().join("skills/x")).unwrap();
    let e = content::validate_tree(&m, dir.path()).unwrap_err();
    assert_eq!(e[0].code, "content_unsafe_path");

    let (dir, m) = tree("skill-pack", r#"{"skills":["skills/*"]}"#);
    write(dir.path(), "skills/x/SKILL.md", SKILL);
    std::os::unix::fs::symlink("/etc/passwd", dir.path().join("skills/x/pw")).unwrap();
    let e = content::validate_tree(&m, dir.path()).unwrap_err();
    assert_eq!(e[0].code, "content_unsafe_path");
}

#[test]
fn size_and_count_limits_are_enforced() {
    // A skill file over 128 KiB.
    let (dir, m) = tree("skill-pack", r#"{"skills":["skills/*"]}"#);
    write(dir.path(), "skills/x/SKILL.md", SKILL);
    write(
        dir.path(),
        "skills/x/big.txt",
        &"a".repeat(limits::MAX_FILE + 1),
    );
    assert_eq!(
        codes(&content::validate_tree(&m, dir.path())),
        ["content_too_large"]
    );

    // SKILL.md over 64 KiB.
    let (dir, m) = tree("skill-pack", r#"{"skills":["skills/*"]}"#);
    write(
        dir.path(),
        "skills/x/SKILL.md",
        &format!("{SKILL}{}", "a".repeat(limits::MAX_SKILL_MD)),
    );
    assert_eq!(
        codes(&content::validate_tree(&m, dir.path())),
        ["content_too_large"]
    );

    // 31 files in one skill.
    let (dir, m) = tree("skill-pack", r#"{"skills":["skills/*"]}"#);
    write(dir.path(), "skills/x/SKILL.md", SKILL);
    for i in 0..limits::MAX_FILES {
        write(dir.path(), &format!("skills/x/f{i}.txt"), "a");
    }
    assert_eq!(
        codes(&content::validate_tree(&m, dir.path())),
        ["content_too_large"]
    );

    // Total over 384 KiB with every file under 128 KiB.
    let (dir, m) = tree("skill-pack", r#"{"skills":["skills/*"]}"#);
    write(dir.path(), "skills/x/SKILL.md", SKILL);
    for i in 0..4 {
        write(
            dir.path(),
            &format!("skills/x/f{i}.txt"),
            &"a".repeat(100 * 1024),
        );
    }
    assert_eq!(
        codes(&content::validate_tree(&m, dir.path())),
        ["content_too_large"]
    );

    // Agent config over 64 KiB.
    let (dir, m) = tree("harness", r#"{"agent_config":["a/*"]}"#);
    write(dir.path(), "a/C.md", &"a".repeat(64 * 1024 + 1));
    assert_eq!(
        codes(&content::validate_tree(&m, dir.path())),
        ["content_too_large"]
    );

    // Too many matched files overall.
    let (dir, m) = tree("template-pack", r#"{"templates":["t/*.json"]}"#);
    for i in 0..=limits::MAX_CONTENT_FILES {
        write(dir.path(), &format!("t/{i}.json"), "{}");
    }
    assert_eq!(
        codes(&content::validate_tree(&m, dir.path())),
        ["content_too_large"]
    );
}

#[test]
fn a_skill_folder_nested_too_deep_is_refused() {
    let (dir, m) = tree("skill-pack", r#"{"skills":["skills/*"]}"#);
    write(dir.path(), "skills/x/SKILL.md", SKILL);
    write(dir.path(), "skills/x/a/b/c/d/e.txt", "x"); // five folders below the skill root
    assert_eq!(
        codes(&content::validate_tree(&m, dir.path())),
        ["content_invalid"]
    );
    let (dir, m) = tree("skill-pack", r#"{"skills":["skills/*"]}"#);
    write(dir.path(), "skills/x/SKILL.md", SKILL);
    write(dir.path(), "skills/x/a/b/c/e.txt", "x"); // path depth 4
    content::validate_tree(&m, dir.path()).unwrap();
}

#[test]
fn a_skill_folder_name_must_be_a_valid_skill_name() {
    let (dir, m) = tree("skill-pack", r#"{"skills":["skills/*"]}"#);
    write(
        dir.path(),
        "skills/Bad_Name/SKILL.md",
        &SKILL.replace("x", "Bad_Name"),
    );
    assert_eq!(
        codes(&content::validate_tree(&m, dir.path())),
        ["content_invalid"]
    );
}

#[test]
fn a_skill_description_has_at_most_1024_characters() {
    let (dir, m) = tree("skill-pack", r#"{"skills":["skills/*"]}"#);
    let md = format!("---\nname: x\ndescription: {}\n---\n", "d".repeat(1025));
    write(dir.path(), "skills/x/SKILL.md", &md);
    assert_eq!(
        codes(&content::validate_tree(&m, dir.path())),
        ["content_invalid"]
    );
}

#[test]
fn a_content_plugin_with_no_content_block_is_empty_and_valid() {
    let dir = tempfile::tempdir().unwrap();
    let m = manifest::parse(
        r#"{"plugin":{"id":"t","name":"T","version":"1.0.0","kind":"harness","tier":"content","license":"MIT"},
        "compat":{"wrapt":">=1","plugin_api":"1"}}"#,
    )
    .unwrap();
    let v = content::validate_tree(&m, dir.path()).unwrap();
    assert!(v.skills.is_empty() && v.harness.is_none());
    assert!(content::executable_commands(&v).is_empty());
}

#[test]
fn only_content_tier_plugins_are_validated() {
    let dir = tempfile::tempdir().unwrap();
    let m = manifest::parse(
        r#"{"plugin":{"id":"t","name":"T","version":"1.0.0","kind":"module","tier":"native","license":"MIT"},
        "compat":{"wrapt":">=1","plugin_api":"1"}}"#,
    )
    .unwrap();
    assert_eq!(
        codes(&content::validate_tree(&m, dir.path())),
        ["content_invalid"]
    );
}

#[test]
fn harness_tools_are_checked_again_on_a_hand_built_manifest() {
    let mut m = read_manifest(&fixture("good", "harness-all"));
    m.harness.as_mut().unwrap().tools[0].sha256 = "abc".into();
    let e = content::validate_tree(&m, &fixture("good", "harness-all")).unwrap_err();
    assert_eq!(e[0].code, "content_invalid");
    assert_eq!(e[0].pointer, "/harness/tools/0/sha256");
    let mut m = read_manifest(&fixture("good", "harness-all"));
    m.harness.as_mut().unwrap().tools[0].url = "http://x.example/a".into();
    assert!(content::validate_tree(&m, &fixture("good", "harness-all")).is_err());
}

#[test]
fn a_file_hook_that_repeats_a_block_hook_is_a_duplicate() {
    let (dir, m) = tree("harness", r#"{"hooks":["h/*"]}"#);
    write(
        dir.path(),
        "h/a.json",
        r#"{"hooks":[{"event":"Stop","command":"x"},{"event":"Stop","command":"x"}]}"#,
    );
    assert_eq!(
        codes(&content::validate_tree(&m, dir.path())),
        ["harness_duplicate_id"]
    );
}

// ---- the skill format limits equal the two other copies ----

fn parse_consts(path: &str) -> std::collections::BTreeMap<String, u64> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let text = fs::read_to_string(root.join(path)).unwrap();
    let mut out = std::collections::BTreeMap::new();
    for line in text.lines() {
        let line = line.trim();
        let line = line.strip_prefix("pub(crate) ").unwrap_or(line);
        let Some(rest) = line.strip_prefix("const ") else {
            continue;
        };
        let Some((name, rhs)) = rest.split_once(": usize = ") else {
            continue;
        };
        let expr = rhs.trim_end_matches(';').trim();
        let value = expr
            .split('*')
            .map(|p| p.trim().parse::<u64>().unwrap())
            .product();
        out.insert(name.to_owned(), value);
    }
    out
}

fn parse_allowed_keys(path: &str) -> Vec<String> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let text = fs::read_to_string(root.join(path)).unwrap();
    let start = text.find("const ALLOWED_KEYS").unwrap();
    let end = start + text[start..].find("];").unwrap();
    text[start..end]
        .split('"')
        .skip(1)
        .step_by(2)
        .map(str::to_owned)
        .collect()
}

#[test]
fn the_skill_limits_equal_the_threads_and_threadd_copies() {
    let sdk: std::collections::BTreeMap<String, u64> = [
        ("MAX_NAME", limits::MAX_NAME),
        ("MAX_DESCRIPTION", limits::MAX_DESCRIPTION),
        ("MAX_SKILL_MD", limits::MAX_SKILL_MD),
        ("MAX_FILE", limits::MAX_FILE),
        ("MAX_FILES", limits::MAX_FILES),
        ("MAX_TOTAL", limits::MAX_TOTAL),
        ("MAX_DEPTH", limits::MAX_DEPTH),
        ("MAX_PATH", limits::MAX_PATH),
        ("MAX_SEGMENT", limits::MAX_SEGMENT),
        ("MAX_FRONTMATTER", limits::MAX_FRONTMATTER),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v as u64))
    .collect();
    for path in [
        "crates/modules/threads/impl/src/skills_format.rs",
        "crates/sandbox/threadd/src/skill_format.rs",
    ] {
        let theirs = parse_consts(path);
        for (name, value) in &sdk {
            assert_eq!(theirs.get(name), Some(value), "{name} in {path}");
        }
        let keys = parse_allowed_keys(path);
        assert_eq!(keys, limits::ALLOWED_KEYS, "ALLOWED_KEYS in {path}");
    }
}

#[test]
fn agent_config_has_an_aggregate_cap_per_plugin() {
    // Each file is within the 64 KiB cap; together they pass 192 KiB, so the thread binding
    // that carries them could never be delivered.
    let (dir, m) = tree("harness", r#"{"agent_config":["a/*"]}"#);
    for i in 0..4 {
        write(dir.path(), &format!("a/C{i}.md"), &"a".repeat(60 * 1024));
    }
    let refusals = content::validate_tree(&m, dir.path()).unwrap_err();
    assert_eq!(
        refusals.iter().map(|r| r.code).collect::<Vec<_>>(),
        ["content_too_large"]
    );
    assert!(refusals[0].reason.contains("192 KiB"), "{refusals:?}");
    // Three of them (180 KiB) are fine.
    let (dir, m) = tree("harness", r#"{"agent_config":["a/*"]}"#);
    for i in 0..3 {
        write(dir.path(), &format!("a/C{i}.md"), &"a".repeat(60 * 1024));
    }
    assert!(content::validate_tree(&m, dir.path()).is_ok());
}

#[test]
fn enabled_tools_reach_the_validated_mcp_piece_and_are_rechecked() {
    let mut m = read_manifest(&fixture("good", "harness-all"));
    let h = m.harness.as_mut().unwrap();
    h.mcp_servers[0].enabled_tools = vec!["whoami".into(), "list_x".into()];
    let v = content::validate_tree(&m, &fixture("good", "harness-all")).unwrap();
    let e = v
        .mcp_servers
        .iter()
        .find(|e| e.server.id == m.harness.as_ref().unwrap().mcp_servers[0].id)
        .unwrap();
    assert_eq!(e.server.enabled_tools, vec!["whoami", "list_x"]);
    let mut bad = m.clone();
    bad.harness.as_mut().unwrap().mcp_servers[0].enabled_tools = vec!["a b".into()];
    assert!(content::validate_tree(&bad, &fixture("good", "harness-all")).is_err());
}

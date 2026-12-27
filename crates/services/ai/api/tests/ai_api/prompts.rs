#![allow(clippy::unwrap_used)]

use std::fs;

use sha2::{Digest, Sha256};
use tempfile::TempDir;
use wrapt_ai_api::prompts::{PromptSet, PromptSource, verify_lock};

const SOURCE: &str = "A fictional prompt for northstar.example.\n";
const PATH: &str = "tasks/summarize/v1.md.j2";

fn line(source: &str) -> String {
    format!("{PATH} sha256={:x}", Sha256::digest(source.as_bytes()))
}

fn fixture() -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("prompts/tasks/summarize")).unwrap();
    fs::write(dir.path().join("prompts").join(PATH), SOURCE).unwrap();
    fs::write(dir.path().join("prompts.lock"), line(SOURCE)).unwrap();
    dir
}

#[test]
fn a_good_lock_is_accepted_without_parsing_frontmatter_or_templates() {
    let dir = fixture();
    assert_eq!(verify_lock(dir.path()), Ok(()));
    fs::write(
        dir.path().join("prompts/README.md"),
        "Not a versioned prompt",
    )
    .unwrap();
    assert_eq!(verify_lock(dir.path()), Ok(()));
}

#[test]
fn a_changed_prompt_requires_a_new_immutable_version() {
    let dir = fixture();
    fs::write(
        dir.path().join("prompts").join(PATH),
        "Changed fictional prompt",
    )
    .unwrap();
    let errors = verify_lock(dir.path()).unwrap_err();
    assert!(
        errors
            .iter()
            .any(|error| error.contains(PATH)
                && error.contains("versions are immutable: add v<N+1>"))
    );
}

#[test]
fn an_unlocked_prompt_prints_the_exact_line_to_add() {
    let dir = fixture();
    fs::write(dir.path().join("prompts.lock"), "").unwrap();
    assert_eq!(verify_lock(dir.path()), Err(vec![line(SOURCE)]));
}

#[test]
fn a_line_without_a_file_is_reported() {
    let dir = fixture();
    fs::remove_file(dir.path().join("prompts").join(PATH)).unwrap();
    let errors = verify_lock(dir.path()).unwrap_err();
    assert!(
        errors
            .iter()
            .any(|error| error.contains(PATH) && error.contains("missing file"))
    );
}

#[test]
fn lock_lines_accept_crlf_and_trailing_whitespace_but_file_bytes_are_exact() {
    let dir = fixture();
    fs::write(
        dir.path().join("prompts.lock"),
        format!("{}  \t\r\n\r\n", line(SOURCE)),
    )
    .unwrap();
    assert_eq!(verify_lock(dir.path()), Ok(()));
    fs::write(
        dir.path().join("prompts").join(PATH),
        SOURCE.replace('\n', "\r\n"),
    )
    .unwrap();
    assert!(verify_lock(dir.path()).is_err());
}

fn embedded(lock: String, source: &'static str) -> PromptSet {
    PromptSet {
        lock: Box::leak(lock.into_boxed_str()),
        sources: Box::leak(vec![PromptSource { path: PATH, source }].into_boxed_slice()),
    }
}

#[test]
fn embedded_sources_are_checked_with_the_same_lock_rules() {
    assert_eq!(embedded(line(SOURCE), SOURCE).verify(), Ok(()));
    assert!(
        embedded(line(SOURCE), "Changed")
            .verify()
            .unwrap_err()
            .iter()
            .any(|error| error.contains("versions are immutable"))
    );
    assert_eq!(
        embedded(String::new(), SOURCE).verify(),
        Err(vec![line(SOURCE)])
    );
    let lock: &'static str = Box::leak(line(SOURCE).into_boxed_str());
    assert!(
        PromptSet { lock, sources: &[] }
            .verify()
            .unwrap_err()
            .iter()
            .any(|error| error.contains("missing file"))
    );
}

#[test]
fn malformed_and_duplicate_lock_entries_cannot_silently_unlock_a_version() {
    for bad_lock in [
        format!("{}\n{}", line(SOURCE), line(SOURCE)),
        format!("{PATH} sha256=bad"),
        format!("{} unexpected", line(SOURCE)),
        format!("../{PATH} sha256={:x}", Sha256::digest(SOURCE)),
        format!("/{PATH} sha256={:x}", Sha256::digest(SOURCE)),
    ] {
        let dir = fixture();
        fs::write(dir.path().join("prompts.lock"), &bad_lock).unwrap();
        assert!(verify_lock(dir.path()).is_err(), "{bad_lock}");
        assert!(embedded(bad_lock, SOURCE).verify().is_err());
    }
}

#[test]
fn duplicate_embedded_sources_and_missing_lock_are_errors() {
    let sources: &'static [PromptSource] = Box::leak(
        vec![
            PromptSource {
                path: PATH,
                source: SOURCE,
            },
            PromptSource {
                path: PATH,
                source: SOURCE,
            },
        ]
        .into_boxed_slice(),
    );
    let lock: &'static str = Box::leak(line(SOURCE).into_boxed_str());
    assert!(PromptSet { lock, sources }.verify().is_err());
    let dir = fixture();
    fs::remove_file(dir.path().join("prompts.lock")).unwrap();
    assert!(verify_lock(dir.path()).is_err());
}

#[test]
fn an_empty_prompt_set_and_empty_prompt_directory_are_valid() {
    assert_eq!(
        PromptSet {
            lock: "",
            sources: &[]
        }
        .verify(),
        Ok(())
    );
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("prompts")).unwrap();
    fs::write(dir.path().join("prompts.lock"), "").unwrap();
    assert_eq!(verify_lock(dir.path()), Ok(()));
}

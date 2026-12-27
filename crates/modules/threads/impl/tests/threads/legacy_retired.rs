//! PJ8f and PJ8g: the Threads code does not name the legacy project tables (`threads.project`,
//! `project_repo`, `project_skill`); PJ8g dropped them, privacy handlers included.

use std::path::{Path, PathBuf};

use wrapt_privacy_api::{
    EraseMode, LegalHolds, PrivacyCtx, PrivacyHandler, SubjectIdentifiers, SubjectKind,
};
use wrapt_threads::ThreadsPrivacy;

use super::loop_runs::{RUN, spec, start};
use super::support::*;

fn sources(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            sources(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

fn word_char(c: Option<char>) -> bool {
    c.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Whether `text` names the whole table `table` (`threads.project` is not `threads.project_skillset`
/// and is not an event type such as `threads.project.created`).
fn names_table(text: &str, table: &str) -> bool {
    text.match_indices(table).any(|(at, _)| {
        let before = text[..at].chars().next_back();
        let rest = &text[at + table.len()..];
        let after = rest.chars().next();
        let event = after == Some('.') && rest[1..].chars().next().is_some_and(char::is_alphabetic);
        !word_char(before) && !word_char(after) && !event
    })
}

#[test]
fn no_threads_code_reads_the_legacy_project_tables_or_serves_the_legacy_trait() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    sources(&root.join("src"), &mut files);
    sources(&root.join("../api/src"), &mut files);
    assert!(files.len() > 20, "the scan found {} files", files.len());
    let mut found = Vec::new();
    for file in files {
        let text = std::fs::read_to_string(&file).unwrap();
        let name = file.file_name().unwrap().to_string_lossy().into_owned();
        for word in [
            "merge_pending",
            "MigrationPending",
            "ProjectsMoved",
            "trait ProjectsService",
            "impl ProjectsService for",
            "impl wrapt_threads_api::ProjectsService for",
            "wrapt_threads_api::ProjectsService",
        ] {
            if text.contains(word) {
                found.push(format!("{name}: {word}"));
            }
        }
        for table in [
            "threads.project_repo",
            "threads.project_skill",
            "threads.project",
        ] {
            if names_table(&text, table) {
                found.push(format!("{name}: {table}"));
            }
        }
    }
    assert!(found.is_empty(), "{found:#?}");
}

#[test]
fn the_table_name_check_is_word_bounded() {
    assert!(names_table("FROM threads.project p", "threads.project"));
    assert!(names_table("threads.project_repo", "threads.project_repo"));
    assert!(!names_table(
        "threads.project_skillset",
        "threads.project_skill"
    ));
    assert!(!names_table(
        "threads.project_skillset_setting",
        "threads.project"
    ));
    assert!(!names_table(
        "\"threads.project.created\"",
        "threads.project"
    ));
}

#[tokio::test]
async fn creation_and_loop_runs_never_wait_and_adoption_follows_the_grants_marker_only() {
    let fx = Fx::new().await;
    fx.service
        .create(&fx.cx(member(1)), start_input("no merge to wait for"))
        .await
        .unwrap();
    start(&fx, spec(RUN)).await;
    let report = wrapt_threads::adoption::module_adoption(fx.deps.clone());
    assert!(!report.project_adopted().await.unwrap());
    wrapt_threads::grants::bind_live_grants(&fx.deps)
        .await
        .unwrap();
    assert!(report.project_adopted().await.unwrap());
}

#[tokio::test]
async fn privacy_find_and_erase_report_no_legacy_project_store() {
    let fx = Fx::new().await;
    fx.start("Talk to Rowan Vale").await;
    let mut subject = SubjectIdentifiers::new(SubjectKind::Staff);
    subject.user_ids = vec![user(1).as_uuid()];
    subject.names = vec!["Rowan Vale".to_owned()];
    let subject = subject.normalized();
    let handler = ThreadsPrivacy::new(fx.deps.clone());
    let cx = PrivacyCtx::system("threads", fx.clock.clone(), LegalHolds::empty(), None);
    let found = handler.find(&cx, &subject).await.unwrap();
    assert!(
        found
            .iter()
            .all(|f| !f.store.starts_with("threads.project")),
        "{found:?}"
    );
    assert!(found.iter().any(|f| f.store == "threads.thread"));
    let report = handler
        .erase(&cx, &subject, EraseMode::Pseudonymize)
        .await
        .unwrap();
    assert!(
        report
            .entries
            .iter()
            .all(|e| !e.store.starts_with("threads.project")),
        "{report:?}"
    );
}

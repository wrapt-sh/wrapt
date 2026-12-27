//! Mail as a removable plugin (PL7, ADR-0115): structure tests of the purge fence. Fictional
//! data only. The behaviour tests are in the app's `mail_plugin_states.rs`.

/// Every `Tx::begin(` in the module's sources, outside the fence itself, is either followed by a
/// fence call in the same function or annotated `// fence-ok: <why>` (a read, a privacy
/// transaction that marks itself exempt, a test seam). A write path that bypassed the fence shows
/// up here.
#[test]
fn every_pool_transaction_in_the_module_passes_through_the_fence_or_says_why_not() {
    fn files(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                files(&path, out);
            } else if path.extension().is_some_and(|e| e == "rs") {
                out.push(path);
            }
        }
    }
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut all = Vec::new();
    files(&root, &mut all);
    let mut bad = Vec::new();
    let mut seen_fence = false;
    for path in all {
        let name = path
            .strip_prefix(&root)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        if name == "fence.rs" {
            seen_fence = true;
            continue;
        }
        let text = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        let tests_from = lines
            .iter()
            .position(|l| l.trim() == "#[cfg(test)]")
            .unwrap_or(lines.len());
        for (i, line) in lines.iter().enumerate().take(tests_from) {
            let code = line.split("//").next().unwrap_or("");
            let begins = code.contains("Tx::begin(") || code.contains("Tx::begin_with(");
            if !begins || code.trim_start().starts_with("use ") || code.contains("fn ") {
                continue;
            }
            let before = lines[i.saturating_sub(4)..=i].join("\n");
            let after = lines[i..lines.len().min(i + 14)].join("\n");
            if before.contains("fence-ok:") || after.contains("fence::") {
                continue;
            }
            bad.push(format!("{name}:{}", i + 1));
        }
    }
    assert!(seen_fence, "the module has a fence.rs");
    assert!(
        bad.is_empty(),
        "these transactions neither pass through the fence nor say why not: {bad:#?}"
    );
}

/// The purge deletes every table of the schema but the fence: a new table cannot be forgotten.
#[tokio::test]
async fn the_purge_delete_order_lists_every_table_but_the_fence() {
    let fx = crate::support::Fx::new().await;
    let mut tables: Vec<String> = sqlx::query_scalar(
        "SELECT table_name::text FROM information_schema.tables WHERE table_schema = 'outreach' \
         AND table_name NOT LIKE '\\_%' AND table_name <> 'purge_fence'",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    tables.sort();
    let mut listed: Vec<String> = wrapt_outreach::DELETE_ORDER
        .iter()
        .map(|t| (*t).to_owned())
        .collect();
    listed.sort();
    assert_eq!(tables, listed);
}

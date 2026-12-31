//! The arch rule `own-role`: a module opens transactions only with the role of its own schema.
//!
//! A module that runs as a program of its own has one database login with one role. A transaction
//! that switches to the role of another crate works inside the app and fails there. What a module
//! needs from another schema, the owner of that schema offers as a function (in the module's own
//! transaction, or in one the owner opens itself).
//!
//! The rule reads the sources of `crates/modules/*/impl/src`, without `#[cfg(test)]` items.

use std::path::Path;
use std::str::FromStr;

use proc_macro2::{Delimiter, TokenStream, TokenTree};

use crate::metadata::Workspace;
use crate::migrations::cfg_test_item_end;

/// A place that may take another role, with the reason.
#[derive(Debug, Clone, Copy)]
pub struct RoleException {
    /// The file, relative to the workspace root.
    pub file: &'static str,
    /// The finding it allows, as the rule prints it.
    pub finding: &'static str,
    pub reason: &'static str,
}

/// The exceptions that stay. Only parts that stay in the core may be here.
pub const ROLE_EXCEPTIONS: &[RoleException] = &[
    RoleException {
        file: "crates/modules/threads/impl/src/sweeps.rs",
        finding: "begin_bounded(..)",
        reason: "Threads drops its own old partitions, which only the owner of the tables can do",
    },
    RoleException {
        file: "crates/modules/threads/impl/src/sweeps.rs",
        finding: "SET LOCAL ROLE harness_migrator",
        reason: "Threads drops its own old partitions, which only the owner of the tables can do",
    },
];

/// The exceptions of modules that move out of the server later. Each one must be gone before its
/// module moves: a program of its own has no other role. The check prints them as notes.
pub const EXCEPTIONS_UNTIL_THE_MOVE: &[RoleException] = &[RoleException {
    file: "crates/modules/directory/impl/src/backfill.rs",
    finding: "Tx::begin(.., source.schema.clone(), ..)",
    reason: "The backfill creates a record for the plugin whose data it comes from, in that \
             plugin's role. The composition root hands over the schema",
}];

/// What the rule found.
#[derive(Debug, Default)]
pub(crate) struct Found {
    /// The violations.
    pub errors: Vec<String>,
    /// The uses of [`EXCEPTIONS_UNTIL_THE_MOVE`].
    pub notes: Vec<String>,
}

/// The violations and notes of the workspace.
pub(crate) fn check(ws: &Workspace) -> Found {
    let mut out = Found::default();
    let mut files = Vec::new();
    module_sources(&ws.root, &mut files);
    for (module, rel) in files {
        let Ok(text) = std::fs::read_to_string(ws.root.join(&rel)) else {
            continue;
        };
        for finding in findings(&module, &text) {
            let listed = |list: &'static [RoleException]| {
                list.iter().find(|e| e.file == rel && e.finding == finding)
            };
            if listed(ROLE_EXCEPTIONS).is_some() {
                continue;
            }
            if let Some(exception) = listed(EXCEPTIONS_UNTIL_THE_MOVE) {
                out.notes.push(format!(
                    "note: {rel}: {finding} (arch rule own-role) must be gone before the module \
                     {module} becomes a program of its own. {}.",
                    exception.reason
                ));
                continue;
            }
            out.errors.push(format!(
                "error: {rel}: {finding} (arch rule own-role). A module opens transactions only \
                 with its own SCHEMA. Call a function of the crate that owns the other schema, in \
                 your own transaction or in one it opens itself."
            ));
        }
    }
    out
}

/// The module and path of every source file of a module's implementation.
fn module_sources(root: &Path, out: &mut Vec<(String, String)>) {
    let Ok(modules) = std::fs::read_dir(root.join("crates/modules")) else {
        return;
    };
    let mut modules: Vec<_> = modules.flatten().map(|m| m.path()).collect();
    modules.sort();
    for dir in modules {
        let Some(module) = dir.file_name().map(|n| n.to_string_lossy().into_owned()) else {
            continue;
        };
        let mut files = Vec::new();
        crate::arch_check::production_sources(root, &dir.join("impl/src"), &mut files);
        out.extend(files.into_iter().map(|f| (module.clone(), f)));
    }
}

/// What `text`, a source file of `module`, does against the rule. A file that is not Rust has no
/// findings: the compiler reports it.
fn findings(module: &str, text: &str) -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(stream) = TokenStream::from_str(text) {
        walk(module, stream, &mut out);
    }
    out
}

fn is_punct(t: Option<&TokenTree>, c: char) -> bool {
    matches!(t, Some(TokenTree::Punct(p)) if p.as_char() == c)
}

/// The path that starts at `tts[i]` (`wrapt_graph::SCHEMA`), and the index after it.
fn path_at(tts: &[TokenTree], i: usize) -> Option<(Vec<String>, usize)> {
    let TokenTree::Ident(first) = tts.get(i)? else {
        return None;
    };
    let mut path = vec![first.to_string()];
    let mut j = i + 1;
    while is_punct(tts.get(j), ':')
        && is_punct(tts.get(j + 1), ':')
        && let Some(TokenTree::Ident(next)) = tts.get(j + 2)
    {
        path.push(next.to_string());
        j += 3;
    }
    Some((path, j))
}

/// The second argument of a call, without spaces.
fn second_argument(args: &TokenStream) -> String {
    let mut commas = 0;
    let mut out = String::new();
    for t in args.clone() {
        if matches!(&t, TokenTree::Punct(p) if p.as_char() == ',') {
            commas += 1;
        } else if commas == 1 {
            out.extend(t.to_string().split_whitespace());
        }
    }
    out
}

fn is_own_schema(argument: &str) -> bool {
    matches!(
        argument,
        "SCHEMA" | "crate::SCHEMA" | "super::SCHEMA" | "SCHEMA.clone()"
    )
}

/// Whether a crate belongs to `module`, such as `wrapt_revenue_clickhouse` to `revenue`: its
/// `SCHEMA` is not another crate's.
fn is_of_module(krate: &str, module: &str) -> bool {
    krate
        .strip_prefix("wrapt_")
        .and_then(|rest| rest.strip_prefix(module))
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('_'))
}

fn walk(module: &str, stream: TokenStream, out: &mut Vec<String>) {
    let tts: Vec<TokenTree> = stream.into_iter().collect();
    let mut i = 0;
    while i < tts.len() {
        if let Some(end) = cfg_test_item_end(&tts, i) {
            i = end;
            continue;
        }
        match &tts[i] {
            TokenTree::Group(g) => walk(module, g.stream(), out),
            TokenTree::Literal(l) => {
                if let Some(role) = role_in(&l.to_string()) {
                    out.push(format!("SET LOCAL ROLE {role}"));
                }
            }
            TokenTree::Ident(id) if id == "use" => {
                let end = statement_end(&tts, i);
                let krate = tts.get(i + 1).map(ToString::to_string).unwrap_or_default();
                if krate.starts_with("wrapt_")
                    && !is_of_module(&krate, module)
                    && names_schema(&tts[i + 1..end])
                {
                    out.push(format!("use of {krate}::SCHEMA"));
                }
                i = end;
                continue;
            }
            // `pub const SCHEMA: Schema = Schema::new("tasks");`
            TokenTree::Ident(id)
                if id == "const"
                    && matches!(tts.get(i + 1), Some(TokenTree::Ident(n)) if n == "SCHEMA") =>
            {
                i = statement_end(&tts, i);
                continue;
            }
            TokenTree::Ident(_) => {
                if let Some((path, end)) = path_at(&tts, i) {
                    let call = match tts.get(end) {
                        Some(TokenTree::Group(g)) if g.delimiter() == Delimiter::Parenthesis => {
                            Some(g.stream())
                        }
                        _ => None,
                    };
                    name(module, &path, call.as_ref(), out);
                    i = end;
                    continue;
                }
            }
            TokenTree::Punct(_) => {}
        }
        i += 1;
    }
}

/// The findings of one path, with its arguments when it is a call.
fn name(module: &str, path: &[String], call: Option<&TokenStream>, out: &mut Vec<String>) {
    let last = path.last().map_or("", String::as_str);
    let owner = path.len().checked_sub(2).map_or("", |i| path[i].as_str());
    if last == "SCHEMA" {
        if path[0].starts_with("wrapt_") && !is_of_module(&path[0], module) {
            out.push(path.join("::"));
        }
        return;
    }
    let Some(args) = call else { return };
    match (owner, last) {
        ("Tx", "begin" | "begin_with") => {
            let schema = second_argument(args);
            if !is_own_schema(&schema) && !schema.ends_with("::SCHEMA") {
                out.push(format!("Tx::{last}(.., {schema}, ..)"));
            }
        }
        // A module may have a function of the same name that takes no schema, only the context.
        (_, "retry_tx" | "retry_tx_with") => {
            let schema = second_argument(args);
            if !is_own_schema(&schema) && !schema.ends_with("::SCHEMA") && !schema.ends_with("cx") {
                out.push(format!("{last}(.., {schema}, ..)"));
            }
        }
        (_, "begin_bounded") => out.push("begin_bounded(..)".to_owned()),
        ("Schema", "new" | "parse") => out.push(format!("Schema::{last}{}", brief(args))),
        _ => {}
    }
}

fn brief(args: &TokenStream) -> String {
    format!(
        "({})",
        args.to_string().split_whitespace().collect::<String>()
    )
}

/// The index after the next `;`.
fn statement_end(tts: &[TokenTree], from: usize) -> usize {
    (from..tts.len())
        .find(|i| is_punct(tts.get(*i), ';'))
        .map_or(tts.len(), |i| i + 1)
}

/// Whether an import names `SCHEMA`, at any depth of its braces.
fn names_schema(tts: &[TokenTree]) -> bool {
    tts.iter().any(|t| match t {
        TokenTree::Ident(id) => id == "SCHEMA",
        TokenTree::Group(g) => names_schema(&g.stream().into_iter().collect::<Vec<_>>()),
        _ => false,
    })
}

/// The role that a text switches to by name.
fn role_in(literal: &str) -> Option<String> {
    let at = literal.find("ROLE harness_")? + "ROLE ".len();
    literal[..at].contains("SET ").then(|| {
        literal[at..]
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect()
    })
}

#[cfg(test)]
mod tests {
    use super::findings;

    #[test]
    fn the_own_schema_is_fine() {
        let text = r#"
            use crate::SCHEMA;
            use wrapt_db::{Schema, Tx, retry_tx};
            pub const SCHEMA: Schema = Schema::new("tasks");
            async fn f(db: &Db, cx: &Ctx) {
                let mut tx = Tx::begin(db, SCHEMA, cx).await?;
                let mut tx = Tx::begin_with(db, crate::SCHEMA, cx, TxOptions::default()).await?;
                retry_tx(db, SCHEMA, cx, RetryPolicy::default(), |tx| Box::pin(work(tx))).await?;
                fence::retry_tx(db, &acx, |tx| Box::pin(work(tx))).await?;
            }
            // Tx::begin(db, wrapt_graph::SCHEMA, cx)
            #[cfg(test)]
            mod tests { fn f() { Tx::begin(db, wrapt_graph::SCHEMA, cx); } }
        "#;
        assert_eq!(findings("tasks", text), Vec::<String>::new());
    }

    #[test]
    fn another_crates_schema_is_found_however_it_is_written() {
        for (text, want) in [
            (
                "fn f() { Tx::begin(db, wrapt_graph::SCHEMA, cx).await }",
                "wrapt_graph::SCHEMA",
            ),
            (
                "fn f() { let s = if graph { wrapt_graph::SCHEMA } else { SCHEMA }; }",
                "wrapt_graph::SCHEMA",
            ),
            (
                "use wrapt_identity::{Identity, SCHEMA as IDENTITY};",
                "use of wrapt_identity::SCHEMA",
            ),
            (
                "fn f() { wrapt_db::Tx::begin(db, schema.clone(), cx).await }",
                "Tx::begin(.., schema.clone(), ..)",
            ),
            (
                "fn f() { retry_tx(db, IDENTITY, cx, policy, |tx| work(tx)).await }",
                "retry_tx(.., IDENTITY, ..)",
            ),
            (
                r#"fn f() { let s = Schema::new("graph"); }"#,
                r#"Schema::new("graph")"#,
            ),
            (
                r#"fn f() { sqlx::query("SET LOCAL ROLE harness_graph").execute(c) }"#,
                "SET LOCAL ROLE harness_graph",
            ),
            (
                "fn f() { begin_bounded(pool, timeout).await }",
                "begin_bounded(..)",
            ),
        ] {
            assert_eq!(findings("tasks", text), vec![want.to_owned()], "{text}");
        }
    }

    #[test]
    fn a_crate_of_the_same_module_may_have_a_schema() {
        let text = "use wrapt_revenue_clickhouse::{PURGE_TABLES, SCHEMA as CLICKHOUSE};";
        assert_eq!(findings("revenue", text), Vec::<String>::new());
        assert_eq!(findings("web", text).len(), 1);
    }
}

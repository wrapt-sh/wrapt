//! Lint of ClickHouse schema crates (DT2 plan, D8).
//!
//! A crate directory with a `clickhouse.toml` is a ClickHouse schema crate: its `migrations/`
//! hold ClickHouse SQL, not Postgres, so the Postgres tooling skips them and this lint reads them.

use std::fs;

use crate::metadata::Workspace;

const CONFIG: &str = "clickhouse.toml";

/// One ClickHouse schema crate, loaded into memory.
#[derive(Debug, Clone, Default)]
pub struct SchemaCrate {
    /// Package name.
    pub name: String,
    /// Directory relative to the workspace root.
    pub dir: String,
    /// `owner` of `clickhouse.toml`.
    pub owner: String,
    /// `databases` of `clickhouse.toml`.
    pub databases: Vec<String>,
    /// `ledger` of `clickhouse.toml`.
    pub ledger: String,
    /// `read_contract` of `clickhouse.toml`.
    pub read_contract: Vec<String>,
    /// The text of `src/lib.rs`.
    pub lib_rs: String,
    /// `(file name, text)` of every file in `migrations/`, sorted by name.
    pub files: Vec<(String, String)>,
}

/// Load every ClickHouse schema crate of the workspace; problems are returned as messages.
///
/// # Errors
/// Returns the messages for unreadable or malformed `clickhouse.toml` files.
pub fn load(ws: &Workspace) -> Result<Vec<SchemaCrate>, Vec<String>> {
    let mut crates = Vec::new();
    let mut problems = Vec::new();
    for m in &ws.members {
        let dir = ws.root.join(&m.dir);
        let toml_path = dir.join(CONFIG);
        if !toml_path.is_file() {
            continue;
        }
        let rel = format!("{}/{CONFIG}", m.dir);
        let text = match fs::read_to_string(&toml_path) {
            Ok(t) => t,
            Err(e) => {
                problems.push(format!("error: {rel}: cannot read: {e}"));
                continue;
            }
        };
        match parse_config(&text) {
            Ok(cfg) => {
                let mut files = Vec::new();
                for entry in fs::read_dir(dir.join("migrations"))
                    .into_iter()
                    .flatten()
                    .flatten()
                {
                    if entry.file_type().is_ok_and(|t| t.is_file()) {
                        let name = entry.file_name().to_string_lossy().into_owned();
                        let body = fs::read_to_string(entry.path()).unwrap_or_default();
                        files.push((name, body));
                    }
                }
                files.sort();
                crates.push(SchemaCrate {
                    name: m.name.clone(),
                    dir: m.dir.clone(),
                    owner: cfg.0,
                    databases: cfg.1,
                    ledger: cfg.2,
                    read_contract: cfg.3,
                    lib_rs: fs::read_to_string(dir.join("src/lib.rs")).unwrap_or_default(),
                    files,
                });
            }
            Err(msgs) => problems.extend(msgs.into_iter().map(|e| format!("error: {rel}: {e}"))),
        }
    }
    if problems.is_empty() {
        Ok(crates)
    } else {
        Err(problems)
    }
}

type Config = (String, Vec<String>, String, Vec<String>);

fn parse_config(text: &str) -> Result<Config, Vec<String>> {
    let table: toml::Table = text
        .parse()
        .map_err(|e| vec![format!("invalid TOML: {e}")])?;
    let mut problems = Vec::new();
    for key in table.keys() {
        if !["owner", "databases", "ledger", "read_contract"].contains(&key.as_str()) {
            problems.push(format!(
                "unknown key {key}; allowed: owner, databases, ledger, read_contract"
            ));
        }
    }
    let string = |k: &str, problems: &mut Vec<String>| {
        table
            .get(k)
            .and_then(toml::Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| {
                problems.push(format!("{k} must be a string"));
                String::new()
            })
    };
    let list = |k: &str, problems: &mut Vec<String>| {
        table
            .get(k)
            .and_then(toml::Value::as_array)
            .and_then(|a| {
                a.iter()
                    .map(|v| v.as_str().map(str::to_owned))
                    .collect::<Option<Vec<_>>>()
            })
            .unwrap_or_else(|| {
                problems.push(format!("{k} must be an array of strings"));
                Vec::new()
            })
    };
    let owner = string("owner", &mut problems);
    let ledger = string("ledger", &mut problems);
    let databases = list("databases", &mut problems);
    let read_contract = list("read_contract", &mut problems);
    if problems.is_empty() {
        Ok((owner, databases, ledger, read_contract))
    } else {
        Err(problems)
    }
}

/// Load and lint the workspace's ClickHouse schema crates.
#[must_use]
pub fn check(ws: &Workspace) -> Vec<String> {
    match load(ws) {
        Ok(crates) => check_crates(&crates),
        Err(problems) => problems,
    }
}

// ---- tokens ----

#[derive(Debug, Clone, PartialEq, Eq)]
enum Tok {
    Word(String),
    Place(String),
    BadPlace(String),
    Str(String),
    /// A double-quoted or backtick-quoted identifier whose body contains `${`.
    QuotedPlace(String),
    Punct(char),
}

fn is_ident(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn valid_placeholder(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c == '_')
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// Comment-aware, string-aware tokens of a file, split into non-empty statements on `;`.
fn statements(sql: &str) -> Vec<Vec<Tok>> {
    let chars: Vec<char> = sql.chars().collect();
    let mut out = Vec::new();
    let mut cur: Vec<Tok> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        match c {
            ';' => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
                i += 1;
            }
            '#' => {
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
            }
            '-' if next == Some('-') => {
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
            }
            '/' if next == Some('*') => {
                i += 2;
                while i < chars.len() && !(chars[i] == '*' && chars.get(i + 1) == Some(&'/')) {
                    i += 1;
                }
                i += 2;
            }
            '\'' | '"' | '`' => {
                let mut body = String::new();
                i += 1;
                while i < chars.len() {
                    if chars[i] == '\\' && i + 1 < chars.len() {
                        body.push(chars[i]);
                        body.push(chars[i + 1]);
                        i += 2;
                    } else if chars[i] == c {
                        if chars.get(i + 1) == Some(&c) {
                            body.push(c);
                            i += 2;
                        } else {
                            i += 1;
                            break;
                        }
                    } else {
                        body.push(chars[i]);
                        i += 1;
                    }
                }
                cur.push(if c == '\'' {
                    Tok::Str(body)
                } else if body.contains("${") {
                    Tok::QuotedPlace(body)
                } else {
                    Tok::Word(body)
                });
            }
            '$' if next == Some('{') => {
                let rest: String = chars[i..].iter().collect();
                if let Some(end) = rest.find('}') {
                    let name = &rest[2..end];
                    cur.push(if valid_placeholder(name) {
                        Tok::Place(name.to_owned())
                    } else {
                        Tok::BadPlace(rest[..=end].to_owned())
                    });
                    i += rest[..=end].chars().count();
                } else {
                    cur.push(Tok::BadPlace(rest));
                    i = chars.len();
                }
            }
            c if is_ident(c) => {
                let mut w = String::new();
                while i < chars.len() && is_ident(chars[i]) {
                    w.push(chars[i]);
                    i += 1;
                }
                cur.push(Tok::Word(w));
            }
            c if c.is_whitespace() => i += 1,
            c => {
                cur.push(Tok::Punct(c));
                i += 1;
            }
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn word_is(t: Option<&Tok>, w: &str) -> bool {
    matches!(t, Some(Tok::Word(x)) if x.eq_ignore_ascii_case(w))
}

/// Token indices where a name that the statement writes or alters starts.
fn targets(t: &[Tok]) -> Result<Vec<usize>, String> {
    let Some(Tok::Word(lead)) = t.first() else {
        return Err("it does not start with a keyword".into());
    };
    let lead = lead.to_ascii_uppercase();
    let skip_words = |mut i: usize, skip: &[&str]| {
        while skip.iter().any(|w| word_is(t.get(i), w)) {
            i += 1;
        }
        i
    };
    // Skips `IF [NOT] EXISTS`.
    let skip_if = |i: usize| skip_words(i, &["IF", "NOT", "EXISTS"]);
    let names_after = |mut i: usize| {
        let mut out = vec![i];
        while matches!(t.get(i + 1), Some(Tok::Punct('.'))) && t.get(i + 2).is_some() {
            i += 2;
        }
        // `a.b, c.d`
        while matches!(t.get(i + 1), Some(Tok::Punct(','))) {
            i += 2;
            out.push(i);
            while matches!(t.get(i + 1), Some(Tok::Punct('.'))) && t.get(i + 2).is_some() {
                i += 2;
            }
        }
        out
    };
    let no_target_kinds = [
        "USER", "ROLE", "QUOTA", "PROFILE", "FUNCTION", "SETTINGS", "NAMED",
    ];
    let named_kinds = ["DATABASE", "TABLE", "VIEW", "DICTIONARY"];
    match lead.as_str() {
        "CREATE" | "ALTER" | "DROP" | "DETACH" | "ATTACH" => {
            let i = skip_words(
                1,
                &[
                    "OR",
                    "REPLACE",
                    "TEMPORARY",
                    "MATERIALIZED",
                    "LIVE",
                    "WINDOW",
                    "REFRESHABLE",
                ],
            );
            let Some(Tok::Word(kind)) = t.get(i) else {
                return Err(format!("{lead} without an object kind"));
            };
            let kind = kind.to_ascii_uppercase();
            if kind == "ROW" || kind == "POLICY" {
                // `[ROW] POLICY name [ON CLUSTER c] ON [db.]table [, name ON ...]`: every
                // `ON <table>` (not `ON CLUSTER`) names a table whose access changes.
                let mut out = Vec::new();
                let mut depth = 0i32;
                for (j, tok) in t.iter().enumerate().skip(i) {
                    match tok {
                        Tok::Punct('(') => depth += 1,
                        Tok::Punct(')') => depth -= 1,
                        Tok::Word(w)
                            if depth == 0
                                && w.eq_ignore_ascii_case("ON")
                                && !word_is(t.get(j + 1), "CLUSTER") =>
                        {
                            out.push(j + 1);
                        }
                        _ => {}
                    }
                }
                if out.is_empty() {
                    return Err("ROW POLICY without ON <table>".into());
                }
                return Ok(out);
            }
            if no_target_kinds.contains(&kind.as_str()) {
                return Ok(Vec::new());
            }
            if !named_kinds.contains(&kind.as_str()) {
                return Err(format!(
                    "{lead} {kind} is not a known ClickHouse object kind"
                ));
            }
            let mut out = names_after(skip_if(i + 1));
            // `CREATE MATERIALIZED VIEW … TO <target>` and `ALTER … MOVE PARTITION … TO TABLE <t>`.
            let mut depth = 0i32;
            for (j, tok) in t.iter().enumerate().skip(i + 2) {
                match tok {
                    Tok::Punct('(') => depth += 1,
                    Tok::Punct(')') => depth -= 1,
                    Tok::Word(w)
                        if depth == 0 && w.eq_ignore_ascii_case("AS") && lead == "CREATE" =>
                    {
                        break;
                    }
                    Tok::Word(w) if depth == 0 && w.eq_ignore_ascii_case("TO") => {
                        let k = if word_is(t.get(j + 1), "TABLE") {
                            j + 2
                        } else {
                            j + 1
                        };
                        out.push(k);
                    }
                    _ => {}
                }
            }
            Ok(out)
        }
        "TRUNCATE" => Ok(names_after(skip_if(skip_words(
            1,
            &["TABLE", "ALL", "TABLES", "FROM"],
        )))),
        "OPTIMIZE" => Ok(names_after(skip_words(1, &["TABLE"]))),
        "INSERT" => {
            let i = skip_words(1, &["INTO", "TABLE"]);
            if word_is(t.get(i), "FUNCTION") {
                Ok(Vec::new())
            } else {
                Ok(names_after(i))
            }
        }
        "DELETE" => Ok(names_after(skip_words(1, &["FROM"]))),
        "UPDATE" => Ok(vec![1]),
        "RENAME" | "EXCHANGE" | "SYSTEM" => Ok(t
            .iter()
            .enumerate()
            .filter(|(_, tok)| matches!(tok, Tok::Place(_)))
            .map(|(j, _)| j)
            .collect()),
        "GRANT" | "REVOKE" => {
            let mut depth = 0i32;
            for (j, tok) in t.iter().enumerate() {
                match tok {
                    Tok::Punct('(') => depth += 1,
                    Tok::Punct(')') => depth -= 1,
                    Tok::Word(w) if depth == 0 && w.eq_ignore_ascii_case("ON") => {
                        return Ok(vec![j + 1]);
                    }
                    _ => {}
                }
            }
            Ok(Vec::new())
        }
        "SELECT" | "WITH" | "SHOW" | "DESCRIBE" | "DESC" | "EXISTS" | "EXPLAIN" | "SET" | "USE"
        | "CHECK" => Ok(Vec::new()),
        _ => Err(format!(
            "cannot classify a statement that starts with {lead}"
        )),
    }
}

/// One `${db}[.object]` occurrence.
struct Reference {
    db: String,
    object: Option<String>,
    is_target: bool,
}

fn refs_in_string(body: &str, bad: &mut Vec<String>) -> Vec<Reference> {
    let mut out = Vec::new();
    let mut rest = body;
    while let Some(pos) = rest.find("${") {
        let after = &rest[pos + 2..];
        let Some(end) = after.find('}') else {
            bad.push(rest[pos..].to_owned());
            break;
        };
        let name = &after[..end];
        if valid_placeholder(name) {
            let tail = &after[end + 1..];
            let object = tail.strip_prefix('.').map(|t| {
                t.chars()
                    .take_while(|c| is_ident(*c) || *c == '*')
                    .collect::<String>()
            });
            out.push(Reference {
                db: name.to_owned(),
                object: object.filter(|o| !o.is_empty()),
                is_target: false,
            });
        } else {
            bad.push(format!("${{{name}}}"));
        }
        rest = &after[end + 1..];
    }
    out
}

/// Literal `<declared db>.` occurrences inside a string body.
fn literal_in_string(body: &str, dbs: &[&str]) -> Option<String> {
    for db in dbs {
        let mut from = 0;
        while let Some(p) = body[from..].find(db) {
            let at = from + p;
            let before = body[..at].chars().next_back();
            let after = body[at + db.len()..].chars().next();
            if after == Some('.')
                && !before.is_some_and(|c| is_ident(c) || c == '.' || c == '$' || c == '{')
            {
                return Some((*db).to_owned());
            }
            from = at + db.len();
        }
    }
    None
}

fn migration_name_ok(name: &str) -> bool {
    crate::migrations::valid_migration_name(name)
}

fn included_files(lib_rs: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = lib_rs;
    while let Some(p) = rest.find("include_str!") {
        rest = &rest[p + "include_str!".len()..];
        if let Some(q) = rest.find('"') {
            let body = &rest[q + 1..];
            if let Some(e) = body.find('"') {
                out.push(body[..e].to_owned());
            }
        }
    }
    out
}

/// Run the lint over loaded crates.
#[must_use]
pub fn check_crates(crates: &[SchemaCrate]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    // Rule c: one declaring crate per database.
    let mut owner_of: Vec<(&str, usize)> = Vec::new();
    for (ci, c) in crates.iter().enumerate() {
        for db in &c.databases {
            if let Some((_, other)) = owner_of.iter().find(|(d, _)| d == db) {
                out.push(format!(
                    "error: {}/{CONFIG}: database {db} is declared by {} and by {}. A database has \
                     exactly one owning ClickHouse schema crate; remove it from one of them.",
                    c.dir, crates[*other].name, c.name
                ));
            } else {
                owner_of.push((db, ci));
            }
        }
        if !c.databases.contains(&c.ledger) {
            out.push(format!(
                "error: {}/{CONFIG}: ledger {} is not one of the crate's databases. Set it to one \
                 of {:?}.",
                c.dir, c.ledger, c.databases
            ));
        }
        for entry in &c.read_contract {
            let db = entry.split('.').next().unwrap_or_default();
            if entry.split('.').count() != 2 || !c.databases.iter().any(|d| d == db) {
                out.push(format!(
                    "error: {}/{CONFIG}: read_contract entry {entry:?} must be <own database>.<object>.",
                    c.dir
                ));
            }
        }
    }
    let declared: Vec<&str> = owner_of.iter().map(|(d, _)| *d).collect();

    for (ci, c) in crates.iter().enumerate() {
        let included = included_files(&c.lib_rs);
        for (file, text) in &c.files {
            let at = format!("{}/migrations/{file}", c.dir);
            // Rule a.
            if !migration_name_ok(file) {
                out.push(format!(
                    "error: {at}: the file name must match ^\\d{{14}}_[a-z0-9_]+\\.sql$ \
                     (YYYYMMDDHHMMSS_name.sql). Rename it."
                ));
            }
            if !included
                .iter()
                .any(|p| p.ends_with(&format!("migrations/{file}")))
            {
                out.push(format!(
                    "error: {at}: {file} is not embedded. Add `include_str!(\"../migrations/{file}\")` \
                     to the migration list in {}/src/lib.rs.",
                    c.dir
                ));
            }
            for (n, stmt) in statements(text).iter().enumerate() {
                lint_statement(&mut out, crates, ci, &declared, &owner_of, &at, n + 1, stmt);
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

#[allow(clippy::too_many_arguments)]
fn lint_statement(
    out: &mut Vec<String>,
    crates: &[SchemaCrate],
    ci: usize,
    declared: &[&str],
    owner_of: &[(&str, usize)],
    at: &str,
    n: usize,
    stmt: &[Tok],
) {
    let here = format!("error: {at}: statement {n}");
    let me = &crates[ci];
    let target_idx = match targets(stmt) {
        Ok(t) => t,
        Err(e) => {
            out.push(format!(
                "{here}: {e}. Use a statement the ClickHouse lint knows (see xtask/src/clickhouse_lint.rs)."
            ));
            Vec::new()
        }
    };
    // Rule g.
    if matches!(stmt.first(), Some(Tok::Word(w)) if w.eq_ignore_ascii_case("CREATE")) {
        let ok = (0..stmt.len()).any(|j| {
            (word_is(stmt.get(j), "IF")
                && word_is(stmt.get(j + 1), "NOT")
                && word_is(stmt.get(j + 2), "EXISTS"))
                || (word_is(stmt.get(j), "OR") && word_is(stmt.get(j + 1), "REPLACE"))
        });
        if !ok {
            out.push(format!(
                "{here}: CREATE without IF NOT EXISTS or OR REPLACE. Migrations must be \
                 re-runnable; add IF NOT EXISTS."
            ));
        }
    }
    let mut bad: Vec<String> = Vec::new();
    let mut refs: Vec<Reference> = Vec::new();
    for (j, tok) in stmt.iter().enumerate() {
        match tok {
            Tok::Place(db) => {
                let object = match (stmt.get(j + 1), stmt.get(j + 2)) {
                    (Some(Tok::Punct('.')), Some(Tok::Word(o))) => Some(o.clone()),
                    (Some(Tok::Punct('.')), Some(Tok::Punct('*'))) => Some("*".to_owned()),
                    _ => None,
                };
                refs.push(Reference {
                    db: db.clone(),
                    object,
                    is_target: target_idx.contains(&j),
                });
            }
            Tok::BadPlace(text) => bad.push(text.clone()),
            Tok::QuotedPlace(body) => out.push(format!(
                "{here}: placeholder inside a quoted identifier \"{body}\": write ${{db}} \
                 unquoted, e.g. ${{analytics}}.events"
            )),
            Tok::Str(body) => {
                refs.extend(refs_in_string(body, &mut bad));
                // Rule f in strings.
                if let Some(db) = literal_in_string(body, declared) {
                    out.push(format!(
                        "{here}: literal database reference {db}. in a string. Write ${{{db}}}.<object> \
                         so tests can isolate databases."
                    ));
                }
                if j > 0 && word_is(stmt.get(j - 1), "DB") && declared.contains(&body.as_str()) {
                    out.push(format!(
                        "{here}: literal database name '{body}' after DB. Write '${{{body}}}'."
                    ));
                }
            }
            Tok::Word(w) => {
                // Rule f in code.
                if declared.contains(&w.as_str())
                    && matches!(stmt.get(j + 1), Some(Tok::Punct('.')))
                    && !matches!(
                        j.checked_sub(1).and_then(|p| stmt.get(p)),
                        Some(Tok::Punct('.'))
                    )
                {
                    out.push(format!(
                        "{here}: literal database reference {w}. Write ${{{w}}}.<object> so tests \
                         can isolate databases."
                    ));
                }
            }
            Tok::Punct(_) => {}
        }
    }
    for text in bad {
        out.push(format!(
            "{here}: unknown placeholder {text}. Placeholders are ${{name}} with a database \
             declared by a ClickHouse schema crate."
        ));
    }
    // Targets that are not a placeholder reference.
    for &j in &target_idx {
        if !matches!(stmt.get(j), Some(Tok::Place(_))) {
            out.push(format!(
                "{here}: a writing or DDL statement must name its target as ${{<own database>}}.<object>; \
                 literal or unqualified targets are refused."
            ));
        }
    }
    for r in refs {
        let shown = match &r.object {
            Some(o) => format!("${{{}}}.{o}", r.db),
            None => format!("${{{}}}", r.db),
        };
        let Some((_, owner)) = owner_of.iter().find(|(d, _)| *d == r.db) else {
            out.push(format!(
                "{here}: unknown placeholder ${{{}}}. Placeholders are ${{name}} with a database \
                 declared by a ClickHouse schema crate.",
                r.db
            ));
            continue;
        };
        if *owner == ci {
            continue;
        }
        let foreign = &crates[*owner];
        if r.is_target {
            out.push(format!(
                "{here}: {} may write only to its own databases ({}), but this statement writes \
                 or alters {shown}, owned by {}. Read-contract objects are read-only for other \
                 owners; ask the owner for a migration.",
                me.name,
                me.databases.join(", "),
                foreign.name
            ));
        } else {
            let allowed = r
                .object
                .as_ref()
                .is_some_and(|o| foreign.read_contract.contains(&format!("{}.{o}", r.db)));
            if !allowed {
                out.push(format!(
                    "{here}: {shown} is owned by {} and is not in its read_contract. Ask the \
                     owner to list it in {}/{CONFIG}, or read something else.",
                    foreign.name, foreign.dir
                ));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OWN_LIB: &str =
        "pub const A: &str = include_str!(\"../migrations/20261027100000_a.sql\");\n";

    fn analytics(sql: &str) -> SchemaCrate {
        SchemaCrate {
            name: "wrapt-analytics-clickhouse".into(),
            dir: "crates/modules/analytics/clickhouse".into(),
            owner: "analytics".into(),
            databases: vec!["analytics".into(), "dim".into()],
            ledger: "analytics".into(),
            read_contract: vec!["analytics.experiment_exposures".into()],
            lib_rs: OWN_LIB.into(),
            files: vec![("20261027100000_a.sql".into(), sql.into())],
        }
    }

    fn revenue(sql: &str) -> SchemaCrate {
        SchemaCrate {
            name: "wrapt-revenue-clickhouse".into(),
            dir: "crates/modules/revenue/clickhouse".into(),
            owner: "revenue".into(),
            databases: vec!["revenue".into()],
            ledger: "revenue".into(),
            read_contract: vec![],
            lib_rs: OWN_LIB.into(),
            files: vec![("20261027100000_a.sql".into(), sql.into())],
        }
    }

    fn lint_one(sql: &str) -> Vec<String> {
        check_crates(&[analytics(sql), revenue("SELECT 1")])
    }

    fn lint_revenue(sql: &str) -> Vec<String> {
        check_crates(&[analytics("SELECT 1"), revenue(sql)])
    }

    fn assert_fails(v: &[String], needle: &str) {
        assert!(
            v.iter()
                .any(|l| l.starts_with("error: ") && l.contains(needle)),
            "{needle:?} not in {v:?}"
        );
    }

    #[test]
    fn a_clean_own_migration_passes() {
        let v = lint_one(
            "-- header with analytics.events in a comment\n\
             CREATE TABLE IF NOT EXISTS ${analytics}.t (a UInt8) ENGINE = MergeTree ORDER BY a;\n\
             CREATE USER IF NOT EXISTS harness_dict IDENTIFIED WITH no_password HOST LOCAL;\n\
             GRANT SELECT ON ${analytics}.t TO harness_dict;\n\
             CREATE DICTIONARY IF NOT EXISTS ${analytics}.d (a UInt8) PRIMARY KEY a \
             SOURCE(CLICKHOUSE(QUERY 'SELECT a FROM ${analytics}.t WHERE {condition}' USER 'harness_dict')) \
             LAYOUT(FLAT()) LIFETIME(60);\n\
             CREATE MATERIALIZED VIEW IF NOT EXISTS ${analytics}.mv TO ${analytics}.t AS \
             SELECT dictGetOrDefault('${analytics}.d', 'a', tuple(a), 0) AS a FROM ${analytics}.t;",
        );
        assert_eq!(v, Vec::<String>::new());
    }

    #[test]
    fn another_owner_may_read_a_read_contract_object() {
        let v = lint_revenue(
            "CREATE VIEW IF NOT EXISTS ${revenue}.v AS SELECT * FROM ${analytics}.experiment_exposures AS e \
             INNER JOIN ${revenue}.x ON 1;",
        );
        assert_eq!(v, Vec::<String>::new());
    }

    #[test]
    fn a_foreign_object_outside_the_read_contract_fails() {
        let v = lint_revenue(
            "CREATE VIEW IF NOT EXISTS ${revenue}.v AS SELECT * FROM ${analytics}.events;",
        );
        assert_fails(&v, "read_contract");
    }

    #[test]
    fn a_quoted_placeholder_fails() {
        for sql in [
            "CREATE VIEW IF NOT EXISTS ${revenue}.v AS SELECT * FROM \"${analytics}\".events;",
            "CREATE VIEW IF NOT EXISTS ${revenue}.v AS SELECT * FROM `${analytics}`.events;",
        ] {
            assert_fails(&lint_revenue(sql), "placeholder inside a quoted identifier");
            assert_fails(&lint_one(sql), "placeholder inside a quoted identifier");
        }
    }

    #[test]
    fn a_quoted_plain_name_after_a_placeholder_passes() {
        let v = lint_one(
            "CREATE TABLE IF NOT EXISTS ${analytics}.\"quoted_ok\" (x UInt8) ENGINE = Memory;",
        );
        assert_eq!(v, Vec::<String>::new());
    }

    #[test]
    fn a_row_policy_on_a_read_contract_object_fails() {
        for sql in [
            "CREATE ROW POLICY IF NOT EXISTS p ON ${analytics}.experiment_exposures USING 0 TO ALL",
            "CREATE POLICY IF NOT EXISTS p ON ${analytics}.experiment_exposures USING 0 TO ALL",
            "ALTER ROW POLICY p ON ${analytics}.experiment_exposures USING 1",
            "DROP ROW POLICY IF EXISTS p ON ${analytics}.experiment_exposures",
            "CREATE ROW POLICY IF NOT EXISTS p ON CLUSTER c ON ${analytics}.experiment_exposures USING 0",
            "CREATE ROW POLICY IF NOT EXISTS p1 ON ${revenue}.x, p2 ON ${analytics}.experiment_exposures USING 0",
        ] {
            assert_fails(&lint_revenue(sql), "may write only to its own databases");
        }
    }

    #[test]
    fn a_row_policy_without_on_fails() {
        assert_fails(
            &lint_one("CREATE ROW POLICY IF NOT EXISTS p USING 1"),
            "ROW POLICY without ON",
        );
    }

    #[test]
    fn a_row_policy_on_an_own_table_passes() {
        let v = lint_one("CREATE ROW POLICY IF NOT EXISTS p ON ${analytics}.events USING 1 TO ALL");
        assert_eq!(v, Vec::<String>::new());
    }

    #[test]
    fn altering_a_read_contract_object_fails() {
        let v = lint_revenue(
            "ALTER TABLE ${analytics}.experiment_exposures ADD COLUMN IF NOT EXISTS x UInt8;",
        );
        assert_fails(&v, "statement 1");
        assert_fails(&v, "may write only");
    }

    #[test]
    fn inserting_into_a_read_contract_object_fails() {
        let v = lint_revenue("INSERT INTO ${analytics}.experiment_exposures (uuid) VALUES (1);");
        assert_fails(&v, "may write only");
    }

    #[test]
    fn granting_on_a_read_contract_object_fails() {
        let v = lint_revenue("GRANT SELECT ON ${analytics}.experiment_exposures TO r;");
        assert_fails(&v, "may write only");
    }

    #[test]
    fn a_materialized_view_cannot_target_a_foreign_table() {
        let v = lint_revenue(
            "CREATE MATERIALIZED VIEW IF NOT EXISTS ${revenue}.mv TO ${analytics}.experiment_exposures AS SELECT 1;",
        );
        assert_fails(&v, "may write only");
    }

    #[test]
    fn other_writing_statements_on_foreign_targets_fail() {
        for sql in [
            "DROP TABLE IF EXISTS ${analytics}.experiment_exposures",
            "TRUNCATE TABLE ${analytics}.experiment_exposures",
            "RENAME TABLE ${analytics}.experiment_exposures TO ${revenue}.x",
            "OPTIMIZE TABLE ${analytics}.experiment_exposures FINAL",
            "DELETE FROM ${analytics}.experiment_exposures WHERE 1",
            "UPDATE ${analytics}.experiment_exposures SET phase = 1 WHERE 1",
            "EXCHANGE TABLES ${analytics}.experiment_exposures AND ${revenue}.x",
            "SYSTEM RELOAD DICTIONARY ${analytics}.person_overrides_dict",
            "REVOKE SELECT ON ${analytics}.experiment_exposures FROM r",
            "CREATE TABLE IF NOT EXISTS ${analytics}.new_t (a UInt8) ENGINE = Memory",
            "CREATE DATABASE IF NOT EXISTS ${analytics}",
        ] {
            assert_fails(&lint_revenue(sql), "may write only");
        }
    }

    #[test]
    fn create_without_if_not_exists_fails() {
        let v = lint_one("CREATE TABLE ${analytics}.t (a UInt8) ENGINE = MergeTree ORDER BY a;");
        assert_fails(&v, "IF NOT EXISTS");
        assert_eq!(
            lint_one("CREATE OR REPLACE VIEW ${analytics}.v AS SELECT 1").len(),
            0
        );
    }

    #[test]
    fn a_literal_database_reference_fails() {
        assert_fails(
            &lint_one(
                "CREATE VIEW IF NOT EXISTS ${analytics}.v AS SELECT * FROM analytics.events;",
            ),
            "literal database",
        );
        assert_fails(
            &lint_one(
                "CREATE VIEW IF NOT EXISTS ${analytics}.v AS SELECT dictGet('dim.some_dict', 'a', 1);",
            ),
            "literal database",
        );
        assert_fails(
            &lint_one(
                "CREATE DICTIONARY IF NOT EXISTS ${analytics}.d (a UInt8) PRIMARY KEY a SOURCE(CLICKHOUSE(TABLE 't' DB 'analytics')) LAYOUT(FLAT()) LIFETIME(60)",
            ),
            "literal database",
        );
    }

    #[test]
    fn an_unknown_placeholder_fails() {
        let v = lint_one("CREATE TABLE IF NOT EXISTS ${zzz}.t (a UInt8) ENGINE = Memory;");
        assert_fails(&v, "unknown placeholder ${zzz}");
        assert_fails(
            &lint_one("SELECT dictGet('${zzz}.d', 'a', 1)"),
            "unknown placeholder ${zzz}",
        );
    }

    #[test]
    fn a_database_declared_twice_fails() {
        let mut second = revenue("SELECT 1");
        second.databases = vec!["revenue".into(), "dim".into()];
        let v = check_crates(&[analytics("SELECT 1"), second]);
        assert_fails(&v, "database dim is declared by");
    }

    #[test]
    fn a_badly_named_file_fails() {
        let mut c = analytics("SELECT 1");
        c.files = vec![("2026_bad.sql".into(), "SELECT 1".into())];
        assert_fails(&check_crates(&[c]), "2026_bad.sql");
    }

    #[test]
    fn a_file_missing_from_the_embedded_list_fails() {
        let mut c = analytics("SELECT 1");
        c.files
            .push(("20261027100100_b.sql".into(), "SELECT 1".into()));
        assert_fails(&check_crates(&[c]), "20261027100100_b.sql is not embedded");
    }

    #[test]
    fn an_unclassifiable_statement_fails() {
        assert_fails(&lint_one("FROBNICATE ${analytics}.t"), "cannot classify");
    }
}

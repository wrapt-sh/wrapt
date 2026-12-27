//! `xtask new-migration`: write a migration from the D7 template, and for a crate's first
//! migration also its `sqlx.toml`, its `build.rs` line `cargo:rerun-if-changed=<dir>` (rule 10 of
//! arch-check) and its entry in `migrators.toml` (KR2 plan, section 5.5).

use std::fs;
use std::path::Path;

use anyhow::{Context, Result, bail};
use wrapt_core::time::{Clock, SystemClock, Timestamp};

use crate::arch_check::{Class, classify};
use crate::grants;
use crate::metadata::{self, Member, Workspace};
use crate::migrations::{
    self, Entry, MIGRATORS_PATH, group_of, order_key, schema_problems, sqlx_toml_text, valid_slug,
};
use crate::sql_lint::{NO_TRANSACTION, SQUAWK_ASSUME_LINE, SQUAWK_IGNORE_LINE};

/// Arguments of `new-migration`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewMigration {
    /// The package name of the migrating crate.
    pub package: String,
    /// The schema the crate owns; required when the crate has no `sqlx.toml` yet.
    pub schema: Option<String>,
    /// Write the no-transaction form (one statement, for `CREATE INDEX CONCURRENTLY`).
    pub no_transaction: bool,
    /// The file name slug.
    pub slug: String,
}

/// What a run created.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    /// Paths relative to the workspace root, in the order they were written.
    pub created: Vec<String>,
    /// The three items the crate must export, when this was the crate's first migration.
    pub exports: Option<String>,
}

const HEADER: &str = "# Declared migrator order (ADR-0003, KR2 plan D2): platform crates in ADR-0003\n\
                      # order, then services, then modules, then fixtures. `cargo xtask new-migration`\n\
                      # inserts entries at a valid position; `cargo xtask arch-check` verifies it.\n";

/// The migration timestamp for `ts`: UTC `YYYYMMDDHHMMSS`.
#[must_use]
pub fn format_version(ts: Timestamp) -> String {
    ts.as_jiff().strftime("%Y%m%d%H%M%S").to_string()
}

/// The version for a migration written now (from the system clock).
#[must_use]
pub fn version_now() -> String {
    format_version(SystemClock.now())
}

/// The transactional template: a comment, then the two timeouts (D7).
#[must_use]
pub fn transactional_template(slug: &str, schema: Option<&str>) -> String {
    let qualify = schema.map_or_else(|| "<schema>".to_string(), std::string::ToString::to_string);
    format!(
        "-- {slug}: say what this migration does and why.\n\
         -- Qualify every object with the crate's schema ({qualify}.<name>); see ADR-0003.\n\
         SET lock_timeout = '5s';\n\
         SET statement_timeout = '60s';\n"
    )
}

/// The no-transaction template: the directive at byte 0, the two squawk header comments, a placeholder
/// comment for the single statement, and last a `squawk-ignore prefer-robust-stmts` that must
/// directly precede it (`IF NOT EXISTS` is forbidden on a concurrent index).
#[must_use]
pub fn no_transaction_template(slug: &str, schema: Option<&str>) -> String {
    let qualify = schema.map_or_else(|| "<schema>".to_string(), std::string::ToString::to_string);
    format!(
        "{NO_TRANSACTION}\n\
         {SQUAWK_ASSUME_LINE}\n\
         {SQUAWK_IGNORE_LINE}\n\
         -- {slug}: exactly one statement and no SET; run_all sets the session lock_timeout.\n\
         -- No IF NOT EXISTS on a concurrent index: it would hide an invalid index from a failed build.\n\
         -- Example: CREATE INDEX CONCURRENTLY <name>_idx ON {qualify}.<table> (<column>);\n\
         -- squawk-ignore prefer-robust-stmts\n"
    )
}

fn exports_text(schema: &str) -> String {
    format!(
        "The crate must export these three items (plan 5.1) so wrapt-db can run its migrator:\n\
         \n\
         pub const SCHEMA: Schema = Schema::new(\"{schema}\");\n\
         pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!(\"./migrations\");\n\
         pub fn migrator_spec() -> MigratorSpec {{ MigratorSpec::new(SCHEMA, env!(\"CARGO_PKG_NAME\"), &MIGRATOR) }}"
    )
}

/// The schema named by a crate's `sqlx.toml` (the part of `table-name` before the dot).
fn schema_of_sqlx_toml(path: &Path) -> Option<String> {
    let table: toml::Table = toml::from_str(&fs::read_to_string(path).ok()?).ok()?;
    let name = table.get("migrate")?.get("table-name")?.as_str()?;
    name.split_once('.').map(|(schema, _)| schema.to_string())
}

/// Insert `new` into `text` (the content of `migrators.toml`) at `index` of the entries,
/// keeping the header comments and every other entry as they are.
fn insert_text(text: &str, entry_count: usize, index: usize, new: &Entry) -> Result<String> {
    let mut block = format!(
        "[[migrator]]\nschema = \"{}\"\ncrate = \"{}\"\npath = \"{}\"",
        new.schema, new.krate, new.path
    );
    if new.migrations != migrations::DEFAULT_MIGRATIONS {
        block.push_str(&format!("\nmigrations = \"{}\"", new.migrations));
    }
    if new.privileges != migrations::PRIVILEGES[0] {
        block.push_str(&format!("\nprivileges = \"{}\"", new.privileges));
    }
    let lines: Vec<&str> = text.lines().collect();
    let mut starts: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, l)| l.trim_end() == "[[migrator]]")
        .map(|(i, _)| i)
        .collect();
    if starts.len() != entry_count {
        bail!(
            "{MIGRATORS_PATH} has an unexpected layout ({} [[migrator]] headers for {entry_count} \
             entries); add the entry by hand at the right position",
            starts.len()
        );
    }
    // A comment block directly above an entry belongs to that entry, except the file's first.
    for start in starts.iter_mut().skip(1) {
        while *start > 0 && lines[*start - 1].trim_start().starts_with('#') {
            *start -= 1;
        }
    }
    let preamble_end = starts.first().copied().unwrap_or(lines.len());
    let preamble = lines[..preamble_end].join("\n");
    let mut chunks: Vec<String> = Vec::new();
    for (n, &start) in starts.iter().enumerate() {
        let end = starts.get(n + 1).copied().unwrap_or(lines.len());
        chunks.push(lines[start..end].join("\n").trim_end().to_string());
    }
    chunks.insert(index, block);
    let body = chunks.join("\n\n");
    let preamble = preamble.trim_end();
    Ok(if preamble.is_empty() {
        format!("{body}\n")
    } else {
        format!("{preamble}\n\n{body}\n")
    })
}

fn ensure_version_free(migrations_dir: &Path, version: &str) -> Result<()> {
    let prefix = format!("{version}_");
    let taken = fs::read_dir(migrations_dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .find(|name| name.starts_with(&prefix));
    if let Some(taken) = taken {
        bail!(
            "a migration with version {version} already exists ({taken}); versions are \
             timestamps, so wait a second and run again"
        );
    }
    Ok(())
}

/// Arguments of `new-grants`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewGrants {
    /// The package name of the crate that gets the grants.
    pub package: String,
}

/// The crate a scaffold writes grants for: a service, module or fixture crate with a `sqlx.toml`.
struct Owner<'a> {
    member: &'a metadata::Member,
    crate_dir: std::path::PathBuf,
    schema: String,
}

fn owner_crate<'a>(ws: &'a Workspace, package: &str, command: &str) -> Result<Owner<'a>> {
    let Some(member) = ws.member(package) else {
        bail!(
            "{package} is not a workspace member; pass the package name of a crate (--package wrapt-tasks)"
        );
    };
    let class = classify(&member.dir, &member.name)
        .map_err(|msg| anyhow::anyhow!("{} {msg}", member.name))?;
    if matches!(class, Class::Platform(_)) {
        bail!(
            "{} is a platform crate: platform crates are never granted anything (default \
             privileges cover their own schema); run {command} for a service, module or fixture \
             crate",
            member.name
        );
    }
    if group_of(&class).is_none() {
        bail!(
            "{} is a {} crate and owns no schema; only service impl, module impl and fixture \
             crates get grants",
            member.name,
            class.describe()
        );
    }
    let crate_dir = ws.root.join(&member.dir);
    let sqlx_toml = crate_dir.join("sqlx.toml");
    if !sqlx_toml.is_file() {
        bail!(
            "{} has no sqlx.toml, so its schema is unknown: write its first migration with \
             `cargo xtask new-migration --package {} --schema <schema> <slug>`, then run \
             {command}",
            member.name,
            member.name
        );
    }
    let Some(schema) = schema_of_sqlx_toml(&sqlx_toml) else {
        bail!(
            "{}: sqlx.toml has no [migrate] table-name of the form <schema>._sqlx_migrations; \
             fix it (cargo xtask arch-check explains)",
            member.name
        );
    };
    Ok(Owner {
        member,
        crate_dir,
        schema,
    })
}

/// Write the derived-grants migration of a service, module or fixture crate: the schema
/// `USAGE` grant and one `GRANT` per table entry of every platform `grants.toml`, to
/// `harness_<schema>` (KR4 plan D5). Nothing is written when an argument is wrong.
///
/// # Errors
/// An actionable message for an unknown, platform or schema-less crate, a malformed or
/// missing `grants.toml`, or a version that is taken.
pub fn new_grants(ws: &Workspace, opts: &NewGrants, version: &str) -> Result<Outcome> {
    let Owner {
        member,
        crate_dir,
        schema,
    } = owner_crate(ws, &opts.package, "new-grants")?;
    let classes: std::collections::BTreeMap<&str, Class> = ws
        .members
        .iter()
        .filter_map(|m| Some((m.name.as_str(), classify(&m.dir, &m.name).ok()?)))
        .collect();
    let (files, problems) = grants::load_all(ws, &classes);
    if !problems.is_empty() {
        bail!("{}", problems.join("\n"));
    }
    if files.is_empty() {
        bail!(
            "no platform grants.toml exists (crates/platform/<crate>/grants.toml), so there is \
             nothing to grant"
        );
    }
    ensure_version_free(&crate_dir.join("migrations"), version)?;
    let platforms: Vec<&str> = files
        .iter()
        .filter_map(|f| f.path.split('/').nth(2))
        .collect();
    let slug = format!("{}_grants", platforms.join("_"));
    let sources: Vec<&str> = files.iter().map(|f| f.path.as_str()).collect();
    let mut text = format!(
        "-- {slug}: derived grants from {}.\n\
         -- Written by `cargo xtask new-grants`; arch-check admits only these GRANTs and requires them all.\n\
         SET lock_timeout = '5s';\n\
         SET statement_timeout = '60s';\n\n",
        sources.join(", ")
    );
    for stmt in grants::grant_statements(&files, &format!("harness_{schema}")) {
        text.push_str(&stmt);
        text.push('\n');
    }
    let rel = format!("{}/migrations/{version}_{slug}.sql", member.dir);
    fs::create_dir_all(crate_dir.join("migrations"))
        .with_context(|| format!("creating {}/migrations", member.dir))?;
    let path = ws.root.join(&rel);
    fs::write(&path, text).with_context(|| format!("writing {}", path.display()))?;
    Ok(Outcome {
        created: vec![rel],
        exports: None,
    })
}

/// Arguments of `new-prefix`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewPrefix {
    /// The key prefix, 1 to 4 ASCII capitals.
    pub prefix: String,
    /// The package name of the crate that owns the prefix.
    pub package: String,
}

/// The package that owns the `graph` schema and its key sequences.
const GRAPH_PACKAGE: &str = "wrapt-graph";

/// `version` plus one second, as a migration timestamp.
fn next_version(version: &str) -> Result<String> {
    let at = jiff::civil::DateTime::strptime("%Y%m%d%H%M%S", version)
        .with_context(|| format!("{version} is not a YYYYMMDDHHMMSS timestamp"))?;
    let next = at
        .checked_add(jiff::Span::new().seconds(1))
        .with_context(|| format!("{version} has no successor"))?;
    Ok(next.strftime("%Y%m%d%H%M%S").to_string())
}

fn write_migration(
    ws: &Workspace,
    dir: &str,
    version: &str,
    slug: &str,
    body: &str,
) -> Result<String> {
    let rel = format!("{dir}/migrations/{version}_{slug}.sql");
    fs::create_dir_all(ws.root.join(dir).join("migrations"))
        .with_context(|| format!("creating {dir}/migrations"))?;
    let path = ws.root.join(&rel);
    fs::write(&path, body).with_context(|| format!("writing {}", path.display()))?;
    Ok(rel)
}

/// Register a key prefix: write the `CREATE SEQUENCE` migration into `wrapt-graph` and the
/// `GRANT USAGE ON SEQUENCE` migration into the owning crate, with the statements of
/// `wrapt_core::refs::keyseq` (KR4 plan D5). Graph's file has the earlier version, so its
/// migrator creates the sequence first. Nothing is written when an argument is wrong.
///
/// # Errors
/// An actionable message for a malformed prefix, an unknown, platform or schema-less crate, a
/// workspace without `wrapt-graph`, or a version that is taken.
pub fn new_prefix(ws: &Workspace, opts: &NewPrefix, version: &str) -> Result<Outcome> {
    let prefix = wrapt_core::refs::Prefix::try_new(&opts.prefix).map_err(|_| {
        anyhow::anyhow!(
            "invalid prefix {:?}: a key prefix is 1 to 4 ASCII capital letters (for example TH)",
            opts.prefix
        )
    })?;
    let owner = owner_crate(ws, &opts.package, "new-prefix")?;
    let Some(graph) = ws.member(GRAPH_PACKAGE) else {
        bail!(
            "{GRAPH_PACKAGE} is not a workspace member; the key sequences live in its migrations"
        );
    };
    if !ws.root.join(&graph.dir).join("sqlx.toml").is_file() {
        bail!(
            "{GRAPH_PACKAGE} has no sqlx.toml; write its first migration before registering prefixes"
        );
    }
    let role = format!("harness_{}", owner.schema);
    let grant = wrapt_core::refs::keyseq::grant_usage_sql(prefix, &role)
        .map_err(|e| anyhow::anyhow!("{}: {e}", owner.member.name))?;
    let create = wrapt_core::refs::keyseq::create_sequence_sql(prefix);
    let lower = prefix.as_str().to_ascii_lowercase();
    let grant_version = next_version(version)?;
    ensure_version_free(&ws.root.join(&graph.dir).join("migrations"), version)?;
    ensure_version_free(&owner.crate_dir.join("migrations"), &grant_version)?;
    let header = "SET lock_timeout = '5s';\nSET statement_timeout = '60s';\n\n";
    let graph_slug = format!("prefix_{lower}");
    let graph_body = format!(
        "-- {graph_slug}: the key sequence of prefix {prefix}.\n\
         -- Written by `cargo xtask new-prefix`; allocate_key draws numbers from it.\n{header}{create}\n"
    );
    let grant_slug = format!("grant_key_seq_{lower}");
    let grant_body = format!(
        "-- {grant_slug}: {} may draw numbers of prefix {prefix}.\n\
         -- Written by `cargo xtask new-prefix`; the sequence is created by {GRAPH_PACKAGE}'s {version}_{graph_slug}.\n{header}{grant}\n",
        owner.member.name
    );
    let created = vec![
        write_migration(ws, &graph.dir, version, &graph_slug, &graph_body)?,
        write_migration(
            ws,
            &owner.member.dir,
            &grant_version,
            &grant_slug,
            &grant_body,
        )?,
    ];
    Ok(Outcome {
        created,
        exports: None,
    })
}

/// Run `new-prefix` in the workspace of `manifest_path` and print what was written.
///
/// # Errors
/// See [`new_prefix`].
pub fn run_prefix(manifest_path: Option<&Path>, opts: &NewPrefix) -> Result<i32> {
    let ws = metadata::load(manifest_path)?;
    let outcome = new_prefix(&ws, opts, &version_now())?;
    for path in &outcome.created {
        println!("created {path}");
    }
    println!("\nRun `cargo xtask arch-check` and `cargo xtask squawk`.");
    Ok(0)
}

/// Run `new-grants` in the workspace of `manifest_path` and print what was written.
///
/// # Errors
/// See [`new_grants`].
pub fn run_grants(manifest_path: Option<&Path>, opts: &NewGrants) -> Result<i32> {
    let ws = metadata::load(manifest_path)?;
    let outcome = new_grants(&ws, opts, &version_now())?;
    for path in &outcome.created {
        println!("created {path}");
    }
    println!("\nRun `cargo xtask arch-check` and `cargo xtask squawk`.");
    Ok(0)
}

/// What to do with the crate's build script so it tracks the migrations directory `dir`
/// (rule 10 of arch-check): `None` when it already prints the line, else the path (relative
/// to the workspace root) and the full new text. A missing script is created; the line is
/// inserted right after the `fn main() {` line of an existing one. Nothing is written here.
fn plan_build_script(
    ws: &Workspace,
    member: &Member,
    dir: &str,
) -> Result<Option<(String, String)>> {
    let rel_path = member
        .build_src
        .clone()
        .unwrap_or_else(|| format!("{}/build.rs", member.dir));
    let path = ws.root.join(&rel_path);
    if !path.is_file() {
        return Ok(Some((rel_path, migrations::build_rs_text(dir))));
    }
    let text = fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    let line = migrations::rerun_line(dir);
    let directives = migrations::rerun_directives(&text).map_err(|e| {
        anyhow::anyhow!(
            "{rel_path} does not parse as Rust tokens: {e}; fix it, then run this command again"
        )
    })?;
    if migrations::has_rerun_line(&text, dir).unwrap_or(false) {
        return Ok(None);
    }
    if directives.is_empty() {
        bail!(
            "{rel_path} prints no rerun-if directive, so Cargo reruns it on any change in the \
             package; adding {line} alone would stop that. Add cargo:rerun-if-changed lines for \
             the script's own inputs plus {line}, then run this command again"
        );
    }
    let mut out = String::with_capacity(text.len() + line.len() + 8);
    let mut inserted = false;
    for l in text.split_inclusive('\n') {
        out.push_str(l);
        if !inserted && !l.trim_start().starts_with("//") && l.trim_end().ends_with("fn main() {") {
            if !l.ends_with('\n') {
                out.push('\n');
            }
            out.push_str("    ");
            out.push_str(&line);
            out.push('\n');
            inserted = true;
        }
    }
    if !inserted {
        bail!(
            "{rel_path} has no `fn main() {{` line to add to, so the migrations directory {dir}/ \
             is not tracked (sqlx::migrate! cannot track it on stable Rust). Add {line} to its \
             main by hand, then run this command again"
        );
    }
    Ok(Some((rel_path, out)))
}

/// Write one migration (and, for a first migration, `sqlx.toml` and the `migrators.toml`
/// entry; the crate's `build.rs` is created or given the `cargo:rerun-if-changed=<dir>` line
/// when it lacks it). Nothing is written when an argument is wrong.
///
/// # Errors
/// An actionable message for a bad slug, an unknown or unsuitable crate, a missing or
/// conflicting schema, or a file that exists already.
pub fn new_migration(ws: &Workspace, opts: &NewMigration, version: &str) -> Result<Outcome> {
    if !valid_slug(&opts.slug) {
        bail!(
            "slug must be lowercase letters, digits and underscores (for example add_task_index), \
             got {:?}",
            opts.slug
        );
    }
    let Some(member) = ws.member(&opts.package) else {
        bail!(
            "{} is not a workspace member; pass the package name of a crate (--package wrapt-tasks)",
            opts.package
        );
    };
    let class = classify(&member.dir, &member.name)
        .map_err(|msg| anyhow::anyhow!("{} {msg}", member.name))?;
    let Some(group) = group_of(&class) else {
        bail!(
            "{} is a {} crate and cannot own a schema; only platform, service impl, module impl \
             and fixture crates have migrations",
            member.name,
            class.describe()
        );
    };
    let entries = match migrations::load_entries(&ws.root) {
        Ok(entries) => entries,
        Err(problems) => bail!("{}", problems.join("\n")),
    };
    let listed: &[Entry] = entries.as_deref().unwrap_or(&[]);
    let own: Vec<&Entry> = listed.iter().filter(|e| e.krate == member.name).collect();
    // The default entry is the one whose directory is migrations/ (the schema sqlx.toml names).
    let existing = own
        .iter()
        .copied()
        .find(|e| e.migrations == migrations::DEFAULT_MIGRATIONS);
    let crate_dir = ws.root.join(&member.dir);
    let sqlx_toml = crate_dir.join("sqlx.toml");
    let has_sqlx_toml = sqlx_toml.is_file();

    let known = if has_sqlx_toml {
        schema_of_sqlx_toml(&sqlx_toml)
    } else {
        None
    }
    .or_else(|| existing.map(|e| e.schema.clone()));
    // A crate owning one schema may own a second: `--schema <other>` writes into
    // `migrations-<other>/` and adds the second entry the first time (plan D1).
    let mut dir = migrations::DEFAULT_MIGRATIONS.to_string();
    let mut second_entry = false;
    let schema = match (&opts.schema, known) {
        (Some(given), Some(known)) if *given != known => {
            if existing.is_none() || group != migrations::Group::Platform {
                bail!(
                    "{} owns schema {known} (see its sqlx.toml and migrators.toml); drop \
                     --schema or pass --schema {known} (only platform crates own a second \
                     schema)",
                    member.name
                );
            }
            if let Some(e) = own.iter().find(|e| e.schema == *given) {
                dir.clone_from(&e.migrations);
            } else if own.len() >= 2 {
                bail!(
                    "{} owns schemas {}; --schema {given} is neither of them (a crate owns at \
                     most two schemas)",
                    member.name,
                    own.iter()
                        .map(|e| e.schema.as_str())
                        .collect::<Vec<_>>()
                        .join(" and ")
                );
            } else {
                dir = format!("{}-{given}", migrations::DEFAULT_MIGRATIONS);
                second_entry = true;
            }
            given.clone()
        }
        (Some(given), _) => given.clone(),
        (None, Some(known)) => known,
        (None, None) => bail!(
            "{} has no sqlx.toml yet: pass --schema <schema> to create it and its \
             migrators.toml entry (for example --schema {})",
            member.name,
            member.name.trim_start_matches("wrapt-")
        ),
    };
    if !has_sqlx_toml || existing.is_none() || second_entry {
        let problems = schema_problems(group, &schema);
        if !problems.is_empty() {
            bail!("{} {}", member.name, problems.join(" "));
        }
        if let Some(other) = listed
            .iter()
            .find(|e| e.schema == schema && e.krate != member.name)
        {
            bail!(
                "schema {schema} is already owned by {} in {MIGRATORS_PATH}; pick another schema",
                other.krate
            );
        }
    }

    let file_name = format!("{version}_{}.sql", opts.slug);
    let migration = crate_dir.join(&dir).join(&file_name);
    ensure_version_free(&crate_dir.join(&dir), version)?;
    let build_change = plan_build_script(ws, member, &dir)?;

    // Everything is validated: write.
    let rel = |p: &str| format!("{}/{p}", member.dir);
    let mut created = Vec::new();
    fs::create_dir_all(crate_dir.join(&dir))
        .with_context(|| format!("creating {}/{dir}", member.dir))?;
    let template = if opts.no_transaction {
        no_transaction_template(&opts.slug, Some(&schema))
    } else {
        transactional_template(&opts.slug, Some(&schema))
    };
    fs::write(&migration, template).with_context(|| format!("writing {}", migration.display()))?;
    created.push(rel(&format!("{dir}/{file_name}")));

    if !has_sqlx_toml {
        fs::write(&sqlx_toml, sqlx_toml_text(&schema))
            .with_context(|| format!("writing {}", sqlx_toml.display()))?;
        created.push(rel("sqlx.toml"));
    }
    if let Some((rel_path, text)) = build_change {
        fs::write(ws.root.join(&rel_path), text).with_context(|| format!("writing {rel_path}"))?;
        created.push(rel_path);
    }
    if existing.is_none() || second_entry {
        let new = Entry {
            schema: schema.clone(),
            krate: member.name.clone(),
            path: member.dir.clone(),
            migrations: dir.clone(),
            privileges: migrations::PRIVILEGES[0].to_string(),
        };
        let key = order_key(group, &schema);
        let group_of_entry = |e: &Entry| {
            ws.member(&e.krate)
                .and_then(|m| classify(&m.dir, &m.name).ok())
                .and_then(|c| group_of(&c))
        };
        // The end of the new crate's group ...
        let end_of_group = listed
            .iter()
            .position(|e| group_of_entry(e).is_some_and(|g| order_key(g, &e.schema) > key))
            .unwrap_or(listed.len());
        // ... unless a listed crate of the same group depends on this crate's -api (it must
        // come after this one), and never before a crate this crate's -api depends on.
        let mut lowest = 0;
        let mut highest = end_of_group;
        if let Some(own_api) = migrations::api_crate(ws, &member.name) {
            for (i, e) in listed.iter().enumerate() {
                if group_of_entry(e) != Some(group)
                    || !matches!(
                        group,
                        migrations::Group::Service | migrations::Group::Module
                    )
                {
                    continue;
                }
                let Some(other_api) = migrations::api_crate(ws, &e.krate) else {
                    continue;
                };
                if migrations::reaches(ws, &own_api.name, &other_api.name) {
                    lowest = lowest.max(i + 1);
                }
                if migrations::reaches(ws, &other_api.name, &own_api.name) {
                    highest = highest.min(i);
                }
            }
        }
        if lowest > highest {
            bail!(
                "no valid position in {MIGRATORS_PATH} for {}: it must come after {} (whose -api \
                 it depends on) but before {} (whose -api depends on it); break the dependency \
                 cycle first",
                member.name,
                listed[lowest - 1].krate,
                listed[highest].krate
            );
        }
        let index = highest;
        let path = ws.root.join(MIGRATORS_PATH);
        let text = match entries {
            Some(_) => {
                let current = fs::read_to_string(&path)
                    .with_context(|| format!("reading {}", path.display()))?;
                insert_text(&current, listed.len(), index, &new)?
            }
            None => {
                if let Some(parent) = path.parent() {
                    fs::create_dir_all(parent)
                        .with_context(|| format!("creating {}", parent.display()))?;
                }
                insert_text(HEADER, 0, 0, &new)?
            }
        };
        fs::write(&path, text).with_context(|| format!("writing {}", path.display()))?;
        created.push(MIGRATORS_PATH.to_string());
    }
    Ok(Outcome {
        created,
        exports: (!has_sqlx_toml).then(|| exports_text(&schema)),
    })
}

/// Run `new-migration` in the workspace of `manifest_path` and print what was written.
///
/// # Errors
/// See [`new_migration`].
pub fn run(manifest_path: Option<&Path>, opts: &NewMigration) -> Result<i32> {
    let ws = metadata::load(manifest_path)?;
    let outcome = new_migration(&ws, opts, &version_now())?;
    for path in &outcome.created {
        println!("created {path}");
    }
    if let Some(exports) = &outcome.exports {
        println!("\n{exports}");
    }
    println!("\nEdit the migration, then run `cargo xtask arch-check` and `cargo xtask squawk`.");
    Ok(0)
}

//! Repository automation library behind `cargo xtask`.
// This is a CLI (like `wrapt-cli`): printing is its interface.
#![allow(clippy::print_stdout, clippy::print_stderr)]

pub mod arch_check;
pub mod cargo_env;
pub mod cask;
pub mod check;
pub mod clickhouse_lint;
pub mod conformance;
pub mod contracts;
pub mod db;
pub mod deny_expiry;
pub mod desktop_resources;
pub mod dist;
pub mod events;
pub mod grants;
pub mod host_toolchain;
pub mod licence_map;
pub mod marketplace_check;
pub mod metadata;
pub mod migrations;
pub mod openapi;
pub mod own_role;
pub mod plugin_check;
pub mod plugin_wiring;
pub mod project_tables;
pub mod refs_grammar;
pub mod release_contents;
pub mod scaffold;
pub mod sql_lint;
pub mod ws_schema;

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};

/// `cargo xtask <command>`.
#[derive(Debug, Parser)]
#[command(name = "xtask", about = "Repository automation for Wrapt")]
pub struct Cli {
    /// What to run.
    #[command(subcommand)]
    pub command: Command,
}

/// Available commands.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Check the ADR-0002 dependency rules over declared Cargo dependencies.
    ArchCheck {
        /// Path to the workspace `Cargo.toml` (default: the current directory's).
        #[arg(long)]
        manifest_path: Option<PathBuf>,
    },
    /// Check the first-party plugin manifests (`crates/modules/*/wrapt-plugin.json`) and
    /// `plugins.lock` (ADR-0115): schema, ids, `requires` graph, key prefixes, schemas and lock.
    PluginCheck {
        /// Path to the workspace `Cargo.toml` (default: the current directory's).
        #[arg(long, conflicts_with = "root")]
        manifest_path: Option<PathBuf>,
        /// The repository root, without asking cargo (for fixtures).
        #[arg(long)]
        root: Option<PathBuf>,
    },
    /// Write `plugins.lock` (the plugin order, the frozen migration order and the manifest
    /// hashes), or verify it is current.
    PluginLock {
        /// Fail instead of writing when the committed file differs.
        #[arg(long)]
        check: bool,
        /// Path to the workspace `Cargo.toml` (default: the current directory's).
        #[arg(long, conflicts_with = "root")]
        manifest_path: Option<PathBuf>,
        /// The repository root, without asking cargo (for fixtures).
        #[arg(long)]
        root: Option<PathBuf>,
    },
    /// Rewrite the `[[migrator]]` block order of `crates/platform/db/migrators.toml` to the
    /// migrator plan generated from `plugins.lock` and the manifests (ADR-0115), or verify it.
    PluginMigrations {
        /// Fail instead of writing when the committed order differs.
        #[arg(long)]
        check: bool,
        /// Path to the workspace `Cargo.toml` (default: the current directory's).
        #[arg(long, conflicts_with = "root")]
        manifest_path: Option<PathBuf>,
        /// The repository root, without asking cargo (for fixtures).
        #[arg(long)]
        root: Option<PathBuf>,
    },
    /// Write `crates/apps/app/src/plugins_gen.rs` (the plugin registration sequence) from
    /// `plugins.lock` and `crates/apps/app/wiring.toml` (ADR-0115), or verify it is current.
    PluginWiring {
        /// Fail instead of writing when the committed file differs.
        #[arg(long)]
        check: bool,
        /// Path to the workspace `Cargo.toml` (default: the current directory's).
        #[arg(long, conflicts_with = "root")]
        manifest_path: Option<PathBuf>,
        /// The repository root, without asking cargo (for fixtures).
        #[arg(long)]
        root: Option<PathBuf>,
    },
    /// Check marketplace repositories (ADR-0115, PL3b): each directory's
    /// `wrapt-marketplace.json` against the schema and the SDK rules, naming the JSON pointer
    /// of every problem, plus the `wrapt-plugin.json` of entries that exist locally.
    MarketplaceCheck {
        /// Directories that contain `wrapt-marketplace.json`.
        #[arg(required = true)]
        dirs: Vec<PathBuf>,
        /// Also recompute every version's `sha256` from a git repository (needs history).
        #[arg(long)]
        verify: bool,
        /// The git repository `--verify` reads (default: the current directory).
        #[arg(long, requires = "verify")]
        repo: Option<PathBuf>,
    },
    /// Print the commit and the archive hash to put in a marketplace version entry.
    MarketplacePin {
        /// The plugin's git repository.
        #[arg(long)]
        repo: PathBuf,
        /// A tag to pin (peeled to its commit).
        #[arg(long, conflicts_with = "commit", required_unless_present = "commit")]
        tag: Option<String>,
        /// A commit to pin.
        #[arg(long)]
        commit: Option<String>,
        /// The plugin's directory in the repository (default: the whole tree).
        #[arg(long, default_value = "")]
        subdir: String,
    },
    /// Check the shape of every `crates/modules/<m>/{api,impl}` pair.
    ModuleConformance {
        /// Path to the workspace `Cargo.toml` (default: the current directory's).
        #[arg(long)]
        manifest_path: Option<PathBuf>,
    },
    /// Run the local lint and test sequence (fmt, clippy, tests, checks, squawk, deny, hakari).
    Check,
    /// Write a migration from the template; for a crate's first migration also its
    /// `sqlx.toml` and its `migrators.toml` entry. Also creates the crate's `build.rs`, or adds
    /// the line `cargo:rerun-if-changed=<dir>` to it, so adding a migration rebuilds the crate.
    NewMigration {
        /// Package name of the migrating crate (for example `wrapt-tasks`).
        #[arg(long)]
        package: String,
        /// The schema the crate owns; required when the crate has no `sqlx.toml` yet.
        #[arg(long)]
        schema: Option<String>,
        /// Write the no-transaction form (one statement, for `CREATE INDEX CONCURRENTLY`).
        #[arg(long)]
        no_transaction: bool,
        /// File name slug: lowercase letters, digits and underscores.
        slug: String,
        /// Path to the workspace `Cargo.toml` (default: the current directory's).
        #[arg(long)]
        manifest_path: Option<PathBuf>,
    },
    /// Write the derived-grants migration of a service, module or fixture crate: the schema
    /// `USAGE` grant and one `GRANT` per table of every platform `grants.toml`.
    NewGrants {
        /// Package name of the crate that gets the grants (for example `wrapt-tasks`).
        #[arg(long)]
        package: String,
        /// Path to the workspace `Cargo.toml` (default: the current directory's).
        #[arg(long)]
        manifest_path: Option<PathBuf>,
    },
    /// Register a key prefix: write the graph sequence migration and the owning crate's
    /// `GRANT USAGE ON SEQUENCE` migration.
    NewPrefix {
        /// The key prefix: 1 to 4 ASCII capitals (for example `TH`).
        prefix: String,
        /// Package name of the crate that owns the prefix (for example `wrapt-tasks`).
        #[arg(long)]
        package: String,
        /// Path to the workspace `Cargo.toml` (default: the current directory's).
        #[arg(long)]
        manifest_path: Option<PathBuf>,
    },
    /// Write the reference grammar and its test vectors to
    /// `crates/platform/core/testdata/refs-grammar.json`, or verify that file is current.
    RefsGrammar {
        /// Fail instead of writing when the committed file differs.
        #[arg(long)]
        check: bool,
        /// Path to the workspace `Cargo.toml` (default: the current directory's).
        #[arg(long)]
        manifest_path: Option<PathBuf>,
    },
    /// Write the OpenAPI documents (the fixture API's `crates/fixtures/widgets/openapi.json` and
    /// the server's `crates/apps/server/openapi.json`), or verify both files are current.
    Openapi {
        /// Fail instead of writing when the committed file differs.
        #[arg(long)]
        check: bool,
        /// Path to the workspace `Cargo.toml` (default: the current directory's).
        #[arg(long)]
        manifest_path: Option<PathBuf>,
    },
    /// Write the event payload schemas to `docs/events/<type>.v<n>.json`, verify they are
    /// current (`--check`), or fail on a change that needs a new version (`--breaking <rev>`).
    Events {
        /// Fail instead of writing when the committed files differ.
        #[arg(long, conflicts_with = "breaking")]
        check: bool,
        /// Compare `docs/events` with this git revision's and fail on a breaking change.
        #[arg(long, value_name = "REV")]
        breaking: Option<String>,
        /// Path to the workspace `Cargo.toml` (default: the current directory's).
        #[arg(long)]
        manifest_path: Option<PathBuf>,
    },
    /// Write the realtime protocol's JSON Schema to `crates/platform/realtime/ws-schema.json`, or
    /// verify that file is current.
    WsSchema {
        /// Fail instead of writing when the committed file differs.
        #[arg(long)]
        check: bool,
        /// Path to the workspace `Cargo.toml` (default: the current directory's).
        #[arg(long)]
        manifest_path: Option<PathBuf>,
    },
    /// Assemble the host toolchain bundle of the managed local runner from `images/thread`
    /// (OV2 item 7): `VERSION`, hooks, skills, plugins, `bin/wrapt` and the agent driver.
    HostToolchain {
        /// The bundle directory to write.
        #[arg(long)]
        out: PathBuf,
        /// Also download the pinned Node.js (checked against `xtask/node-pins.toml`), run
        /// `npm ci --ignore-scripts` in the staged agent driver and `agent-sdk/`, and make
        /// `agents/package-lock.json` with the bundled npm (needs network).
        #[arg(long)]
        with_deps: bool,
        /// The target triple of the Node.js to bundle (default: this machine).
        #[arg(long)]
        target: Option<String>,
        /// The repository root (default: the current directory).
        #[arg(long)]
        root: Option<PathBuf>,
    },
    /// Build or check the desktop shell's `resources/` directory from release archives (OV3 D7).
    ///
    /// Build: `--target T --archives DIR --version V --out DIR`. Check: `--check DIR --target T`.
    /// Placeholder (CI bundles the shell without the server): `--placeholder --out DIR`, then
    /// `--check DIR --placeholder`. Windows bundles carry no resources and use no xtask.
    DesktopResources {
        /// The target triple of the bundle.
        #[arg(long)]
        target: Option<String>,
        /// The directory with the release archives.
        #[arg(long)]
        archives: Option<PathBuf>,
        /// The release version, without a leading `v`.
        #[arg(long)]
        version: Option<String>,
        /// The resources directory to write.
        #[arg(long)]
        out: Option<PathBuf>,
        /// Verify this resources directory instead of building one.
        #[arg(long)]
        check: Option<PathBuf>,
        /// Write (with `--out`) or accept (with `--check`) the placeholder layout.
        #[arg(long)]
        placeholder: bool,
        /// The repository root (default: the current directory).
        #[arg(long)]
        root: Option<PathBuf>,
    },
    /// Render the Homebrew cask `packaging/homebrew/wrapt.rb.in` for a release (OV3 D7).
    Cask {
        /// The release version, without a leading `v`.
        #[arg(long)]
        version: String,
        /// The release's `SHA256SUMS` (it must list both `wrapt-desktop-<v>-aarch64-apple-darwin.dmg` and `wrapt-desktop-<v>-x86_64-apple-darwin.dmg`).
        #[arg(long)]
        sums: PathBuf,
        /// The cask file to write (for example `dist/wrapt.rb`).
        #[arg(long)]
        out: PathBuf,
        /// The release download base URL; `{version}` is replaced. Default:
        /// `https://github.com/wrapt-sh/wrapt/releases/download/v{version}`.
        #[arg(long)]
        base_url: Option<String>,
        /// The repository root (default: the current directory).
        #[arg(long)]
        root: Option<PathBuf>,
    },
    /// Assemble one release archive and its `.sha256` (OS3a).
    Dist {
        /// The binary kind: wrapt-server, wrapt-worker, wrapt, wrapt-sandbox, wrapt-threadd,
        /// wrapt-gateway or toolchain.
        binary: String,
        /// The built binary file (for `toolchain`: the `host-toolchain --with-deps` directory).
        #[arg(long)]
        bin_path: PathBuf,
        /// The target triple.
        #[arg(long)]
        target: String,
        /// The SemVer version, without a leading `v`.
        #[arg(long)]
        version: String,
        /// The output directory.
        #[arg(long)]
        out: PathBuf,
        /// The built web app (required for server and worker): the output of
        /// `pnpm --filter web build:core`.
        #[arg(long)]
        web_dir: Option<PathBuf>,
        /// The repository root (default: the current directory).
        #[arg(long)]
        root: Option<PathBuf>,
    },
    /// Verify a release archive's layout, notices and checksum (OS3a), list what is inside, and
    /// refuse a part of a plugin (ADR-0135).
    DistCheck {
        /// The `.tar.gz` archive.
        archive: PathBuf,
        /// The binary kind (default: read from the archive name).
        #[arg(long)]
        kind: Option<String>,
        /// The repository root (default: the current directory).
        #[arg(long)]
        root: Option<PathBuf>,
    },
    /// List what is inside an image we publish, and refuse a part of a plugin (ADR-0135).
    ImageCheck {
        /// The image: wrapt, wrapt-web or wrapt-thread.
        #[arg(long)]
        image: String,
        /// Its files as a flat tar (`docker export` of a container of the image).
        tar: PathBuf,
        /// The repository root (default: the current directory).
        #[arg(long)]
        root: Option<PathBuf>,
    },
    /// Decide whether a release run publishes and builds images (OS3a); prints `key=value` lines.
    ReleaseGate {
        /// `push` or `workflow_dispatch`.
        #[arg(long)]
        event: String,
        /// `branch` or `tag`.
        #[arg(long)]
        ref_type: String,
        /// The branch or tag name.
        #[arg(long)]
        ref_name: String,
        /// The dispatch `version` input.
        #[arg(long)]
        version_input: Option<String>,
        /// The dispatch `publish` input.
        #[arg(long)]
        publish_input: Option<String>,
        /// The dispatch `images` input.
        #[arg(long)]
        images_input: Option<String>,
        /// The value of the repository variable `RELEASE_PUBLISH_ENABLED`.
        #[arg(long)]
        publish_var: Option<String>,
        /// The value of the repository variable `RELEASE_IMAGES_ENABLED`.
        #[arg(long)]
        images_var: Option<String>,
        /// The dispatch `desktop_apps` input.
        #[arg(long)]
        desktop_input: Option<String>,
        /// The value of the repository variable `RELEASE_DESKTOP_ENABLED`.
        #[arg(long)]
        desktop_var: Option<String>,
        /// The commit.
        #[arg(long)]
        sha: String,
    },
    /// Fail when a `deny.toml` advisory ignore lacks `expires YYYY-MM-DD` or is past it (ADR-0010).
    DenyExpiry,
    /// Fail when a package's licence is not Apache-2.0 or licence files are missing.
    LicenceMap,
    /// Run squawk over every `crates/**/migrations/*.sql` and every directory `migrators.toml` declares.
    Squawk {
        /// Path to the workspace `Cargo.toml` (default: the current directory's).
        #[arg(long)]
        manifest_path: Option<PathBuf>,
    },
    /// Database actions; the target comes from `DATABASE_URL`, never from a flag.
    Db {
        /// What to do.
        #[command(subcommand)]
        action: DbCommand,
    },
    /// Refresh or check the committed `.sqlx` data of every crate in `migrators.toml` that
    /// uses query macros; needs `DATABASE_URL` and sqlx-cli.
    SqlxPrepare {
        /// Verify instead of rewrite (`cargo sqlx prepare --check`).
        #[arg(long)]
        check: bool,
        /// Path to the workspace `Cargo.toml` (default: the current directory's).
        #[arg(long)]
        manifest_path: Option<PathBuf>,
    },
}

/// `xtask db <action>`.
#[derive(Debug, Subcommand)]
pub enum DbCommand {
    /// Run every crate's migrator in the declared order on the database named by
    /// `DATABASE_URL` (through the `wrapt-testkit` binary).
    Migrate {
        /// Create the database first when it does not exist.
        #[arg(long)]
        create_database: bool,
    },
}

/// Run a parsed command and return the process exit code.
///
/// # Errors
/// Fails when a command cannot run at all (not when a check finds violations).
pub fn run(cli: &Cli) -> anyhow::Result<i32> {
    match &cli.command {
        Command::ArchCheck { manifest_path } => arch_check::run(manifest_path.as_deref()),
        Command::ModuleConformance { manifest_path } => conformance::run(manifest_path.as_deref()),
        Command::PluginCheck {
            manifest_path,
            root,
        } => plugin_check::run_check(manifest_path.as_deref(), root.as_deref()),
        Command::PluginLock {
            check,
            manifest_path,
            root,
        } => plugin_check::run_lock(manifest_path.as_deref(), root.as_deref(), *check),
        Command::PluginMigrations {
            check,
            manifest_path,
            root,
        } => plugin_check::run_migrations(manifest_path.as_deref(), root.as_deref(), *check),
        Command::PluginWiring {
            check,
            manifest_path,
            root,
        } => plugin_wiring::run(manifest_path.as_deref(), root.as_deref(), *check),
        Command::MarketplaceCheck { dirs, verify, repo } => {
            marketplace_check::run_check(dirs, *verify, repo.as_deref())
        }
        Command::MarketplacePin {
            repo,
            tag,
            commit,
            subdir,
        } => {
            let reference = match (tag, commit) {
                (Some(t), _) => marketplace_check::Reference::Tag(t.clone()),
                (None, Some(c)) => marketplace_check::Reference::Commit(c.clone()),
                (None, None) => anyhow::bail!("give --tag or --commit"),
            };
            marketplace_check::run_pin(repo, &reference, subdir)
        }
        Command::Check => check::run(),
        Command::NewMigration {
            package,
            schema,
            no_transaction,
            slug,
            manifest_path,
        } => scaffold::run(
            manifest_path.as_deref(),
            &scaffold::NewMigration {
                package: package.clone(),
                schema: schema.clone(),
                no_transaction: *no_transaction,
                slug: slug.clone(),
            },
        ),
        Command::NewGrants {
            package,
            manifest_path,
        } => scaffold::run_grants(
            manifest_path.as_deref(),
            &scaffold::NewGrants {
                package: package.clone(),
            },
        ),
        Command::NewPrefix {
            prefix,
            package,
            manifest_path,
        } => scaffold::run_prefix(
            manifest_path.as_deref(),
            &scaffold::NewPrefix {
                prefix: prefix.clone(),
                package: package.clone(),
            },
        ),
        Command::RefsGrammar {
            check,
            manifest_path,
        } => refs_grammar::run(manifest_path.as_deref(), *check),
        Command::Openapi {
            check,
            manifest_path,
        } => openapi::run(manifest_path.as_deref(), *check),
        Command::Events {
            check,
            breaking,
            manifest_path,
        } => events::run(manifest_path.as_deref(), *check, breaking.as_deref()),
        Command::WsSchema {
            check,
            manifest_path,
        } => ws_schema::run(manifest_path.as_deref(), *check),
        Command::DenyExpiry => deny_expiry::run(),
        Command::LicenceMap => licence_map::run(),
        Command::HostToolchain {
            out,
            with_deps,
            target,
            root,
        } => host_toolchain::run_for(
            &root.clone().unwrap_or_else(|| PathBuf::from(".")),
            out,
            *with_deps,
            target.as_deref(),
        ),
        Command::DesktopResources {
            target,
            archives,
            version,
            out,
            check,
            placeholder,
            root,
        } => {
            let root = root.clone().unwrap_or_else(|| PathBuf::from("."));
            desktop_resources::run(
                &root,
                &desktop_resources::Request {
                    target: target.clone(),
                    archives: archives.clone(),
                    version: version.clone(),
                    out: out.clone(),
                    check: check.clone(),
                    placeholder: *placeholder,
                },
            )
        }
        Command::Cask {
            version,
            sums,
            out,
            base_url,
            root,
        } => cask::run(
            &root.clone().unwrap_or_else(|| PathBuf::from(".")),
            version,
            sums,
            out,
            base_url.as_deref(),
        ),
        Command::Dist {
            binary,
            bin_path,
            target,
            version,
            out,
            web_dir,
            root,
        } => dist::run_dist(&dist::DistArgs {
            binary: binary.clone(),
            bin_path: bin_path.clone(),
            target: target.clone(),
            version: version.clone(),
            out: out.clone(),
            web_dir: web_dir.clone(),
            root: root.clone().unwrap_or_else(|| PathBuf::from(".")),
        }),
        Command::DistCheck {
            archive,
            kind,
            root,
        } => dist::run_check(
            archive,
            kind.as_deref(),
            &root.clone().unwrap_or_else(|| PathBuf::from(".")),
        ),
        Command::ImageCheck { image, tar, root } => release_contents::run_image_check(
            image,
            tar,
            &root.clone().unwrap_or_else(|| PathBuf::from(".")),
        ),
        Command::ReleaseGate {
            event,
            ref_type,
            ref_name,
            version_input,
            publish_input,
            images_input,
            publish_var,
            images_var,
            desktop_input,
            desktop_var,
            sha,
        } => dist::run_gate(&dist::GateInput {
            event: event.clone(),
            ref_type: ref_type.clone(),
            ref_name: ref_name.clone(),
            version_input: version_input.clone(),
            publish_input: publish_input.clone(),
            images_input: images_input.clone(),
            publish_var: publish_var.clone(),
            images_var: images_var.clone(),
            desktop_input: desktop_input.clone(),
            desktop_var: desktop_var.clone(),
            sha: sha.clone(),
            official: std::fs::read_to_string(dist::OFFICIAL_FILE)
                .map_err(|e| anyhow::anyhow!("cannot read {}: {e}", dist::OFFICIAL_FILE))?,
        }),
        Command::Squawk { manifest_path } => db::squawk(manifest_path.as_deref()),
        Command::Db {
            action: DbCommand::Migrate { create_database },
        } => db::db_migrate(None, *create_database),
        Command::SqlxPrepare {
            check,
            manifest_path,
        } => db::sqlx_prepare(manifest_path.as_deref(), *check),
    }
}

/// Entry point shared by `main` and tests.
#[must_use]
pub fn main_with(cli: &Cli) -> ExitCode {
    match run(cli) {
        Ok(0) => ExitCode::SUCCESS,
        Ok(_) => ExitCode::from(1),
        Err(err) => {
            eprintln!("error: {err:#}");
            ExitCode::from(2)
        }
    }
}

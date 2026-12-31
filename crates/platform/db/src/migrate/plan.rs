//! [`MigrationPlan`]: registered specs, validated and put in the declared order.

use std::collections::BTreeMap;

use sha2::{Digest, Sha256};
use sqlx::migrate::MigrationType;

use super::bootstrap::bootstrap_sql_fingerprint;
use super::order::{MigrationOrder, Privileges, RetiredSchema};
use super::spec::{MigratorSpec, history_table};
use crate::Schema;

/// Why a plan could not be built.
#[derive(Debug, thiserror::Error)]
pub enum PlanError {
    /// The declared order (`migrators.toml`) is invalid.
    #[error(transparent)]
    Order(#[from] super::order::OrderError),
    /// A registered schema is not in the declared order.
    #[error("schema `{schema}` (crate `{crate_name}`) is not listed in migrators.toml")]
    Unlisted {
        /// The schema.
        schema: String,
        /// The crate that registered it.
        crate_name: String,
    },
    /// The crate registered for a schema is not the one the order lists.
    #[error("schema `{schema}` is listed for crate `{expected}` but crate `{found}` registered it")]
    CrateMismatch {
        /// The schema.
        schema: String,
        /// The crate in migrators.toml.
        expected: String,
        /// The crate that registered.
        found: String,
    },
    /// The same schema was registered twice.
    #[error("schema `{schema}` is registered twice (crate `{crate_name}`)")]
    Duplicate {
        /// The schema.
        schema: String,
        /// The crate.
        crate_name: String,
    },
    /// The migrator's history table is not `<schema>._sqlx_migrations`.
    #[error(
        "schema `{schema}` (crate `{crate_name}`): the history table is `{found}`, expected `{expected}`; set it in the crate's sqlx.toml"
    )]
    WrongTable {
        /// The schema.
        schema: String,
        /// The crate.
        crate_name: String,
        /// The table the migrator uses.
        found: String,
        /// The required table.
        expected: String,
    },
    /// A reversible (`.up`/`.down`) migration; Wrapt migrations are forward-only.
    #[error(
        "schema `{schema}` (crate `{crate_name}`): migration {version} is reversible; migrations are forward-only"
    )]
    Reversible {
        /// The schema.
        schema: String,
        /// The crate.
        crate_name: String,
        /// The version.
        version: i64,
    },
}

/// Part of [`MigrationPlan::hash`]: bump when sqlx is upgraded or anything else that shapes a
/// migrated database changes (sqlx's history-table DDL and bookkeeping are not in the migration
/// files, so the checksums alone would not tell a template built by an older sqlx from a new one).
pub const TEMPLATE_FORMAT: u32 = 1;

/// The sqlx version [`TEMPLATE_FORMAT`] was set for. A unit test compares it with the sqlx in
/// `Cargo.lock` and fails when they differ: upgrade sqlx, then bump [`TEMPLATE_FORMAT`] and set
/// this to the new version.
pub const TEMPLATE_FORMAT_SQLX_VERSION: &str = "0.9.0";

/// The migrators a binary registered, in the declared order.
#[derive(Debug, Clone)]
pub struct MigrationPlan {
    specs: Vec<MigratorSpec>,
    /// The order's privilege mode of each spec, aligned with `specs`.
    privileges: Vec<Privileges>,
    /// The plugin that owns each spec's schema, aligned with `specs` (ADR-0115).
    plugins: Vec<Option<String>>,
    /// The plugins allowed to delegate into each spec's schema, aligned with `specs` (ADR-0126).
    delegates: Vec<Vec<String>>,
    /// The schemas of functions each spec's crate fills beside its own, aligned with `specs`.
    api: Vec<Vec<Schema>>,
    /// The order's retired schemas (ADR-0003, "Retiring a schema").
    retired: Vec<RetiredSchema>,
}

impl MigrationPlan {
    /// Orders `specs` by `order` and validates them.
    ///
    /// # Errors
    /// [`PlanError`] for an unlisted schema, a crate mismatch, a duplicate, a history table that
    /// is not `<schema>._sqlx_migrations` and reversible migrations.
    pub fn new(
        order: &MigrationOrder,
        specs: impl IntoIterator<Item = MigratorSpec>,
    ) -> Result<Self, PlanError> {
        let mut keyed: Vec<(usize, MigratorSpec)> = Vec::new();
        for spec in specs {
            let schema = spec.schema().name().to_owned();
            let crate_name = spec.crate_name().to_owned();
            let Some(pos) = order
                .entries()
                .iter()
                .position(|e| e.schema.name() == schema)
            else {
                return Err(PlanError::Unlisted { schema, crate_name });
            };
            let entry = &order.entries()[pos];
            if entry.crate_name != crate_name {
                return Err(PlanError::CrateMismatch {
                    schema,
                    expected: entry.crate_name.clone(),
                    found: crate_name,
                });
            }
            if keyed.iter().any(|(p, _)| *p == pos) {
                return Err(PlanError::Duplicate { schema, crate_name });
            }
            let expected = history_table(spec.schema());
            let found = spec.migrator().table_name.to_string();
            if found != expected {
                return Err(PlanError::WrongTable {
                    schema,
                    crate_name,
                    found,
                    expected,
                });
            }
            if let Some(m) = spec
                .migrator()
                .iter()
                .find(|m| m.migration_type != MigrationType::Simple)
            {
                return Err(PlanError::Reversible {
                    schema,
                    crate_name,
                    version: m.version,
                });
            }
            keyed.push((pos, spec));
        }
        keyed.sort_by_key(|(pos, _)| *pos);
        let privileges = keyed
            .iter()
            .map(|(pos, _)| order.entries()[*pos].privileges)
            .collect();
        let plugins = keyed
            .iter()
            .map(|(pos, _)| order.entries()[*pos].plugin.clone())
            .collect();
        let delegates = keyed
            .iter()
            .map(|(pos, _)| order.entries()[*pos].delegates.clone())
            .collect();
        let api = keyed
            .iter()
            .map(|(pos, _)| order.entries()[*pos].api.clone())
            .collect();
        Ok(Self {
            specs: keyed.into_iter().map(|(_, s)| s).collect(),
            privileges,
            plugins,
            delegates,
            api,
            retired: order.retired().to_vec(),
        })
    }

    /// [`MigrationPlan::new`] with the order embedded from `migrators.toml`.
    ///
    /// # Errors
    /// [`PlanError`] as for `new`, or [`PlanError::Order`] when the embedded file is invalid.
    pub fn declared(specs: impl IntoIterator<Item = MigratorSpec>) -> Result<Self, PlanError> {
        Self::new(&MigrationOrder::declared()?, specs)
    }

    /// The specs in run order.
    #[must_use]
    pub fn specs(&self) -> &[MigratorSpec] {
        &self.specs
    }

    /// The schemas the order retires; `run_all` drops each one that still exists.
    #[must_use]
    pub fn retired(&self) -> &[RetiredSchema] {
        &self.retired
    }

    /// The privilege mode the order declares for `schema` ([`Privileges::Dml`] for a schema that
    /// is not in the plan).
    #[must_use]
    pub fn privileges(&self, schema: &Schema) -> Privileges {
        self.specs
            .iter()
            .position(|s| s.schema().name() == schema.name())
            .map_or(Privileges::Dml, |i| self.privileges[i])
    }

    /// The plugin that owns `schema` in the order, `None` for a schema that belongs to no plugin or
    /// is not in the plan.
    #[must_use]
    pub fn plugin_of(&self, schema: &Schema) -> Option<&str> {
        self.specs
            .iter()
            .position(|s| s.schema().name() == schema.name())
            .and_then(|i| self.plugins[i].as_deref())
    }

    /// The plugins the order allows to open a delegated scope into `schema` (`Tx::delegated`,
    /// ADR-0126), empty for a schema that is not a foundation's or is not in the plan.
    #[must_use]
    pub fn delegates_of(&self, schema: &Schema) -> &[String] {
        self.specs
            .iter()
            .position(|s| s.schema().name() == schema.name())
            .map_or(&[], |i| self.delegates[i].as_slice())
    }

    /// Every schema of functions in the plan with the crate that fills it, in run order.
    pub(crate) fn api_schemas(&self) -> impl Iterator<Item = (&Schema, &str)> {
        self.specs
            .iter()
            .zip(&self.api)
            .flat_map(|(spec, api)| api.iter().map(|schema| (schema, spec.crate_name())))
    }

    /// The plan's schemas of each plugin, by plugin id, in run order.
    #[must_use]
    pub fn plugin_schemas(&self) -> BTreeMap<&str, Vec<&Schema>> {
        let mut out: BTreeMap<&str, Vec<&Schema>> = BTreeMap::new();
        for (spec, plugin) in self.specs.iter().zip(&self.plugins) {
            if let Some(plugin) = plugin {
                out.entry(plugin.as_str()).or_default().push(spec.schema());
            }
        }
        out
    }

    /// A stable 16-hex-character digest of everything that makes two plans produce the same
    /// database (including the retired schemas): [`TEMPLATE_FORMAT`], the bootstrap SQL ([`bootstrap_sql_fingerprint`]), and for each spec in order its
    /// schema, crate, privilege mode, plugin, delegates, schemas of functions, and every migration's
    /// version and checksum. `wrapt-testkit` names its template database after it.
    #[must_use]
    pub fn hash(&self) -> String {
        self.hash_with(TEMPLATE_FORMAT)
    }

    fn hash_with(&self, format: u32) -> String {
        let mut h = Sha256::new();
        h.update(format.to_be_bytes());
        feed(&mut h, bootstrap_sql_fingerprint().as_bytes());
        for (((spec, privileges), plugin), delegates) in self
            .specs
            .iter()
            .zip(&self.privileges)
            .zip(&self.plugins)
            .zip(&self.delegates)
        {
            feed(&mut h, spec.schema().name().as_bytes());
            feed(&mut h, spec.crate_name().as_bytes());
            feed(&mut h, privileges.as_str().as_bytes());
            if let Some(plugin) = plugin {
                h.update([0xfd]);
                feed(&mut h, plugin.as_bytes());
            }
            // Only a foundation's entry has any, so a plan without delegates keeps its hash.
            if !delegates.is_empty() {
                h.update([0xfc]);
                for id in delegates {
                    feed(&mut h, id.as_bytes());
                }
            }
            for m in spec.migrator().iter() {
                h.update(m.version.to_be_bytes());
                feed(&mut h, &m.checksum);
            }
            h.update([0xff]);
        }
        h.update([0xfe]);
        for r in &self.retired {
            feed(&mut h, r.schema.name().as_bytes());
        }
        // A plan without schemas of functions keeps its hash.
        for (schema, crate_name) in self.api_schemas() {
            h.update([0xfb]);
            feed(&mut h, schema.name().as_bytes());
            feed(&mut h, crate_name.as_bytes());
        }
        let digest = h.finalize();
        digest
            .iter()
            .take(8)
            .fold(String::with_capacity(16), |mut s, b| {
                use std::fmt::Write as _;
                let _ = write!(s, "{b:02x}");
                s
            })
    }
}

fn feed(h: &mut Sha256, bytes: &[u8]) {
    h.update((bytes.len() as u64).to_be_bytes());
    h.update(bytes);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Schema;

    fn order(schemas: &[(&str, &str)]) -> MigrationOrder {
        let mut text = String::new();
        for (s, c) in schemas {
            text.push_str(&format!(
                "[[migrator]]\nschema = \"{s}\"\ncrate = \"{c}\"\npath = \"p/{c}\"\n"
            ));
        }
        MigrationOrder::from_toml(&text).unwrap()
    }

    fn spec(schema: &'static str, krate: &str, migs: &[(i64, &str)]) -> MigratorSpec {
        MigratorSpec::from_migrations(Schema::new(schema), krate, migs)
    }

    fn names(plan: &MigrationPlan) -> Vec<&str> {
        plan.specs().iter().map(|s| s.schema().name()).collect()
    }

    #[test]
    fn orders_shuffled_specs_by_the_order() {
        let o = order(&[("fx_a", "ca"), ("fx_b", "cb"), ("fx_c", "cc")]);
        let plan = MigrationPlan::new(
            &o,
            [
                spec("fx_c", "cc", &[]),
                spec("fx_a", "ca", &[]),
                spec("fx_b", "cb", &[]),
            ],
        )
        .unwrap();
        assert_eq!(names(&plan), ["fx_a", "fx_b", "fx_c"]);
    }

    #[test]
    fn rejects_unlisted_schema() {
        let o = order(&[("fx_a", "ca")]);
        assert!(matches!(
            MigrationPlan::new(&o, [spec("fx_z", "cz", &[])]),
            Err(PlanError::Unlisted { .. })
        ));
    }

    #[test]
    fn rejects_crate_mismatch() {
        let o = order(&[("fx_a", "ca")]);
        assert!(matches!(
            MigrationPlan::new(&o, [spec("fx_a", "other", &[])]),
            Err(PlanError::CrateMismatch { .. })
        ));
    }

    #[test]
    fn rejects_duplicates() {
        let o = order(&[("fx_a", "ca")]);
        assert!(matches!(
            MigrationPlan::new(&o, [spec("fx_a", "ca", &[]), spec("fx_a", "ca", &[])]),
            Err(PlanError::Duplicate { .. })
        ));
    }

    #[test]
    fn rejects_wrong_table_name() {
        use sqlx::migrate::Migrator;
        static DEFAULT_TABLE: Migrator = Migrator::DEFAULT;
        let o = order(&[("fx_a", "ca")]);
        let s = MigratorSpec::new(Schema::new("fx_a"), "ca", &DEFAULT_TABLE);
        assert!(matches!(
            MigrationPlan::new(&o, [s]),
            Err(PlanError::WrongTable { .. })
        ));
    }

    #[test]
    fn rejects_reversible_migrations() {
        use sqlx::AssertSqlSafe;
        use sqlx::SqlSafeStr;
        use sqlx::migrate::{Migration, Migrator};
        let up = Migration::new(
            1,
            "x".into(),
            MigrationType::ReversibleUp,
            AssertSqlSafe("select 1".to_owned()).into_sql_str(),
            false,
        );
        let mut m = Migrator::with_migrations(vec![up]);
        m.dangerous_set_table_name("fx_a._sqlx_migrations");
        let s = MigratorSpec::new(Schema::new("fx_a"), "ca", Box::leak(Box::new(m)));
        let o = order(&[("fx_a", "ca")]);
        assert!(matches!(
            MigrationPlan::new(&o, [s]),
            Err(PlanError::Reversible { version: 1, .. })
        ));
    }

    /// The version of the package `name` in the workspace `Cargo.lock`, by a line scan (`name = "…"`
    /// followed by its `version = "…"`), so `wrapt-db` needs no TOML parser for it.
    fn locked_version(lock: &str, name: &str) -> Option<String> {
        let mut lines = lock.lines();
        let wanted = format!("name = \"{name}\"");
        while let Some(line) = lines.next() {
            if line.trim() == wanted {
                let version = lines.next()?.trim().strip_prefix("version = \"")?;
                return Some(version.strip_suffix('"')?.to_owned());
            }
        }
        None
    }

    #[test]
    fn the_lock_scan_finds_a_package_version() {
        let lock = "[[package]]\nname = \"sqlx-core\"\nversion = \"0.1.0\"\n\n[[package]]\nname = \"sqlx\"\nversion = \"0.9.3\"\n";
        assert_eq!(locked_version(lock, "sqlx").as_deref(), Some("0.9.3"));
        assert_eq!(locked_version(lock, "other"), None);
    }

    #[test]
    fn template_format_matches_the_locked_sqlx() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../Cargo.lock");
        let lock = std::fs::read_to_string(path).unwrap();
        let locked = locked_version(&lock, "sqlx").expect("sqlx is in Cargo.lock");
        assert_eq!(
            locked, TEMPLATE_FORMAT_SQLX_VERSION,
            "sqlx was upgraded to {locked}: bump TEMPLATE_FORMAT (migrate/plan.rs) so cached \
             templates are rebuilt, then set TEMPLATE_FORMAT_SQLX_VERSION to {locked}"
        );
    }

    fn hash_of(o: &MigrationOrder, specs: Vec<MigratorSpec>) -> String {
        MigrationPlan::new(o, specs).unwrap().hash()
    }

    #[test]
    fn hash_depends_on_the_template_format() {
        let o = order(&[("fx_a", "ca")]);
        let plan = MigrationPlan::new(&o, [spec("fx_a", "ca", &[(1, "select 1")])]).unwrap();
        assert_eq!(plan.hash(), plan.hash_with(TEMPLATE_FORMAT));
        assert_ne!(
            plan.hash_with(TEMPLATE_FORMAT),
            plan.hash_with(TEMPLATE_FORMAT + 1)
        );
    }

    #[test]
    fn hash_is_stable_and_sensitive() {
        let o = order(&[("fx_a", "ca"), ("fx_b", "cb")]);
        let base = || {
            vec![
                spec("fx_a", "ca", &[(1, "select 1")]),
                spec("fx_b", "cb", &[(2, "select 2")]),
            ]
        };
        let h = hash_of(&o, base());
        assert_eq!(h.len(), 16);
        assert!(h.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_eq!(h, hash_of(&o, base()));
        // checksum
        let changed = vec![
            spec("fx_a", "ca", &[(1, "select 11")]),
            spec("fx_b", "cb", &[(2, "select 2")]),
        ];
        assert_ne!(h, hash_of(&o, changed));
        // version
        let changed = vec![
            spec("fx_a", "ca", &[(3, "select 1")]),
            spec("fx_b", "cb", &[(2, "select 2")]),
        ];
        assert_ne!(h, hash_of(&o, changed));
        // order
        let flipped = order(&[("fx_b", "cb"), ("fx_a", "ca")]);
        assert_ne!(h, hash_of(&flipped, base()));
        // fewer specs
        assert_ne!(h, hash_of(&o, vec![spec("fx_a", "ca", &[(1, "select 1")])]));
    }

    fn order_text(text: &str) -> MigrationOrder {
        MigrationOrder::from_toml(text).unwrap()
    }

    const TWO_SCHEMAS: &str = "[[migrator]]\nschema = \"fx_ev\"\ncrate = \"cev\"\npath = \"p\"\n\
        [[migrator]]\nschema = \"fx_au\"\ncrate = \"cev\"\npath = \"p\"\n\
        migrations = \"migrations-fx_au\"\nprivileges = \"append-only\"\n";

    #[test]
    fn orders_two_specs_of_one_crate_and_reports_privileges() {
        let o = order_text(TWO_SCHEMAS);
        let plan =
            MigrationPlan::new(&o, [spec("fx_au", "cev", &[]), spec("fx_ev", "cev", &[])]).unwrap();
        assert_eq!(names(&plan), ["fx_ev", "fx_au"]);
        assert_eq!(plan.privileges(&Schema::new("fx_ev")), Privileges::Dml);
        assert_eq!(
            plan.privileges(&Schema::new("fx_au")),
            Privileges::AppendOnly
        );
    }

    #[test]
    fn a_history_table_of_the_other_schema_is_wrong() {
        use sqlx::migrate::Migrator;
        let mut m = Migrator::with_migrations(vec![]);
        m.dangerous_set_table_name("fx_ev._sqlx_migrations");
        let s = MigratorSpec::new(Schema::new("fx_au"), "cev", Box::leak(Box::new(m)));
        assert!(matches!(
            MigrationPlan::new(&order_text(TWO_SCHEMAS), [s]),
            Err(PlanError::WrongTable { .. })
        ));
    }

    #[test]
    fn plans_differing_only_in_privileges_hash_differently() {
        let dml = order_text("[[migrator]]\nschema = \"fx_a\"\ncrate = \"ca\"\npath = \"p\"\n");
        let append = order_text(
            "[[migrator]]\nschema = \"fx_a\"\ncrate = \"ca\"\npath = \"p\"\nprivileges = \"append-only\"\n",
        );
        let specs = || vec![spec("fx_a", "ca", &[(1, "select 1")])];
        assert_ne!(hash_of(&dml, specs()), hash_of(&append, specs()));
    }

    #[test]
    fn plans_differing_only_in_retired_schemas_hash_differently() {
        let live = "[[migrator]]\nschema = \"fx_a\"\ncrate = \"ca\"\npath = \"p\"\n";
        let none = order_text(live);
        let one = order_text(&format!(
            "{live}[[retired]]\nschema = \"fx_old\"\nreason = \"r\"\n"
        ));
        let other = order_text(&format!(
            "{live}[[retired]]\nschema = \"fx_older\"\nreason = \"r\"\n"
        ));
        let specs = || vec![spec("fx_a", "ca", &[(1, "select 1")])];
        assert_ne!(hash_of(&none, specs()), hash_of(&one, specs()));
        assert_ne!(hash_of(&one, specs()), hash_of(&other, specs()));
        assert_eq!(hash_of(&one, specs()), hash_of(&one, specs()));
    }
}

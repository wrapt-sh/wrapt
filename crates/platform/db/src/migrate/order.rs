//! [`MigrationOrder`]: the declared migrator order (`migrators.toml`, plan D2).

use std::collections::BTreeSet;

use serde::Deserialize;

use crate::{Schema, SchemaError};

const DECLARED: &str = include_str!("../../migrators.toml");

/// Why an order file was rejected.
#[derive(Debug, thiserror::Error)]
pub enum OrderError {
    /// The TOML is malformed or has unknown keys.
    #[error("migrators.toml: {0}")]
    Parse(#[from] toml::de::Error),
    /// An entry names an invalid schema.
    #[error("migrators.toml: schema `{schema}`: {source}")]
    Schema {
        /// The schema as written.
        schema: String,
        /// Why it is invalid.
        #[source]
        source: SchemaError,
    },
    /// Two entries use the same schema.
    #[error("migrators.toml: schema `{0}` is listed twice")]
    DuplicateSchema(String),
    /// A crate is listed more than once and breaks the directory rules: exactly one entry uses the
    /// default `migrations` directory, every other uses `migrations-<schema>`, directories are unique.
    #[error("migrators.toml: crate `{crate_name}` is listed more than once: {rule}")]
    DuplicateCrate {
        /// The crate.
        crate_name: String,
        /// The rule that failed.
        rule: String,
    },
    /// Two `[[retired]]` entries use the same schema.
    #[error("migrators.toml: retired schema `{0}` is listed twice")]
    DuplicateRetired(String),
    /// A schema is both a live `[[migrator]]` and `[[retired]]`.
    #[error("migrators.toml: schema `{0}` is both a live migrator and retired")]
    RetiredIsLive(String),
    /// A `[[retired]]` entry has a blank reason.
    #[error("migrators.toml: retired schema `{0}` needs a non-empty reason")]
    EmptyReason(String),
    /// An entry's `plugin` is not a plugin id (`[a-z][a-z0-9-]*`) whose login role fits in 63
    /// bytes.
    #[error(
        "migrators.toml: schema `{schema}`: plugin `{plugin}` is not a plugin id (lowercase letters, digits and `-`, at most {} bytes)",
        crate::MAX_PLUGIN_ID_LEN
    )]
    Plugin {
        /// The schema.
        schema: String,
        /// The plugin as written.
        plugin: String,
    },
    /// An entry's `delegates` is not usable: it needs a `plugin`, names something that is not a
    /// plugin id, names the schema's own plugin, or lists a plugin twice.
    #[error("migrators.toml: schema `{schema}`: delegates: {reason}")]
    Delegates {
        /// The schema.
        schema: String,
        /// What is wrong.
        reason: String,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    #[serde(default)]
    migrator: Vec<RawEntry>,
    #[serde(default)]
    retired: Vec<RawRetired>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRetired {
    schema: String,
    reason: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawEntry {
    schema: String,
    #[serde(rename = "crate")]
    crate_name: String,
    path: String,
    #[serde(default = "default_migrations")]
    migrations: String,
    #[serde(default)]
    privileges: Privileges,
    /// The plugin that owns the schema, if any (ADR-0115): the id of its manifest.
    #[serde(default)]
    plugin: Option<String>,
    /// The native plugins allowed to open a delegated scope into this schema (ADR-0126).
    #[serde(default)]
    delegates: Vec<String>,
    #[serde(default)]
    api: Vec<String>,
}

fn default_migrations() -> String {
    DEFAULT_MIGRATIONS.to_owned()
}

/// The migrations directory of an entry that does not name one.
pub const DEFAULT_MIGRATIONS: &str = "migrations";

/// What the schema's role may do with the objects migrations create (plan D2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Privileges {
    /// `SELECT, INSERT, UPDATE, DELETE` on tables, `USAGE, SELECT, UPDATE` on sequences.
    #[default]
    Dml,
    /// `SELECT, INSERT` on tables, `USAGE, SELECT` on sequences: no `UPDATE` and no `DELETE`.
    AppendOnly,
}

impl Privileges {
    /// The spelling in `migrators.toml`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Dml => "dml",
            Self::AppendOnly => "append-only",
        }
    }
}

/// One `[[migrator]]` entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrderEntry {
    /// The schema the crate owns.
    pub schema: Schema,
    /// The Cargo package name.
    pub crate_name: String,
    /// The crate directory relative to the repository root.
    pub path: String,
    /// The migrations directory relative to the crate directory (default `migrations`).
    pub migrations: String,
    /// The privileges the schema role gets on migrated objects (default [`Privileges::Dml`]).
    pub privileges: Privileges,
    /// The plugin that owns the schema (the `plugin.id` of its manifest), `None` for a platform
    /// or service schema. The plugin's login role is a member of this schema's role
    /// ([`plugin_role`](crate::plugin_role)).
    pub plugin: Option<String>,
    /// The plugins allowed to open a delegated scope into this schema (`Tx::delegated`, ADR-0126),
    /// empty unless the schema belongs to a foundation. Their login roles are members of this
    /// schema's role (`SET`, no inherit), as the bootstrap grants.
    pub delegates: Vec<String>,
    /// Schemas that hold only functions, which other plugins call (`directory_api_v1`). `run_all`
    /// creates them; the crate's own migrations fill them and grant the rights.
    pub api: Vec<Schema>,
}

/// One `[[retired]]` entry: a schema whose crate was removed (ADR-0003, "Retiring a schema").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetiredSchema {
    /// The retired schema; its role is `harness_<schema>`.
    pub schema: Schema,
    /// Why it was retired.
    pub reason: String,
}

/// The rules for a crate listed more than once (plan D1).
fn check_shared_crates(entries: &[OrderEntry]) -> Result<(), OrderError> {
    let mut seen = BTreeSet::new();
    for first in entries {
        if !seen.insert(first.crate_name.as_str()) {
            continue;
        }
        let own: Vec<&OrderEntry> = entries
            .iter()
            .filter(|e| e.crate_name == first.crate_name)
            .collect();
        if own.len() < 2 {
            continue;
        }
        let fail = |rule: String| OrderError::DuplicateCrate {
            crate_name: first.crate_name.clone(),
            rule,
        };
        let defaults = own
            .iter()
            .filter(|e| e.migrations == DEFAULT_MIGRATIONS)
            .count();
        if defaults != 1 {
            return Err(fail(format!(
                "exactly one entry may use the default `{DEFAULT_MIGRATIONS}` directory (the schema its sqlx.toml names), found {defaults}"
            )));
        }
        let mut dirs = BTreeSet::new();
        for e in &own {
            if e.migrations != DEFAULT_MIGRATIONS {
                let expected = format!("{DEFAULT_MIGRATIONS}-{}", e.schema.name());
                if e.migrations != expected {
                    return Err(fail(format!(
                        "schema `{}` must use `migrations = \"{expected}\"`, found `{}`",
                        e.schema.name(),
                        e.migrations
                    )));
                }
            }
            if !dirs.insert(e.migrations.as_str()) {
                return Err(fail(format!(
                    "the directory `{}` is used twice",
                    e.migrations
                )));
            }
        }
    }
    Ok(())
}

/// The rules for an entry's `delegates`: it needs a `plugin` (a foundation is a plugin), every
/// name is a plugin id, none is the schema's own plugin, and none is listed twice.
fn check_delegates(
    schema: &str,
    plugin: Option<&str>,
    delegates: &[String],
) -> Result<(), OrderError> {
    if delegates.is_empty() {
        return Ok(());
    }
    let fail = |reason: String| OrderError::Delegates {
        schema: schema.to_owned(),
        reason,
    };
    let Some(plugin) = plugin else {
        return Err(fail("the schema has no `plugin`".to_owned()));
    };
    let mut seen = BTreeSet::new();
    for id in delegates {
        if !crate::plugin::is_plugin_id(id) {
            return Err(fail(format!("`{id}` is not a plugin id")));
        }
        if id == plugin {
            return Err(fail(format!(
                "`{id}` is the schema's own plugin and needs no delegation"
            )));
        }
        if !seen.insert(id.as_str()) {
            return Err(fail(format!("`{id}` is listed twice")));
        }
    }
    Ok(())
}

/// The migrators in the order they run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationOrder {
    entries: Vec<OrderEntry>,
    retired: Vec<RetiredSchema>,
}

impl MigrationOrder {
    /// Parses `migrators.toml` text.
    ///
    /// # Errors
    /// [`OrderError`] for malformed TOML, unknown keys, invalid schemas and duplicates.
    pub fn from_toml(text: &str) -> Result<Self, OrderError> {
        let file: File = toml::from_str(text)?;
        let mut schemas = BTreeSet::new();
        let mut entries = Vec::with_capacity(file.migrator.len());
        for raw in file.migrator {
            let schema = Schema::parse(&raw.schema).map_err(|source| OrderError::Schema {
                schema: raw.schema.clone(),
                source,
            })?;
            if !schemas.insert(raw.schema.clone()) {
                return Err(OrderError::DuplicateSchema(raw.schema));
            }
            if let Some(plugin) = &raw.plugin
                && !crate::plugin::is_plugin_id(plugin)
            {
                return Err(OrderError::Plugin {
                    schema: raw.schema,
                    plugin: plugin.clone(),
                });
            }
            check_delegates(&raw.schema, raw.plugin.as_deref(), &raw.delegates)?;
            let mut api = Vec::with_capacity(raw.api.len());
            for name in raw.api {
                api.push(Schema::parse(&name).map_err(|source| OrderError::Schema {
                    schema: name.clone(),
                    source,
                })?);
                if !schemas.insert(name.clone()) {
                    return Err(OrderError::DuplicateSchema(name));
                }
            }
            entries.push(OrderEntry {
                schema,
                crate_name: raw.crate_name,
                path: raw.path,
                migrations: raw.migrations,
                privileges: raw.privileges,
                plugin: raw.plugin,
                delegates: raw.delegates,
                api,
            });
        }
        check_shared_crates(&entries)?;
        let mut retired = Vec::with_capacity(file.retired.len());
        let mut seen = BTreeSet::new();
        for raw in file.retired {
            let schema = Schema::parse(&raw.schema).map_err(|source| OrderError::Schema {
                schema: raw.schema.clone(),
                source,
            })?;
            if raw.reason.trim().is_empty() {
                return Err(OrderError::EmptyReason(raw.schema));
            }
            if schemas.contains(&raw.schema) {
                return Err(OrderError::RetiredIsLive(raw.schema));
            }
            if !seen.insert(raw.schema.clone()) {
                return Err(OrderError::DuplicateRetired(raw.schema));
            }
            retired.push(RetiredSchema {
                schema,
                reason: raw.reason,
            });
        }
        Ok(Self { entries, retired })
    }

    /// The order embedded from `crates/platform/db/migrators.toml`.
    ///
    /// # Errors
    /// [`OrderError`] when the embedded file is invalid (`cargo xtask arch-check` prevents that).
    pub fn declared() -> Result<Self, OrderError> {
        Self::from_toml(DECLARED)
    }

    /// The entries in run order.
    #[must_use]
    pub fn entries(&self) -> &[OrderEntry] {
        &self.entries
    }

    /// The retired schemas, in file order.
    #[must_use]
    pub fn retired(&self) -> &[RetiredSchema] {
        &self.retired
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TWO: &str = r#"
[[migrator]]
schema = "tasks"
crate = "wrapt-tasks"
path = "crates/modules/tasks/wrapt-tasks"

[[migrator]]
schema = "fx_widgets"
crate = "wrapt-fixture-widgets"
path = "crates/fixtures/widgets"
"#;

    #[test]
    fn parses_entries_in_order() {
        let order = MigrationOrder::from_toml(TWO).unwrap();
        let e = order.entries();
        assert_eq!(e.len(), 2);
        assert_eq!(e[0].schema.name(), "tasks");
        assert_eq!(e[0].crate_name, "wrapt-tasks");
        assert_eq!(e[1].path, "crates/fixtures/widgets");
    }

    #[test]
    fn empty_list_is_valid() {
        assert!(
            MigrationOrder::from_toml("migrator = []")
                .unwrap()
                .entries()
                .is_empty()
        );
        assert!(MigrationOrder::from_toml("").unwrap().entries().is_empty());
    }

    #[test]
    fn rejects_unknown_keys() {
        let bad = TWO.replace("path =", "extra = 1\npath =");
        assert!(matches!(
            MigrationOrder::from_toml(&bad),
            Err(OrderError::Parse(_))
        ));
        assert!(matches!(
            MigrationOrder::from_toml("other = 1"),
            Err(OrderError::Parse(_))
        ));
    }

    #[test]
    fn rejects_duplicates_and_bad_schemas() {
        let dup_schema =
            format!("{TWO}\n[[migrator]]\nschema = \"tasks\"\ncrate = \"x\"\npath = \"p\"\n");
        assert!(matches!(
            MigrationOrder::from_toml(&dup_schema),
            Err(OrderError::DuplicateSchema(s)) if s == "tasks"
        ));
        let dup_crate = format!(
            "{TWO}\n[[migrator]]\nschema = \"notes\"\ncrate = \"wrapt-tasks\"\npath = \"p\"\n"
        );
        assert!(matches!(
            MigrationOrder::from_toml(&dup_crate),
            Err(OrderError::DuplicateCrate { .. })
        ));
        let bad = "[[migrator]]\nschema = \"app\"\ncrate = \"x\"\npath = \"p\"\n";
        assert!(matches!(
            MigrationOrder::from_toml(bad),
            Err(OrderError::Schema { .. })
        ));
    }

    const ENTRY: &str = "[[migrator]]\nschema = \"{s}\"\ncrate = \"{c}\"\npath = \"p\"\n";

    fn entry(schema: &str, krate: &str, extra: &str) -> String {
        format!(
            "{}{extra}\n",
            ENTRY.replace("{s}", schema).replace("{c}", krate)
        )
    }

    #[test]
    fn defaults_are_the_migrations_directory_and_dml() {
        let order = MigrationOrder::from_toml(TWO).unwrap();
        assert!(order.entries().iter().all(|e| e.migrations == "migrations"));
        assert!(
            order
                .entries()
                .iter()
                .all(|e| e.privileges == Privileges::Dml)
        );
    }

    #[test]
    fn one_crate_may_own_two_schemas_with_a_second_directory() {
        let text = format!(
            "{}{}",
            entry("events", "wrapt-events", ""),
            entry(
                "audit",
                "wrapt-events",
                "migrations = \"migrations-audit\"\nprivileges = \"append-only\""
            )
        );
        let order = MigrationOrder::from_toml(&text).unwrap();
        let e = order.entries();
        assert_eq!(e[0].migrations, "migrations");
        assert_eq!(e[0].privileges, Privileges::Dml);
        assert_eq!(e[1].migrations, "migrations-audit");
        assert_eq!(e[1].privileges, Privileges::AppendOnly);
    }

    #[test]
    fn a_crate_listed_twice_must_follow_the_directory_rules() {
        let second = |extra: &str| {
            format!(
                "{}{}",
                entry("events", "wrapt-events", ""),
                entry("audit", "wrapt-events", extra)
            )
        };
        // no directory: two default entries
        let err = MigrationOrder::from_toml(&second(""))
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("wrapt-events") && err.contains("default"),
            "{err}"
        );
        // a directory that is not migrations-<schema>
        let err = MigrationOrder::from_toml(&second("migrations = \"other\""))
            .unwrap_err()
            .to_string();
        assert!(err.contains("migrations-audit"), "{err}");
        // two non-default entries, none default
        let text = format!(
            "{}{}",
            entry(
                "events",
                "wrapt-events",
                "migrations = \"migrations-events\""
            ),
            entry("audit", "wrapt-events", "migrations = \"migrations-audit\"")
        );
        let err = MigrationOrder::from_toml(&text).unwrap_err().to_string();
        assert!(err.contains("exactly one"), "{err}");
        // repeated directory
        let text = format!(
            "{}{}{}",
            entry("events", "wrapt-events", ""),
            entry("audit", "wrapt-events", "migrations = \"migrations-audit\""),
            entry(
                "audit_two",
                "wrapt-events",
                "migrations = \"migrations-audit\""
            )
        );
        let err = MigrationOrder::from_toml(&text).unwrap_err().to_string();
        assert!(err.contains("migrations-audit"), "{err}");
    }

    #[test]
    fn privileges_parse_and_unknown_values_fail() {
        let ok = entry("ledger", "c", "privileges = \"append-only\"");
        assert_eq!(
            MigrationOrder::from_toml(&ok).unwrap().entries()[0].privileges,
            Privileges::AppendOnly
        );
        let ok = entry("ledger", "c", "privileges = \"dml\"");
        assert_eq!(
            MigrationOrder::from_toml(&ok).unwrap().entries()[0].privileges,
            Privileges::Dml
        );
        let bad = entry("ledger", "c", "privileges = \"read-only\"");
        assert!(matches!(
            MigrationOrder::from_toml(&bad),
            Err(OrderError::Parse(_))
        ));
    }

    const RETIRED: &str = "\n[[retired]]\nschema = \"fx_gone\"\nreason = \"Removed in a test.\"\n";

    #[test]
    fn parses_retired_schemas() {
        let order = MigrationOrder::from_toml(&format!("{TWO}{RETIRED}")).unwrap();
        let r = order.retired();
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].schema.name(), "fx_gone");
        assert_eq!(r[0].reason, "Removed in a test.");
        assert!(MigrationOrder::from_toml(TWO).unwrap().retired().is_empty());
    }

    #[test]
    fn rejects_bad_retired_entries() {
        let missing = format!("{TWO}\n[[retired]]\nschema = \"fx_gone\"\n");
        assert!(matches!(
            MigrationOrder::from_toml(&missing),
            Err(OrderError::Parse(_))
        ));
        let unknown = format!("{TWO}{RETIRED}extra = 1\n");
        assert!(matches!(
            MigrationOrder::from_toml(&unknown),
            Err(OrderError::Parse(_))
        ));
        let dup = format!("{TWO}{RETIRED}{RETIRED}");
        assert!(matches!(
            MigrationOrder::from_toml(&dup),
            Err(OrderError::DuplicateRetired(s)) if s == "fx_gone"
        ));
        let bad = format!("{TWO}\n[[retired]]\nschema = \"app\"\nreason = \"x\"\n");
        assert!(matches!(
            MigrationOrder::from_toml(&bad),
            Err(OrderError::Schema { .. })
        ));
        let live = format!("{TWO}\n[[retired]]\nschema = \"tasks\"\nreason = \"x\"\n");
        assert!(matches!(
            MigrationOrder::from_toml(&live),
            Err(OrderError::RetiredIsLive(s)) if s == "tasks"
        ));
        let empty = format!("{TWO}\n[[retired]]\nschema = \"fx_gone\"\nreason = \" \"\n");
        assert!(matches!(
            MigrationOrder::from_toml(&empty),
            Err(OrderError::EmptyReason(s)) if s == "fx_gone"
        ));
    }

    #[test]
    fn declared_parses_the_embedded_file() {
        MigrationOrder::declared().unwrap();
    }

    const FND: &str = r#"
[[migrator]]
schema = "fx_f"
crate = "cf"
path = "p/f"
plugin = "fxf"
delegates = ["fxd", "fxe"]
"#;

    #[test]
    fn delegates_are_parsed_and_default_to_none() {
        let order = MigrationOrder::from_toml(FND).unwrap();
        assert_eq!(order.entries()[0].delegates, ["fxd", "fxe"]);
        assert!(
            MigrationOrder::from_toml(TWO).unwrap().entries()[0]
                .delegates
                .is_empty()
        );
    }

    #[test]
    fn delegates_reject_the_own_plugin_a_bad_id_a_repeat_and_a_missing_plugin() {
        let with = |value: &str| FND.replace("[\"fxd\", \"fxe\"]", value);
        for bad in ["[\"fxf\"]", "[\"Bad Id\"]", "[\"fxd\", \"fxd\"]"] {
            let err = MigrationOrder::from_toml(&with(bad)).unwrap_err();
            assert!(matches!(err, OrderError::Delegates { .. }), "{bad}: {err}");
        }
        let no_plugin = FND.replace("plugin = \"fxf\"\n", "");
        assert!(matches!(
            MigrationOrder::from_toml(&no_plugin),
            Err(OrderError::Delegates { .. })
        ));
    }

    #[test]
    fn a_function_schema_belongs_to_one_entry_and_is_no_module_schema() {
        let with = |value: &str| FND.replace("delegates = [\"fxd\", \"fxe\"]", value);
        let order = MigrationOrder::from_toml(&with("api = [\"fx_f_api_v1\"]")).unwrap();
        assert_eq!(order.entries()[0].api, [Schema::new("fx_f_api_v1")]);
        assert!(
            MigrationOrder::from_toml(FND).unwrap().entries()[0]
                .api
                .is_empty()
        );
        for repeated in ["[\"fx_f\"]", "[\"fx_x\", \"fx_x\"]"] {
            let err = MigrationOrder::from_toml(&with(&format!("api = {repeated}"))).unwrap_err();
            assert!(matches!(err, OrderError::DuplicateSchema(_)), "{err}");
        }
        let err = MigrationOrder::from_toml(&with("api = [\"Bad\"]")).unwrap_err();
        assert!(matches!(err, OrderError::Schema { .. }), "{err}");
    }
}

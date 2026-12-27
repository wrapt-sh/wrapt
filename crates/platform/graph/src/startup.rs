//! Startup functions: mirror the registry into the database and check the database against it
//! (plan D3, D4).

use std::collections::{BTreeSet, HashMap, HashSet};

use sqlx::{query, query_as, query_scalar};
use wrapt_core::Ctx;
use wrapt_core::refs::keyseq;
use wrapt_db::{Db, Tx};

use crate::grants::{GrantKind, required_grants};
use crate::{Graph, GraphError, SCHEMA, StartupCheckError, StartupProblem};

/// Table privileges a role could hold; the ones `grants.toml` does not list are only warned about.
const TABLE_PRIVILEGES: [&str; 7] = [
    "SELECT",
    "INSERT",
    "UPDATE",
    "DELETE",
    "TRUNCATE",
    "REFERENCES",
    "TRIGGER",
];

fn owned_by_other(what: &str, name: &str, stored: &str, registered: &str) -> GraphError {
    GraphError::Registry(format!(
        "{what} {name} is registered by module `{registered}` but belongs to module `{stored}` in the database"
    ))
}

impl Graph {
    /// Mirrors the registry into `graph.prefix` and `graph.link_kind` in one transaction as the
    /// graph role. Rows no longer in code are left in place and logged.
    ///
    /// # Errors
    /// [`GraphError::Registry`] when an existing prefix or kind belongs to another module, an
    /// existing prefix changes its entity type, or a
    /// prefix registered for the first time already has aliases (an imported `ENG-123` would
    /// collide with its keys); a database error otherwise.
    #[tracing::instrument(
        skip_all,
        fields(
            prefixes = self.registry().prefixes().count(),
            link_kinds = self.registry().link_kinds().count()
        )
    )]
    pub async fn sync_registry(&self, db: &Db, cx: &Ctx) -> Result<(), GraphError> {
        let mut tx = Tx::begin(db, SCHEMA, cx).await?;
        for (spec, module) in self.registry().prefixes() {
            let prefix = spec.prefix.as_str();
            let stored = query!(
                "SELECT module, entity_type FROM graph.prefix WHERE prefix = $1",
                prefix
            )
            .fetch_optional(&mut *tx)
            .await?;
            match stored {
                // The stored owner may be the other member of the prefix's owner group (DR5a); it is
                // accepted and never rewritten (the upsert below leaves `module` alone).
                Some(stored) if !spec.in_owner_group(&stored.module) => {
                    return Err(owned_by_other(
                        "prefix",
                        prefix,
                        &stored.module,
                        module.module,
                    ));
                }
                Some(stored) if stored.entity_type != spec.entity_type => {
                    return Err(GraphError::Registry(format!(
                        "prefix {prefix} is registered with entity type `{}` but the database has `{}`; \
                         the entity type of an existing prefix does not change",
                        spec.entity_type, stored.entity_type
                    )));
                }
                Some(_) => {}
                None => {
                    let aliases = query_scalar!(
                        r#"SELECT count(*) AS "n!" FROM graph.alias WHERE split_part(alias, '-', 1) = $1"#,
                        prefix
                    )
                    .fetch_one(&mut *tx)
                    .await?;
                    if aliases > 0 {
                        return Err(GraphError::Registry(format!(
                            "prefix {prefix} is new but {aliases} alias(es) already use it; they would collide with its keys"
                        )));
                    }
                }
            }
            let children: Vec<String> = spec.children.iter().map(|c| c.kind.to_owned()).collect();
            query!(
                "INSERT INTO graph.prefix (prefix, module, entity_type, autodetect, children) \
                 VALUES ($1, $2, $3, $4, $5) \
                 ON CONFLICT (prefix) DO UPDATE SET autodetect = EXCLUDED.autodetect, children = EXCLUDED.children",
                prefix,
                module.module,
                spec.entity_type,
                spec.autodetect,
                &children,
            )
            .execute(&mut *tx)
            .await?;
        }
        for (spec, module) in self.registry().link_kinds() {
            let stored = query_scalar!(
                "SELECT owner_module FROM graph.link_kind WHERE kind = $1",
                spec.kind
            )
            .fetch_optional(&mut *tx)
            .await?;
            if let Some(stored) = stored
                && stored != module.module
            {
                return Err(owned_by_other(
                    "link kind",
                    spec.kind,
                    &stored,
                    module.module,
                ));
            }
            let list = |l: Option<&[&str]>| l.map(|l| l.iter().map(|s| (*s).to_owned()).collect());
            let allowed_from: Option<Vec<String>> = list(spec.allowed_from);
            let allowed_to: Option<Vec<String>> = list(spec.allowed_to);
            query!(
                "INSERT INTO graph.link_kind \
                 (kind, label, inverse_label, \"symmetric\", owner_module, allowed_from, allowed_to) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7) \
                 ON CONFLICT (kind) DO UPDATE SET label = EXCLUDED.label, \
                 inverse_label = EXCLUDED.inverse_label, \"symmetric\" = EXCLUDED.\"symmetric\", \
                 allowed_from = EXCLUDED.allowed_from, allowed_to = EXCLUDED.allowed_to",
                spec.kind,
                spec.label,
                spec.inverse_label,
                spec.symmetric,
                module.module,
                allowed_from as Option<Vec<String>>,
                allowed_to as Option<Vec<String>>,
            )
            .execute(&mut *tx)
            .await?;
        }
        let stored_prefixes = query_scalar!("SELECT prefix FROM graph.prefix")
            .fetch_all(&mut *tx)
            .await?;
        let stored_kinds = query_scalar!("SELECT kind FROM graph.link_kind")
            .fetch_all(&mut *tx)
            .await?;
        tx.commit().await?;
        for prefix in stored_prefixes {
            let known = wrapt_core::refs::Prefix::try_new(&prefix)
                .ok()
                .is_some_and(|p| self.registry().prefix(&p).is_some());
            if !known {
                tracing::warn!(%prefix, "graph.prefix row is no longer registered in code; left in place");
            }
        }
        for kind in stored_kinds {
            if self.registry().link_kind(&kind).is_none() {
                tracing::warn!(%kind, "graph.link_kind row is no longer registered in code; left in place");
            }
        }
        Ok(())
    }

    /// Checks the database against the registry and `grants.toml` and reports every problem at
    /// once: a registered prefix without its sequence, a registered module whose role does not
    /// exist, a role missing `USAGE` on schema `graph`, a table privilege from `grants.toml` or
    /// `USAGE` on the key sequence of a prefix it owns, and a `graph.prefix` row owned by another
    /// module. Extra privileges are logged as warnings.
    ///
    /// It uses the `has_*_privilege` functions, which see inherited privileges and every role.
    ///
    /// # Errors
    /// [`StartupCheckError`] listing the problems; a database failure is one of them.
    #[tracing::instrument(skip_all, fields(modules = self.registry().modules().len()))]
    pub async fn check_database(&self, db: &Db, cx: &Ctx) -> Result<(), StartupCheckError> {
        let mut problems = Vec::new();
        match Tx::begin(db, SCHEMA, cx).await {
            Ok(mut tx) => {
                if let Err(e) = self.collect_problems(&mut tx, &mut problems).await {
                    problems.push(StartupProblem::Database(
                        wrapt_db::DbError::from_sqlx(e).to_string(),
                    ));
                }
                // Read-only: nothing to commit.
                let _ = tx.rollback().await;
            }
            Err(e) => problems.push(StartupProblem::Database(e.to_string())),
        }
        if problems.is_empty() {
            Ok(())
        } else {
            tracing::warn!(problems = problems.len(), "graph startup check failed");
            Err(StartupCheckError { problems })
        }
    }

    async fn collect_problems(
        &self,
        tx: &mut Tx,
        problems: &mut Vec<StartupProblem>,
    ) -> Result<(), sqlx::Error> {
        let registry = self.registry();
        let grants = required_grants();

        // One statement for every registered key sequence: which exist.
        let sequence_names: Vec<String> = registry
            .prefixes()
            .map(|(spec, _)| keyseq::sequence_name(spec.prefix))
            .collect();
        let sequences: BTreeSet<String> = query_scalar(
            "SELECT n FROM unnest($1::text[]) AS t(n) WHERE to_regclass(n) IS NOT NULL",
        )
        .bind(&sequence_names)
        .fetch_all(&mut **tx)
        .await?
        .into_iter()
        .collect();

        // One statement for the stored owner of every registered prefix.
        let prefix_names: Vec<String> = registry
            .prefixes()
            .map(|(spec, _)| spec.prefix.as_str().to_owned())
            .collect();
        let stored_modules: HashMap<String, String> =
            query_as("SELECT prefix, module FROM graph.prefix WHERE prefix = ANY($1::text[])")
                .bind(&prefix_names)
                .fetch_all(&mut **tx)
                .await?
                .into_iter()
                .collect();

        for (spec, module) in registry.prefixes() {
            let name = keyseq::sequence_name(spec.prefix);
            if !sequences.contains(&name) {
                problems.push(StartupProblem::MissingSequence(spec.prefix));
            }
            if let Some(stored) = stored_modules.get(spec.prefix.as_str())
                && !spec.in_owner_group(stored)
            {
                problems.push(StartupProblem::PrefixOwnedByOther {
                    prefix: spec.prefix,
                    registered: module.module.to_owned(),
                    stored: stored.clone(),
                });
            }
        }

        let roles: Vec<String> = registry
            .modules()
            .iter()
            .filter(|m| m.schema != SCHEMA)
            .map(|m| m.schema.role())
            .collect();
        // One statement for every role: which of them exist.
        let existing: HashSet<String> = query_scalar(
            "SELECT r FROM unnest($1::text[]) AS t(r) WHERE to_regrole(r) IS NOT NULL",
        )
        .bind(&roles)
        .fetch_all(&mut **tx)
        .await?
        .into_iter()
        .collect();
        let live: Vec<String> = roles
            .iter()
            .filter(|r| existing.contains(*r))
            .cloned()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();

        // One statement per kind of object for every (role, object, privilege).
        let (schema_names, schema_privileges): (Vec<String>, Vec<String>) = grants
            .iter()
            .filter(|g| g.kind == GrantKind::Schema)
            .flat_map(|g| g.privileges.iter().map(|p| (g.name.clone(), p.clone())))
            .unzip();
        let schema_has: Privileges = query_as(
            "SELECT r, g.name, g.privilege, has_schema_privilege(r::name, g.name, g.privilege) \
             FROM unnest($1::text[]) AS t(r) \
             CROSS JOIN unnest($2::text[], $3::text[]) AS g(name, privilege)",
        )
        .bind(&live)
        .bind(&schema_names)
        .bind(&schema_privileges)
        .fetch_all(&mut **tx)
        .await?
        .into_iter()
        .map(|(r, n, p, has): (String, String, String, bool)| ((r, n, p), has))
        .collect();

        let table_names: Vec<String> = grants
            .iter()
            .filter(|g| g.kind == GrantKind::Table)
            .map(|g| g.name.clone())
            .collect();
        let table_has: Privileges = query_as(
            "SELECT r, q.name, p, has_table_privilege(r::name, q.name, p) \
             FROM unnest($1::text[]) AS t(r) \
             CROSS JOIN unnest($2::text[]) AS q(name) \
             CROSS JOIN unnest($3::text[]) AS pr(p)",
        )
        .bind(&live)
        .bind(&table_names)
        .bind(TABLE_PRIVILEGES.as_slice())
        .fetch_all(&mut **tx)
        .await?
        .into_iter()
        .map(|(r, n, p, has): (String, String, String, bool)| ((r, n, p), has))
        .collect();

        // Sequences that exist, with the privileges `grants.toml` lists for sequences.
        let sequence_privileges: Vec<String> = grants
            .iter()
            .filter(|g| g.kind == GrantKind::Sequence)
            .flat_map(|g| g.privileges.iter().cloned())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let existing_sequences: Vec<String> = sequences.iter().cloned().collect();
        let sequence_has: Privileges = query_as(
            "SELECT r, q.name, p, has_sequence_privilege(r::name, q.name, p) \
             FROM unnest($1::text[]) AS t(r) \
             CROSS JOIN unnest($2::text[]) AS q(name) \
             CROSS JOIN unnest($3::text[]) AS pr(p)",
        )
        .bind(&live)
        .bind(&existing_sequences)
        .bind(&sequence_privileges)
        .fetch_all(&mut **tx)
        .await?
        .into_iter()
        .map(|(r, n, p, has): (String, String, String, bool)| ((r, n, p), has))
        .collect();

        for module in registry.modules() {
            if module.schema == SCHEMA {
                continue;
            }
            let role = module.schema.role();
            if !existing.contains(&role) {
                problems.push(StartupProblem::RoleMissing(role));
                continue;
            }
            let held = |map: &Privileges, object: &str, privilege: &str| {
                map.get(&(role.clone(), object.to_owned(), privilege.to_owned()))
                    .copied()
            };
            for grant in grants {
                match grant.kind {
                    GrantKind::Schema => {
                        for privilege in &grant.privileges {
                            if held(&schema_has, &grant.name, privilege) != Some(true) {
                                problems.push(StartupProblem::MissingSchemaUsage {
                                    role: role.clone(),
                                });
                            }
                        }
                    }
                    GrantKind::Table => {
                        for privilege in TABLE_PRIVILEGES {
                            let listed = grant.privileges.iter().any(|p| p == privilege);
                            let has = held(&table_has, &grant.name, privilege) == Some(true);
                            if listed && !has {
                                problems.push(StartupProblem::MissingTablePrivilege {
                                    role: role.clone(),
                                    table: grant.name.clone(),
                                    privilege: privilege.to_owned(),
                                });
                            } else if has && !listed {
                                tracing::warn!(%role, table = %grant.name, privilege, "extra privilege on a graph table");
                            }
                        }
                    }
                    GrantKind::Sequence => {
                        for spec in module.prefixes {
                            let name = keyseq::sequence_name(spec.prefix);
                            if !sequences.contains(&name) {
                                continue;
                            }
                            for privilege in &grant.privileges {
                                if held(&sequence_has, &name, privilege) != Some(true) {
                                    problems.push(StartupProblem::MissingSequencePrivilege {
                                        role: role.clone(),
                                        sequence: name.clone(),
                                        prefix: spec.prefix,
                                    });
                                }
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

/// `has_*_privilege` results by (role, object, privilege).
type Privileges = HashMap<(String, String, String), bool>;

//! The content tier of the install flow and the content registry (PL6 T3).
//!
//! * [`validate_staged`] runs the SDK's content validation on an extracted tree before anything
//!   is published, plus the semantic check of loop templates through the [`TemplateValidator`]
//!   port (amendment A8);
//! * [`effective`] turns the manifest and the validated content into the permission lists the
//!   admin approves: every executable source and the whole `harness` block count (amendment A7);
//! * the [`ContentRegistry`] implementation reads the installed version's manifest and the
//!   by-hash directory on every call (no tables, no state beyond a parse cache keyed by hash);
//! * [`Plugins::notify_content`] tells the [`ContentSink`]s after a change.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_plugin_sdk::content::{self, ContentRefusal, Validated};
use wrapt_plugin_sdk::manifest::{Harness, Manifest, Permissions};
use wrapt_plugin_sdk::refusal::Refusal;
use wrapt_plugins_api::{
    AgentConfigPiece, ContentBundle, ContentFilter, ContentPieces, ContentRegistry, CoreInputs,
    DroppedPiece, HookPiece, McpServerPiece, PluginState, PluginsError, SettingsPiece,
    SkillFilePiece, SkillPiece, TemplatePiece, TemplateValidator, TokenDeclaration, TokenPiece,
    UnmetRequirement,
};

use crate::error::{db, internal, refusal, sqlx_err};
use crate::repo::{self, PluginRow};
use crate::service::{Plugins, gate_admin_read};

const CONTENT: &str = "content";

/// Validates the tree of a content plugin and returns what it holds. Blocking.
pub(crate) fn validate_staged(
    manifest: &Manifest,
    tree: &Path,
    validator: Option<&Arc<dyn TemplateValidator>>,
) -> Result<Validated, Refusal> {
    let validated = content::validate_tree(manifest, tree).map_err(Refusal::from_content)?;
    if !validated.loop_templates.is_empty() {
        let Some(validator) = validator else {
            return Err(Refusal::ValidatorUnavailable);
        };
        let mut problems = Vec::new();
        for t in &validated.loop_templates {
            if let Err(reason) = validator.validate(&t.source) {
                problems.push(ContentRefusal {
                    code: "content_invalid",
                    path: t.path.clone(),
                    pointer: String::new(),
                    reason,
                });
            }
        }
        if problems.is_empty() {
            let sources: Vec<String> = validated
                .loop_templates
                .iter()
                .map(|t| t.source.clone())
                .collect();
            if let Err(reason) = validator.validate_all(&sources) {
                problems.push(ContentRefusal {
                    code: "content_invalid",
                    path: "templates/loops".to_owned(),
                    pointer: String::new(),
                    reason,
                });
            }
        }
        if !problems.is_empty() {
            return Err(Refusal::from_content(problems));
        }
    }
    Ok(validated)
}

/// The refusal for a failed content validation: the code is the first problem's (so a secret
/// literal is `harness_secret_literal`), the details list every problem.
pub(crate) fn content_error(r: &Refusal) -> PluginsError {
    match r {
        Refusal::ContentInvalid(items) if !items.is_empty() => {
            let details: Vec<serde_json::Value> = items
                .iter()
                .map(|i| {
                    serde_json::json!({
                        "code": i.code,
                        "path": i.path,
                        "pointer": i.pointer,
                        "reason": i.reason,
                    })
                })
                .collect();
            PluginsError::Refused {
                code: items[0].code,
                message: r.to_string(),
                details: Some(serde_json::json!({ "problems": details })),
            }
        }
        other => refusal(other),
    }
}

/// The permission lists of a content plugin as the admin approves them: the manifest's lists
/// plus what the content brings. Egress hosts and credential ids of the harness join `egress` and
/// `secrets`; the other lists (`commands`, `mcp_servers`, `steps`, `onboarding`, `tools`) exist
/// only for content. Commands are normalised and counted across every source, whatever file or
/// block declares them, so moving a command between files changes nothing and adding one anywhere
/// widens.
pub(crate) struct Effective {
    pub permissions: Permissions,
    pub extras: BTreeMap<&'static str, Vec<String>>,
}

fn sorted(set: BTreeSet<String>) -> Vec<String> {
    set.into_iter().collect()
}

/// What the permission review records for a credential: `<id>:<provider>:<level>:<kind>`, so a
/// change of provider, level or kind is a widening that needs approval (a credential delivers a
/// person's key to the thread). Rows stored before this format hold the bare id; see
/// [`Effective::diff`].
fn credential_record(c: &wrapt_plugin_sdk::manifest::HarnessCredential) -> String {
    format!(
        "{}:{}:{}:{}",
        c.id,
        c.provider.as_deref().unwrap_or(""),
        serde_json::to_value(c.level)
            .ok()
            .and_then(|v| v.as_str().map(str::to_owned))
            .unwrap_or_default(),
        serde_json::to_value(c.kind)
            .ok()
            .and_then(|v| v.as_str().map(str::to_owned))
            .unwrap_or_default(),
    )
}

pub(crate) fn effective(manifest: &Manifest, v: Option<&Validated>) -> Effective {
    let mut permissions = manifest.permissions.clone();
    let mut extras: BTreeMap<&'static str, Vec<String>> = BTreeMap::new();
    if let Some(v) = v {
        let mut egress: BTreeSet<String> = permissions.egress.iter().cloned().collect();
        let mut secrets: BTreeSet<String> = permissions.secrets.iter().cloned().collect();
        let mut onboarding = BTreeSet::new();
        let mut steps = BTreeSet::new();
        let mut tools = BTreeSet::new();
        if let Some(h) = &v.harness {
            egress.extend(h.egress.iter().map(|e| e.host.clone()));
            secrets.extend(h.credentials.iter().map(credential_record));
            onboarding.extend(h.onboarding.iter().map(|o| o.id.clone()));
            for s in &h.steps {
                steps.insert(match &s.run {
                    wrapt_plugin_sdk::manifest::StepRun::Builtin { builtin } => {
                        format!("{}: builtin {builtin}", s.id)
                    }
                    wrapt_plugin_sdk::manifest::StepRun::Argv { .. } => {
                        format!("{}: argv", s.id)
                    }
                });
            }
            tools.extend(
                h.tools
                    .iter()
                    .map(|t| format!("{} {} {}", t.id, t.url, t.sha256)),
            );
        }
        permissions.egress = sorted(egress);
        permissions.secrets = sorted(secrets);
        let commands: BTreeSet<String> = content::executable_commands(v)
            .into_iter()
            .map(|c| {
                format!(
                    "{}: {}: {}",
                    format!("{:?}", c.kind).to_lowercase(),
                    c.id,
                    c.command
                )
            })
            .collect();
        let mcp: BTreeSet<String> = v
            .mcp_servers
            .iter()
            .map(|m| {
                format!(
                    "{} {}",
                    m.server.id,
                    m.server.url.as_deref().unwrap_or("stdio")
                )
            })
            .collect();
        for (name, set) in [
            ("commands", commands),
            ("mcp_servers", mcp),
            ("steps", steps),
            ("onboarding", onboarding),
            ("tools", tools),
        ] {
            if !set.is_empty() {
                extras.insert(name, sorted(set));
            }
        }
    }
    if !manifest.uses.settings.is_empty() {
        let keys = manifest.uses.settings.iter().cloned().collect();
        extras.insert("uses_settings", sorted(keys));
    }
    if !manifest.uses.contracts.is_empty() {
        let contracts = manifest.uses.contracts.iter();
        let contracts = contracts.map(|(name, major)| format!("{name} {major}"));
        extras.insert("uses_contracts", sorted(contracts.collect()));
    }
    Effective {
        permissions,
        extras,
    }
}

impl Effective {
    /// The permissions JSON recorded and shown: the manifest's lists plus the content's lists.
    pub(crate) fn to_json(&self) -> serde_json::Value {
        let mut v = serde_json::to_value(&self.permissions).unwrap_or_default();
        if let Some(map) = v.as_object_mut() {
            for (k, list) in &self.extras {
                map.insert((*k).to_owned(), serde_json::json!(list));
            }
        }
        v
    }

    /// What the digest covers: the extras ride in the `settings` list under a prefix, so a change
    /// anywhere changes the digest the admin approves.
    pub(crate) fn digest_permissions(&self) -> Permissions {
        let mut p = self.permissions.clone();
        for (k, list) in &self.extras {
            p.settings
                .extend(list.iter().map(|entry| format!("content.{k}: {entry}")));
        }
        p
    }

    /// The per-list change against `old` (`None`: a new install), manifest lists and extras.
    pub(crate) fn diff(
        &self,
        old: Option<&Effective>,
    ) -> wrapt_plugin_sdk::marketplace::PermissionDiff {
        // A secret stored as a bare credential id (before the record format) equals the same
        // declaration in the new format: it stands for every new record that starts with it.
        let normalised = old.map(|o| {
            let mut p = o.permissions.clone();
            p.secrets = o
                .permissions
                .secrets
                .iter()
                .flat_map(|stored| {
                    let prefix = format!("{stored}:");
                    // The installed declaration decides: when it already lists a record for this
                    // id, the bare entry is a manifest secret, not a legacy credential id.
                    let declared_as_record =
                        o.permissions.secrets.iter().any(|s| s.starts_with(&prefix));
                    if declared_as_record {
                        return vec![stored.clone()];
                    }
                    let records: Vec<String> = self
                        .permissions
                        .secrets
                        .iter()
                        .filter(|new| !stored.contains(':') && new.starts_with(&prefix))
                        .cloned()
                        .collect();
                    if records.is_empty() {
                        vec![stored.clone()]
                    } else {
                        records
                    }
                })
                .collect();
            p
        });
        let mut out =
            wrapt_plugin_sdk::marketplace::permission_diff(normalised.as_ref(), &self.permissions);
        let none = BTreeMap::new();
        let before = old.map_or(&none, |o| &o.extras);
        for name in before
            .keys()
            .chain(self.extras.keys())
            .collect::<BTreeSet<_>>()
        {
            let old_set: BTreeSet<&String> = before.get(name).into_iter().flatten().collect();
            let new_set: BTreeSet<&String> = self.extras.get(name).into_iter().flatten().collect();
            let added: Vec<String> = new_set.difference(&old_set).map(|s| (*s).clone()).collect();
            let removed: Vec<String> = old_set.difference(&new_set).map(|s| (*s).clone()).collect();
            if !added.is_empty() || !removed.is_empty() {
                out.lists.insert(
                    (*name).to_owned(),
                    wrapt_plugin_sdk::marketplace::ListDiff { added, removed },
                );
            }
        }
        out
    }
}

fn skill_piece(s: &content::Skill) -> SkillPiece {
    SkillPiece {
        name: s.name.clone(),
        dir: s.dir.clone(),
        description: s.description.clone(),
        digest: s.digest.clone(),
        size: s.size as u64,
        files: s
            .files
            .iter()
            .map(|f| SkillFilePiece {
                path: f.path.clone(),
                executable: f.executable,
                content: f.content.clone(),
            })
            .collect(),
    }
}

/// The pieces of validated content, with what the core owns dropped and the requirements nothing
/// satisfies.
fn pieces_of(
    v: &Validated,
    core: &CoreInputs,
) -> (ContentPieces, Vec<DroppedPiece>, Vec<UnmetRequirement>) {
    let mut dropped = Vec::new();
    let mut unmet = Vec::new();
    let mut harness: Option<Harness> = v.harness.clone();
    if let Some(h) = harness.as_mut() {
        let mut drop = |kind: &str, id: &str| {
            tracing::warn!(
                kind,
                id,
                "a harness piece is dropped: the core owns that id"
            );
            dropped.push(DroppedPiece {
                kind: kind.to_owned(),
                id: id.to_owned(),
            });
        };
        h.steps.retain(|s| {
            let own = core.step_ids.contains(&s.id);
            if own {
                drop("step", &s.id);
            }
            !own
        });
        h.credentials.retain(|c| {
            let own = core.credential_ids.contains(&c.id);
            if own {
                drop("credential", &c.id);
            }
            !own
        });
        h.onboarding.retain(|o| {
            let own = core.onboarding_ids.contains(&o.id);
            if own {
                drop("onboarding", &o.id);
            }
            !own
        });
    }
    if let Some(h) = &harness {
        for c in &h.credentials {
            let satisfied = c
                .provider
                .as_ref()
                .is_some_and(|p| core.satisfied_providers.contains(p));
            if !satisfied {
                unmet.push(UnmetRequirement {
                    kind: "credential".to_owned(),
                    id: c.id.clone(),
                    reason: "no provider satisfies it".to_owned(),
                });
            }
        }
    }
    let skills = v
        .skills
        .iter()
        .filter(|s| {
            let own = core.skill_names.contains(&s.name);
            if own {
                tracing::warn!(skill = %s.name, "a skill is dropped: a built-in skill has that name");
                dropped.push(DroppedPiece {
                    kind: "skill".to_owned(),
                    id: s.name.clone(),
                });
            }
            !own
        })
        .map(skill_piece)
        .collect();
    let template = |t: &content::TemplateFile| TemplatePiece {
        path: t.path.clone(),
        source: t.source.clone(),
    };
    let pieces = ContentPieces {
        skills,
        tokens: v
            .tokens
            .iter()
            .map(|t| TokenPiece {
                path: t.path.clone(),
                declarations: t
                    .declarations
                    .iter()
                    .map(|(n, val)| TokenDeclaration {
                        name: n.clone(),
                        value: val.clone(),
                    })
                    .collect(),
                source: t.source.clone(),
            })
            .collect(),
        agent_config: v
            .agent_config
            .iter()
            .map(|a| AgentConfigPiece {
                path: a.path.clone(),
                markdown: a.markdown.clone(),
            })
            .collect(),
        settings: v.settings.as_ref().map(|s| SettingsPiece {
            path: s.path.clone(),
            value: s.value.clone(),
        }),
        hooks: v
            .hooks
            .iter()
            .map(|h| HookPiece {
                origin: h.origin.clone(),
                event: h.hook.event.clone(),
                command: h.hook.command.clone(),
            })
            .collect(),
        mcp_servers: v
            .mcp_servers
            .iter()
            .map(|m| McpServerPiece {
                origin: m.origin.clone(),
                server: serde_json::to_value(&m.server).unwrap_or_default(),
            })
            .collect(),
        templates: v.templates.iter().map(template).collect(),
        loop_templates: v.loop_templates.iter().map(template).collect(),
        harness: harness.and_then(|h| serde_json::to_value(h).ok()),
    };
    (pieces, dropped, unmet)
}

fn is_hash(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn stored_files_invalid(reason: &str) -> PluginsError {
    content_error(&Refusal::from_content(vec![ContentRefusal {
        code: "content_invalid",
        path: String::new(),
        pointer: String::new(),
        reason: reason.to_owned(),
    }]))
}

impl Plugins {
    /// The validated content of an installed version: the stored manifest and the by-hash
    /// directory, parsed once per hash.
    pub(crate) async fn validated_of(
        &self,
        tx: &mut Tx,
        id: &str,
        version: &str,
    ) -> Result<(Manifest, String, Arc<Validated>), PluginsError> {
        let manifest: Manifest = repo::version_manifest(tx, id, version)
            .await
            .map_err(sqlx_err)?
            .and_then(|v| serde_json::from_value(v).ok())
            .ok_or_else(|| stored_files_invalid("the stored manifest is missing"))?;
        let sha = repo::recorded_sha(tx, id, version)
            .await
            .map_err(sqlx_err)?
            .filter(|s| is_hash(s))
            .ok_or_else(|| stored_files_invalid("the stored content hash is missing"))?;
        let cached = self
            .cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&sha)
            .cloned();
        if let Some(v) = cached {
            return Ok((manifest, sha, v));
        }
        let dir = self.deps.policy.store_dir().join("by-hash").join(&sha);
        let m = manifest.clone();
        let v = tokio::task::spawn_blocking(move || {
            if dir.is_dir() {
                content::validate_tree(&m, &dir).map_err(Refusal::from_content)
            } else {
                Err(Refusal::from_content(vec![ContentRefusal {
                    code: "content_invalid",
                    path: String::new(),
                    pointer: String::new(),
                    reason: "the stored files are missing".to_owned(),
                }]))
            }
        })
        .await
        .map_err(|e| internal(&e))?
        .map_err(|r| content_error(&r))?;
        let v = Arc::new(v);
        self.cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(sha.clone(), v.clone());
        Ok((manifest, sha, v))
    }

    async fn bundle_of(&self, tx: &mut Tx, row: &PluginRow) -> Result<ContentBundle, PluginsError> {
        self.bundle_of_version(tx, row, &row.installed_version.clone())
            .await
    }

    async fn bundle_of_version(
        &self,
        tx: &mut Tx,
        row: &PluginRow,
        version: &str,
    ) -> Result<ContentBundle, PluginsError> {
        let (_manifest, sha, v) = self.validated_of(tx, &row.id, version).await?;
        let (pieces, dropped, unmet) = pieces_of(&v, &self.deps.core);
        Ok(ContentBundle {
            plugin_id: row.id.clone(),
            version: version.to_owned(),
            sha256: sha,
            kind: row.kind.clone(),
            state: PluginState::parse(&row.state).unwrap_or(PluginState::Disabled),
            shadowed: false,
            pieces,
            dropped,
            unmet,
        })
    }

    /// The registered content of one content plugin for the admin (any state but purged).
    pub(crate) async fn content_view(
        &self,
        cx: &Ctx,
        id: &str,
    ) -> Result<ContentBundle, PluginsError> {
        gate_admin_read(cx)?;
        let mut tx = self.begin(cx).await?;
        let rows = self.rows(&mut tx, false).await.map_err(sqlx_err)?;
        let result = match rows.iter().find(|r| r.id == id && r.tier == CONTENT) {
            Some(row) if row.state != PluginState::Purged.as_str() => {
                self.bundle_of(&mut tx, row).await
            }
            _ => Err(PluginsError::NotFound),
        };
        tx.rollback().await.map_err(|e| db(&e))?;
        result
    }

    /// Tells every sink about the plugin's content now: `Some` when it is enabled, `None`
    /// otherwise (including a purged or failing plugin). Never fails the change.
    pub(crate) async fn notify_content(&self, cx: &Ctx, id: &str) {
        if self.deps.sinks.is_empty() {
            return;
        }
        let bundle = match self.enabled_bundle(cx, id).await {
            Ok(b) => b,
            Err(e) => {
                tracing::error!(plugin = id, error = %e, "reading a plugin's content for its sinks failed");
                None
            }
        };
        for sink in &self.deps.sinks {
            sink.on_change(id, bundle.as_ref());
        }
    }

    /// The content of one installed version of a content plugin in any state but purged, from
    /// the by-hash directory the upgrade kept. `None` when the plugin, the version or its files
    /// are gone.
    async fn bundle_at_version(
        &self,
        cx: &Ctx,
        id: &str,
        version: &str,
    ) -> Result<Option<ContentBundle>, PluginsError> {
        let mut tx = self.begin(cx).await?;
        let rows = self.rows(&mut tx, false).await.map_err(sqlx_err)?;
        let result = match rows
            .iter()
            .find(|r| r.id == id && r.tier == CONTENT && r.state != PluginState::Purged.as_str())
        {
            Some(row) => {
                let sha = repo::recorded_sha(&mut tx, id, version)
                    .await
                    .map_err(sqlx_err)?
                    .filter(|s| is_hash(s));
                match sha {
                    Some(sha)
                        if self
                            .deps
                            .policy
                            .store_dir()
                            .join("by-hash")
                            .join(&sha)
                            .is_dir() =>
                    {
                        self.bundle_of_version(&mut tx, row, version)
                            .await
                            .map(Some)
                    }
                    _ => Ok(None),
                }
            }
            None => Ok(None),
        };
        tx.rollback().await.map_err(|e| db(&e))?;
        result
    }

    async fn enabled_bundle(
        &self,
        cx: &Ctx,
        id: &str,
    ) -> Result<Option<ContentBundle>, PluginsError> {
        let mut tx = self.begin(cx).await?;
        let rows = self.rows(&mut tx, false).await.map_err(sqlx_err)?;
        let result = match rows
            .iter()
            .find(|r| r.id == id && r.tier == CONTENT && r.state == PluginState::Enabled.as_str())
        {
            Some(row) => self.bundle_of(&mut tx, row).await.map(Some),
            None => Ok(None),
        };
        tx.rollback().await.map_err(|e| db(&e))?;
        result
    }
}

#[async_trait]
impl ContentRegistry for Plugins {
    async fn bundles(
        &self,
        cx: &Ctx,
        filter: &ContentFilter,
    ) -> Result<Vec<ContentBundle>, PluginsError> {
        let mut tx = self.begin(cx).await?;
        let rows = self.rows(&mut tx, false).await.map_err(sqlx_err)?;
        let mut out = Vec::new();
        for row in rows.iter().filter(|r| {
            r.tier == CONTENT
                && r.state == PluginState::Enabled.as_str()
                && filter.kind.as_ref().is_none_or(|k| *k == r.kind)
        }) {
            match self.bundle_of(&mut tx, row).await {
                Ok(b) if filter.include_shadowed || !b.shadowed => out.push(b),
                Ok(_) => {}
                Err(e) => {
                    tracing::error!(plugin = %row.id, error = %e, "a plugin's content cannot be read; it is left out");
                }
            }
        }
        tx.rollback().await.map_err(|e| db(&e))?;
        Ok(out)
    }

    async fn bundle(
        &self,
        cx: &Ctx,
        plugin_id: &str,
    ) -> Result<Option<ContentBundle>, PluginsError> {
        self.enabled_bundle(cx, plugin_id).await
    }

    async fn bundle_at(
        &self,
        cx: &Ctx,
        plugin_id: &str,
        version: &str,
    ) -> Result<Option<ContentBundle>, PluginsError> {
        self.bundle_at_version(cx, plugin_id, version).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn effective_with_secrets(secrets: &[&str]) -> Effective {
        Effective {
            permissions: Permissions {
                secrets: secrets.iter().map(|s| (*s).to_owned()).collect(),
                ..Permissions::default()
            },
            extras: BTreeMap::new(),
        }
    }

    #[test]
    fn a_stored_bare_credential_id_equals_the_same_declaration_in_the_new_format() {
        // Rows stored before OS7d recorded the bare id; the same declaration must not look like
        // a widening just because the record format gained provider, level and kind.
        let old = effective_with_secrets(&["acme", "other"]);
        let new = effective_with_secrets(&["acme:acme:person:api_key", "other:p:person:api_key"]);
        assert!(!new.diff(Some(&old)).widened());
        // A credential the old row did not have is a widening, whatever its shape.
        let more = effective_with_secrets(&["acme:acme:person:api_key", "third:p:person:api_key"]);
        let diff = more.diff(Some(&old));
        assert!(diff.widened());
        assert_eq!(diff.lists["secrets"].added, ["third:p:person:api_key"]);
        // A manifest secret that is not a credential record is compared as it always was.
        let old = effective_with_secrets(&["VAULT_KEY"]);
        assert!(
            !effective_with_secrets(&["VAULT_KEY"])
                .diff(Some(&old))
                .widened()
        );
        assert!(
            effective_with_secrets(&["VAULT_KEY", "NEW_KEY"])
                .diff(Some(&old))
                .widened()
        );
    }

    #[test]
    fn a_provider_change_behind_a_bare_manifest_secret_is_a_widening() {
        // v1 declares the manifest secret "key" and a credential "key" for acme; v2 drops the
        // bare permission and points the credential at globex. The installed declaration already
        // has the record form, so the bare "key" is a manifest secret, not a legacy credential id.
        let old = effective_with_secrets(&["key", "key:acme:person:api_key"]);
        let new = effective_with_secrets(&["key:globex:person:api_key"]);
        let diff = new.diff(Some(&old));
        assert!(diff.widened());
        assert_eq!(diff.lists["secrets"].added, ["key:globex:person:api_key"]);
    }
}

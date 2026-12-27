//! A fake plugin content registry for the Threads tests: installs, upgrades and purges harness
//! bundles by plugin and version, and records which projects it was asked about.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::sync::Mutex;

use async_trait::async_trait;
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_plugins_api::{
    AgentConfigPiece, ContentBundle, ContentPieces, HookPiece, McpServerPiece, PluginState,
    SettingsPiece, SkillFilePiece, SkillPiece,
};
use wrapt_threads::HarnessSource;
use wrapt_threads_api::ThreadsError;

struct State {
    /// Every version ever installed and not purged.
    store: Vec<ContentBundle>,
    /// plugin id -> the current (enabled) version.
    current: Vec<(String, String)>,
    asked: Vec<Option<Uuid>>,
    /// Plugins that do not apply to this project.
    excluded: Vec<(String, Uuid)>,
}

pub struct FakeHarness(Mutex<State>);

impl Default for FakeHarness {
    fn default() -> Self {
        Self(Mutex::new(State {
            store: Vec::new(),
            current: Vec::new(),
            asked: Vec::new(),
            excluded: Vec::new(),
        }))
    }
}

impl FakeHarness {
    /// Installs (or upgrades to) a bundle: it becomes current, older versions stay in the store.
    pub fn install(&self, bundle: ContentBundle) {
        let mut s = self.0.lock().unwrap();
        s.current.retain(|(p, _)| *p != bundle.plugin_id);
        s.current
            .push((bundle.plugin_id.clone(), bundle.version.clone()));
        s.store.push(bundle);
    }

    /// Removes the plugin and every version of it (a purge).
    pub fn purge(&self, plugin: &str) {
        let mut s = self.0.lock().unwrap();
        s.store.retain(|b| b.plugin_id != plugin);
        s.current.retain(|(p, _)| p != plugin);
    }

    /// Disables the plugin: it no longer applies to new threads; pinned versions stay.
    pub fn disable(&self, plugin: &str) {
        self.0.lock().unwrap().current.retain(|(p, _)| p != plugin);
    }

    /// The plugin does not apply to threads of this project.
    pub fn exclude(&self, plugin: &str, project: Uuid) {
        self.0
            .lock()
            .unwrap()
            .excluded
            .push((plugin.to_owned(), project));
    }

    /// The projects `applicable` was called with.
    pub fn asked(&self) -> Vec<Option<Uuid>> {
        self.0.lock().unwrap().asked.clone()
    }
}

#[async_trait]
impl HarnessSource for FakeHarness {
    async fn applicable(
        &self,
        _cx: &Ctx,
        project: Option<Uuid>,
    ) -> Result<Vec<ContentBundle>, ThreadsError> {
        let mut s = self.0.lock().unwrap();
        s.asked.push(project);
        let mut out: Vec<ContentBundle> = s
            .current
            .iter()
            .filter(|(p, _)| {
                !project.is_some_and(|pr| s.excluded.iter().any(|(ep, ex)| ep == p && *ex == pr))
            })
            .filter_map(|(p, v)| {
                s.store
                    .iter()
                    .find(|b| b.plugin_id == *p && b.version == *v)
                    .cloned()
            })
            .collect();
        out.sort_by(|a, b| a.plugin_id.cmp(&b.plugin_id));
        Ok(out)
    }

    async fn pinned(
        &self,
        _cx: &Ctx,
        plugin: &str,
        version: &str,
    ) -> Result<Option<ContentBundle>, ThreadsError> {
        Ok(self
            .0
            .lock()
            .unwrap()
            .store
            .iter()
            .find(|b| b.plugin_id == plugin && b.version == version)
            .cloned())
    }
}

pub const SKILL_BODY: &str = "---\nname: triage-notes\ndescription: Triage notes.\n---\n\nRead.\n";

/// A harness bundle with one skill, one agent-config file, a settings fragment, an MCP server, a
/// hook and a harness block with a step, a repository key and an egress host. `sha` is the
/// content hash; a different one per version.
pub fn bundle(plugin: &str, version: &str, sha: char) -> ContentBundle {
    let sha256 = sha.to_string().repeat(64);
    ContentBundle {
        plugin_id: plugin.to_owned(),
        version: version.to_owned(),
        sha256: sha256.clone(),
        kind: "harness".into(),
        state: PluginState::Enabled,
        shadowed: false,
        pieces: ContentPieces {
            skills: vec![SkillPiece {
                name: "triage-notes".into(),
                dir: "skills/triage-notes".into(),
                description: "Triage notes.".into(),
                digest: sha.to_string().repeat(63) + "1",
                size: 62,
                files: vec![SkillFilePiece {
                    path: "SKILL.md".into(),
                    executable: false,
                    content: format!("{SKILL_BODY}version {version}\n"),
                }],
            }],
            agent_config: vec![AgentConfigPiece {
                path: "agent/AGENTS.md".into(),
                markdown: format!("# Rules {version}\n"),
            }],
            settings: Some(SettingsPiece {
                path: "agent/managed-settings.json".into(),
                value: json!({"env": {"ACME_MODE": "on"}}),
            }),
            hooks: vec![HookPiece {
                origin: "wrapt-plugin.json".into(),
                event: "SessionStart".into(),
                command: "acme-hook start".into(),
            }],
            mcp_servers: vec![McpServerPiece {
                origin: "wrapt-plugin.json".into(),
                server: json!({
                    "id": "acme-docs", "command": "acme-mcp", "args": ["--stdio"],
                    "env": {
                        "ACME_KEY": {"credential": "acme-key", "field": "value"},
                        "ACME_REGION": {"literal": "eu"}
                    }
                }),
            }],
            harness: Some(harness_block()),
            ..ContentPieces::default()
        },
        dropped: Vec::new(),
        unmet: Vec::new(),
    }
}

pub fn harness_block() -> Value {
    json!({
        "steps": [{
            "id": "bootstrap", "phase": "before_agent", "title": "Bootstrap Acme",
            "when": {"repository_key": "acme"}, "run": {"argv": ["acme", "init"]},
            "timeout_secs": 120
        }],
        "repository": [{"key": "acme", "type": "bool", "description": "Use Acme"}],
        "egress": [{"host": "api.acme.example"}]
    })
}

/// One `harness.credentials[]` entry of a person-level credential satisfied by `provider`.
pub fn credential(id: &str, provider: &str, env: &[(&str, &str)]) -> Value {
    let env: serde_json::Map<String, Value> = env
        .iter()
        .map(|(name, field)| ((*name).to_owned(), json!(field)))
        .collect();
    json!({
        "id": id, "label": format!("{id} key"), "kind": "api_key", "level": "person",
        "env": env, "provider": provider
    })
}

/// A harness bundle that brings only credentials (no skills, steps or other content).
#[allow(clippy::needless_pass_by_value)]
pub fn credentials_bundle(
    plugin: &str,
    version: &str,
    sha: char,
    credentials: Vec<Value>,
) -> ContentBundle {
    ContentBundle {
        plugin_id: plugin.to_owned(),
        version: version.to_owned(),
        sha256: sha.to_string().repeat(64),
        kind: "harness".into(),
        state: PluginState::Enabled,
        shadowed: false,
        pieces: ContentPieces {
            harness: Some(json!({ "credentials": credentials })),
            ..ContentPieces::default()
        },
        dropped: Vec::new(),
        unmet: Vec::new(),
    }
}

/// `acme-harness` with one person-level credential, `acme-key`, of the provider `acme`.
pub fn acme(version: &str, sha: char) -> ContentBundle {
    credentials_bundle(
        "acme-harness",
        version,
        sha,
        vec![credential(
            "acme-key",
            "acme",
            &[("ACME_API_TOKEN", "token"), ("ACME_API_URL", "base_url")],
        )],
    )
}

//! The ADR-0051 v1 repository configuration and its devcontainer JSONC fallback.
//! Errors deliberately omit input values: configuration can contain credentials in env.

use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer};
use serde_json::Value;

/// Supported repository configuration. Unknown keys are ignored for forward compatibility.
#[derive(Clone, Default, Deserialize)]
pub struct ThreadYaml {
    /// Schema version; the reader accepts only 1.
    pub version: u64,
    /// Suggested machine size (the control plane decides allocation).
    #[serde(default)]
    pub size: Option<String>,
    /// Commands run once per workspace.
    #[serde(default, deserialize_with = "commands")]
    pub setup: Vec<String>,
    /// Commands run on each machine start.
    #[serde(default, deserialize_with = "commands")]
    pub start: Vec<String>,
    /// Declared development ports.
    #[serde(default)]
    pub ports: Vec<Port>,
    /// Images pulled before first setup.
    #[serde(default)]
    pub images: Vec<String>,
    /// Environment merged in repository order and exported to setup/start.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Parsed declarations only; credential injection belongs to SV3.
    #[serde(default)]
    pub secrets: Vec<RepoSecret>,
    /// Repository's requested additional domains, reported to the core.
    #[serde(default)]
    pub egress: Vec<String>,
    /// Per-plugin harness blocks (PL6): `harness.<plugin>.<key>`. Read
    /// leniently: a block that is not a map of maps is ignored, never an error.
    #[serde(default, deserialize_with = "harness_blocks")]
    pub harness: BTreeMap<String, BTreeMap<String, Value>>,
}

impl ThreadYaml {
    /// Whether the repository sets `harness.<plugin>.<key>: true`.
    #[must_use]
    pub fn harness_flag(&self, plugin: &str, key: &str) -> bool {
        self.harness
            .get(plugin)
            .and_then(|block| block.get(key))
            .is_some_and(|v| v == &Value::Bool(true))
    }
}

impl ThreadYaml {
    /// The repository's opt-in per harness (OS7d-1): harness id to `true` for every block that
    /// has a key set to `true`.
    #[must_use]
    pub fn harness_opt_in(&self) -> BTreeMap<String, bool> {
        self.harness
            .iter()
            .filter(|(_, block)| block.values().any(|v| v == &Value::Bool(true)))
            .map(|(id, _)| (id.clone(), true))
            .collect()
    }
}

fn harness_blocks<'de, D: Deserializer<'de>>(
    d: D,
) -> Result<BTreeMap<String, BTreeMap<String, Value>>, D::Error> {
    let value = Value::deserialize(d).unwrap_or(Value::Null);
    let Value::Object(plugins) = value else {
        return Ok(BTreeMap::new());
    };
    Ok(plugins
        .into_iter()
        .filter_map(|(plugin, block)| match block {
            Value::Object(keys) => Some((plugin, keys.into_iter().collect())),
            _ => None,
        })
        .collect())
}

/// A declared development port.
#[derive(Clone, Deserialize)]
pub struct Port {
    /// TCP port.
    pub port: u16,
    /// Optional display label.
    #[serde(default)]
    pub label: Option<String>,
    /// Whether a preview is requested.
    #[serde(default)]
    pub preview: bool,
}

/// An unresolved repository secret declaration; never exported by G6.
#[derive(Clone, Deserialize)]
pub struct RepoSecret {
    /// Environment variable requested by the repository.
    pub name: String,
    /// Reference to the secret store, not its value.
    pub from: String,
}

/// A safe configuration error that contains no YAML/JSON values.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct ConfigError(String);

impl ThreadYaml {
    /// Parse thread.yaml, requiring the v1 schema.
    ///
    /// # Errors
    /// Rejects malformed configuration, unsupported versions and invalid env identifiers.
    pub fn parse(text: &str) -> Result<Self, ConfigError> {
        let config: Self = serde_norway::from_str(text)
            .map_err(|_| ConfigError("invalid thread.yaml configuration".into()))?;
        if config.version != 1 {
            return Err(ConfigError(format!(
                "unsupported thread.yaml version {} (expected 1)",
                config.version
            )));
        }
        config.validate()?;
        Ok(config)
    }

    /// Read only ADR-0051's devcontainer subset. Arrays are executable argv; object values
    /// are individual commands, run in deterministic key order. Images/features are ignored.
    ///
    /// # Errors
    /// Rejects invalid JSONC or unsupported types in the supported subset.
    pub fn from_devcontainer(text: &str) -> Result<Self, ConfigError> {
        let invalid = || ConfigError("invalid devcontainer configuration".into());
        let value: Value = serde_json::from_slice(&jsonc(text)?).map_err(|_| invalid())?;
        let object = value.as_object().ok_or_else(invalid)?;
        let mut config = Self {
            version: 1,
            setup: dev_commands(object.get("postCreateCommand"))?,
            start: dev_commands(object.get("postStartCommand"))?,
            ..Self::default()
        };
        if let Some(env) = object.get("containerEnv") {
            config.env = serde_json::from_value(env.clone()).map_err(|_| invalid())?;
        }
        if let Some(ports) = object.get("forwardPorts") {
            for port in ports.as_array().ok_or_else(invalid)? {
                let number = if let Some(port) = port.as_u64() {
                    u16::try_from(port).ok()
                } else {
                    port.as_str()
                        .and_then(|s| s.rsplit(':').next()?.parse().ok())
                }
                .filter(|p| *p != 0)
                .ok_or_else(invalid)?;
                config.ports.push(Port {
                    port: number,
                    label: None,
                    preview: false,
                });
            }
        }
        config.validate()?;
        Ok(config)
    }

    fn validate(&self) -> Result<(), ConfigError> {
        if self.env.iter().any(|(key, value)| {
            key.is_empty()
                || !key.bytes().enumerate().all(|(i, c)| {
                    c == b'_' || c.is_ascii_alphabetic() || i > 0 && c.is_ascii_digit()
                })
                || value.contains('\0')
        }) {
            return Err(ConfigError("invalid repository environment".into()));
        }
        Ok(())
    }
}

fn commands<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Commands {
        One(String),
        Many(Vec<String>),
    }
    Ok(match Commands::deserialize(d)? {
        Commands::One(command) => vec![command],
        Commands::Many(commands) => commands,
    })
}

fn dev_commands(value: Option<&Value>) -> Result<Vec<String>, ConfigError> {
    let invalid = || ConfigError("invalid devcontainer commands".into());
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    match value {
        Value::String(command) => Ok(vec![command.clone()]),
        Value::Array(argv) => Ok(vec![
            argv.iter()
                .map(|v| v.as_str().map(quote).ok_or_else(invalid))
                .collect::<Result<Vec<_>, _>>()?
                .join(" "),
        ]),
        Value::Object(commands) => {
            let mut result = Vec::new();
            for command in commands.values() {
                if command.is_object() {
                    return Err(invalid());
                }
                result.extend(dev_commands(Some(command))?);
            }
            Ok(result)
        }
        _ => Err(invalid()),
    }
}

pub(crate) fn quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

// Replace comments with whitespace, preserving quoted strings (including escaped quotes).
// A second pass removes trailing commas only outside strings.
fn jsonc(text: &str) -> Result<Vec<u8>, ConfigError> {
    let bytes = text.as_bytes();
    let mut clean = bytes.to_vec();
    let (mut i, mut string, mut escaped) = (0, false, false);
    while i < bytes.len() {
        let c = bytes[i];
        if string {
            if escaped {
                escaped = false;
            } else if c == b'\\' {
                escaped = true;
            } else if c == b'"' {
                string = false;
            }
        } else if c == b'"' {
            string = true;
        } else if bytes[i..].starts_with(b"//") {
            while i < bytes.len() && bytes[i] != b'\n' {
                clean[i] = b' ';
                i += 1;
            }
            continue;
        } else if bytes[i..].starts_with(b"/*") {
            clean[i] = b' ';
            clean[i + 1] = b' ';
            i += 2;
            while i + 1 < bytes.len() && !bytes[i..].starts_with(b"*/") {
                if bytes[i] != b'\n' {
                    clean[i] = b' ';
                }
                i += 1;
            }
            if i + 1 >= bytes.len() {
                return Err(ConfigError("unterminated devcontainer comment".into()));
            }
            clean[i] = b' ';
            clean[i + 1] = b' ';
            i += 2;
            continue;
        }
        i += 1;
    }
    string = false;
    escaped = false;
    for i in 0..clean.len() {
        let c = clean[i];
        if string {
            if escaped {
                escaped = false;
            } else if c == b'\\' {
                escaped = true;
            } else if c == b'"' {
                string = false;
            }
        } else if c == b'"' {
            string = true;
        } else if c == b','
            && clean[i + 1..]
                .iter()
                .find(|c| !c.is_ascii_whitespace())
                .is_some_and(|c| matches!(c, b'}' | b']'))
        {
            clean[i] = b' ';
        }
    }
    Ok(clean)
}

//! The start values of a plugin.
//!
//! Wrapt writes them to the program's standard input as one line of JSON and keeps the input
//! open. Nothing secret is in the command line or the environment, where other programs of the
//! same user could read it. When the input ends, the server is gone and the plugin stops.

use std::fmt;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::sign::StartKey;

/// What the plugin may do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// Everything.
    Normal,
    /// The plugin is off or removed: only privacy work, retention and a purge.
    Maintenance,
    /// Nothing that writes: an update or a move is under way.
    Paused,
}

impl Mode {
    /// The name of the mode, as in JSON.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Maintenance => "maintenance",
            Self::Paused => "paused",
        }
    }
}

/// The start values.
#[derive(Clone, Serialize, Deserialize)]
pub struct Start {
    /// The major version of the contract Wrapt speaks.
    pub protocol: u32,
    /// The plugin's id, as in its manifest.
    pub plugin: String,
    /// The folder of the installed package.
    pub package: PathBuf,
    /// The socket on which the plugin answers Wrapt. The plugin creates it.
    pub plugin_socket: PathBuf,
    /// The socket on which Wrapt answers the plugin. It exists before the plugin starts.
    pub core_socket: PathBuf,
    /// The key of this start.
    pub key: StartKey,
    /// The plugin's own login to the instance's database.
    pub database_url: String,
    /// The instance.
    pub instance: Uuid,
    /// The address people open, such as `https://wrapt.example`.
    pub origin: String,
    /// The version of Wrapt.
    pub wrapt: String,
    /// The mode it starts in.
    pub mode: Mode,
}

impl fmt::Debug for Start {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Start")
            .field("plugin", &self.plugin)
            .field("protocol", &self.protocol)
            .field("package", &self.package)
            .field("plugin_socket", &self.plugin_socket)
            .field("core_socket", &self.core_socket)
            .field("instance", &self.instance)
            .field("origin", &self.origin)
            .field("wrapt", &self.wrapt)
            .field("mode", &self.mode)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_start_values_survive_json_and_hide_their_secrets() {
        let start = Start {
            protocol: 0,
            plugin: "counters".to_owned(),
            package: "/plugins/counters".into(),
            plugin_socket: "/run/p.sock".into(),
            core_socket: "/run/c.sock".into(),
            key: StartKey::generate(),
            database_url: "postgres://login:hidden@db.example/wrapt".to_owned(),
            instance: Uuid::nil(),
            origin: "https://wrapt.example".to_owned(),
            wrapt: "1.0.0".to_owned(),
            mode: Mode::Maintenance,
        };
        let text = serde_json::to_string(&start).unwrap();
        let back: Start = serde_json::from_str(&text).unwrap();
        assert_eq!(back.key, start.key);
        assert_eq!(back.mode, Mode::Maintenance);
        let shown = format!("{start:?}");
        assert!(!shown.contains("hidden") && !shown.contains(&String::from(start.key)));
    }
}

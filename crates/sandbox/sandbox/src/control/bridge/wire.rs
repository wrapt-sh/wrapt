//! Relay envelopes intentionally have no Debug implementation: they carry secrets/content.
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use uuid::Uuid;
use wrapt_threads_api::{CommandOutcome, ThreadAgent, internal::*};

#[derive(Serialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub(crate) enum ToGuest<'a> {
    HelloAck {
        generation: u64,
    },
    Binding {
        binding: &'a Value,
        repo_urls: BTreeMap<String, String>,
    },
    Shutdown {
        deadline_ms: u64,
    },
}

#[derive(Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub(crate) enum FromGuest {
    Hello {
        #[serde(rename = "boot_id")]
        _boot_id: String,
        #[serde(rename = "version")]
        _version: String,
        /// What the guest can do (`skills_v1`); absent from an older guest.
        #[serde(default)]
        capabilities: Vec<String>,
    },
    Events {
        events: Vec<NewEvent>,
    },
    Ack {
        seq: u64,
        outcome: CommandOutcome,
        detail: Option<String>,
    },
    NeedSeat {
        fence: u64,
    },
    NeedCredentials {
        generation: u64,
        /// The guest's request number, echoed in the reply; absent from an older guest.
        #[serde(default)]
        request: Option<u64>,
    },
    NeedSkill {
        generation: u64,
        name: String,
        /// The library version; absent on a plugin skill request.
        #[serde(default)]
        version: i32,
        /// A plugin harness skill (PL6): the plugin id and its version, both or neither.
        #[serde(default)]
        plugin: Option<String>,
        #[serde(default)]
        plugin_version: Option<String>,
    },
    WriteBack {
        id: Uuid,
        credential_id: String,
        #[serde(rename = "generation")]
        _generation: u64,
        fence: u64,
        content: SeatSecret,
        /// The login revision of the delivery the content descends from (ADR-0054,
        /// 2026-12-09). Absent from an older threadd.
        #[serde(default)]
        login_revision: Option<u64>,
    },
    Limit(LimitReport),
    Steps(StepReport),
    RepoConfig(RepoConfig),
    DriverFailed {
        detail: String,
    },
    Archive(RelayArchive),
    NeedRestore {
        agent: ThreadAgent,
        session_id: String,
    },
    Pong,
    Stopped {
        dirty: bool,
        write_back_confirmed: bool,
    },
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
pub(crate) struct RelayArchive {
    #[serde(rename = "id")]
    pub archive_id: Uuid,
    pub agent: ThreadAgent,
    pub session_id: String,
    pub path: String,
    pub sha256: String,
    pub part: u32,
    pub parts: u32,
    pub content_b64: String,
}
impl RelayArchive {
    pub fn with_generation(self, generation: u64) -> SessionArchivePart {
        SessionArchivePart {
            generation,
            archive_id: self.archive_id,
            agent: self.agent,
            session_id: self.session_id,
            path: self.path,
            sha256: self.sha256,
            part: self.part,
            parts: self.parts,
            content_b64: self.content_b64,
        }
    }
}

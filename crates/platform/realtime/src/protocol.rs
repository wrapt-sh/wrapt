//! The realtime wire protocol (ADR-0005, the protocol of record).
//!
//! Frames are JSON text messages. Every frame has a type tag `t`; `system` frames have a second
//! tag `kind`. Field names are exactly ADR-0005's and the SPA's `protocol.ts`; optional fields
//! are left out when absent. The types derive [`schemars::JsonSchema`]: [`crate::schema`]
//! exports the schema that the SPA's client is checked against.

use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use wrapt_core::actor::Actor;

/// The most active subscriptions one connection may hold (ADR-0005 "Limits").
pub const MAX_SUBSCRIPTIONS: usize = 200;

/// Why a connection is closed with a WebSocket close code (ADR-0005 and KR8 plan D2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CloseCode {
    /// 4401: the session ended (revoked, expired, user deactivated). The client signs in again.
    AuthEnded,
    /// 4008: a slow consumer. The client reconnects and resumes.
    SlowConsumer,
    /// 1012: the server is restarting. The client reconnects and resumes.
    Restart,
    /// 1003: a binary frame.
    UnsupportedData,
    /// 1008: no `hello` within the timeout, or a frame before `hello`, or too many connections.
    Policy,
    /// 1013: authentication or authorization is temporarily unavailable or too old.
    TryAgainLater,
    /// 1001: keepalive lost.
    GoingAway,
}

impl CloseCode {
    /// Every close code the server uses, in the order the schema lists them.
    pub const ALL: [Self; 7] = [
        Self::AuthEnded,
        Self::SlowConsumer,
        Self::Restart,
        Self::UnsupportedData,
        Self::Policy,
        Self::TryAgainLater,
        Self::GoingAway,
    ];

    /// The numeric WebSocket close code.
    #[must_use]
    pub const fn code(self) -> u16 {
        match self {
            Self::AuthEnded => 4401,
            Self::SlowConsumer => 4008,
            Self::Restart => 1012,
            Self::UnsupportedData => 1003,
            Self::Policy => 1008,
            Self::TryAgainLater => 1013,
            Self::GoingAway => 1001,
        }
    }

    /// The snake-case name used in the schema's `x-close-codes`.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::AuthEnded => "auth_ended",
            Self::SlowConsumer => "slow_consumer",
            Self::Restart => "restart",
            Self::UnsupportedData => "unsupported_data",
            Self::Policy => "policy",
            Self::TryAgainLater => "try_again_later",
            Self::GoingAway => "going_away",
        }
    }
}

/// The `code` of an `error` frame (KR8 plan D2). An error naming a subscription means it is not
/// registered; the client drops it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// The caller may not see the topic.
    Forbidden,
    /// The topic does not parse, names an unregistered collection, or is not canonical.
    InvalidTopic,
    /// The frame is not valid JSON or has an unknown `t`; the connection stays.
    InvalidFrame,
    /// More than [`MAX_SUBSCRIPTIONS`] active subscriptions.
    TooManySubscriptions,
    /// A second active subscription with the same id.
    DuplicateSubscription,
    /// A topic kind this server does not serve yet (channels and presence in Phase 0).
    Unsupported,
    /// A frame arrived before `hello`.
    HelloRequired,
}

impl ErrorCode {
    /// Every code, in the order the schema lists them.
    pub const ALL: [Self; 7] = [
        Self::Forbidden,
        Self::InvalidTopic,
        Self::InvalidFrame,
        Self::TooManySubscriptions,
        Self::DuplicateSubscription,
        Self::Unsupported,
        Self::HelloRequired,
    ];

    /// The wire string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Forbidden => "forbidden",
            Self::InvalidTopic => "invalid_topic",
            Self::InvalidFrame => "invalid_frame",
            Self::TooManySubscriptions => "too_many_subscriptions",
            Self::DuplicateSubscription => "duplicate_subscription",
            Self::Unsupported => "unsupported",
            Self::HelloRequired => "hello_required",
        }
    }
}

/// The `reason` of a `resync` frame (KR8 plan D2). The SPA treats every reason other than
/// `acl_changed` as "invalidate".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ResyncReason {
    /// Access to the named subscriptions was lost: the client quarantines them.
    AclChanged,
    /// The resume point is older than the replay window.
    ResumeTooOld,
    /// The resume point is ahead of the feed (another database or a reset).
    ResumeInvalid,
    /// The named `user:me` and `activity:*` subscriptions may have missed `notify` frames.
    NotifyLost,
    /// What the named subscriptions (or everything) show may have changed: refetch.
    GraphChanged,
}

impl ResyncReason {
    /// Every reason, in the order the schema lists them.
    pub const ALL: [Self; 5] = [
        Self::AclChanged,
        Self::ResumeTooOld,
        Self::ResumeInvalid,
        Self::NotifyLost,
        Self::GraphChanged,
    ];

    /// The wire string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AclChanged => "acl_changed",
            Self::ResumeTooOld => "resume_too_old",
            Self::ResumeInvalid => "resume_invalid",
            Self::NotifyLost => "notify_lost",
            Self::GraphChanged => "graph_changed",
        }
    }
}

/// The verb of the event type (ADR-0005 "Change feed delivery").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ChangeOp {
    /// `*.created`.
    Created,
    /// `*.updated`, and any verb not listed here.
    Updated,
    /// `*.archived`.
    Archived,
    /// `*.restored`.
    Restored,
    /// `*.deleted`.
    Deleted,
    /// `*.merged`.
    Merged,
}

impl ChangeOp {
    /// The op of an event type: its last dot segment when it is one of the six verbs, else
    /// `updated`.
    #[must_use]
    pub fn from_event_type(event_type: &str) -> Self {
        match event_type.rsplit('.').next() {
            Some("created") => Self::Created,
            Some("archived") => Self::Archived,
            Some("restored") => Self::Restored,
            Some("deleted") => Self::Deleted,
            Some("merged") => Self::Merged,
            _ => Self::Updated,
        }
    }
}

/// The agent behind an actor on the wire: no grant id, no provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WireAgent {
    /// `thread` or `loop_run`.
    pub kind: String,
    /// The thread or loop-run reference (`TH-1`).
    #[serde(rename = "ref")]
    pub reference: String,
}

/// Who made a change, as clients see it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WireActor {
    /// `user`, `agent`, `integration` or `system`.
    #[serde(rename = "type")]
    pub kind: String,
    /// The accountable user.
    pub user_id: String,
    /// The agent, for agent actors.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<WireAgent>,
}

impl From<&Actor> for WireActor {
    fn from(actor: &Actor) -> Self {
        let agent = match actor {
            Actor::Agent { agent, .. } => Some(WireAgent {
                kind: agent.kind.as_str().to_owned(),
                reference: agent.reference.to_string(),
            }),
            _ => None,
        };
        Self {
            kind: actor.kind().as_str().to_owned(),
            user_id: actor.user_id().to_string(),
            agent,
        }
    }
}

/// An instant as the wire writes it: RFC 3339 in UTC with milliseconds.
#[must_use]
pub fn wire_time(at: Timestamp) -> String {
    at.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

/// One subscription of a `hello`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SubSpec {
    /// The client's id for the subscription, echoed in frames.
    pub id: String,
    /// The topic name.
    pub topic: String,
    /// For streams: the first offset wanted (inclusive).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<u64>,
}

/// Where a reconnecting client left off.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Resume {
    /// The highest `feed_seq` the client has processed.
    pub feed_seq: u64,
}

/// A frame from the client.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum ClientFrame {
    /// The first frame: who the client is, where it left off, what it wants.
    Hello {
        /// Client name and version (`web/2026.10.20`).
        client: String,
        /// The resume point, when reconnecting.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        resume: Option<Resume>,
        /// The subscriptions to register.
        subs: Vec<SubSpec>,
    },
    /// Subscribes to one topic.
    Sub {
        /// The client's id for the subscription.
        id: String,
        /// The topic name.
        topic: String,
        /// For streams: the first offset wanted (inclusive).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from: Option<u64>,
    },
    /// Drops a subscription.
    Unsub {
        /// The subscription id.
        id: String,
    },
    /// The client's presence at a location.
    Presence {
        /// The entity ref being looked at.
        location: String,
        /// `viewing` or `editing`.
        state: String,
    },
    /// Keepalive and ordering barrier.
    Ping,
}

/// The body of a `change` frame.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ChangeFrame {
    /// Every subscription of the connection the change matched.
    pub subs: Vec<String>,
    /// The canonical ref of the entity.
    #[serde(rename = "ref")]
    pub reference: String,
    /// The domain event type (`tasks.task.updated`).
    pub event_type: String,
    /// The verb of the event type.
    pub op: ChangeOp,
    /// The entity version after the change.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<u64>,
    /// Names of the changed fields (never values).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fields: Option<Vec<String>>,
    /// Who made the change.
    pub actor: WireActor,
    /// When the event occurred (RFC 3339, milliseconds, UTC).
    pub at: String,
    /// The position in the change feed.
    pub feed_seq: u64,
    /// The event id.
    pub event_id: String,
    /// The event that caused this one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub causation_id: Option<String>,
    /// The `Idempotency-Key` of the request that caused the change (ADR-0004).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_key: Option<String>,
    /// An inline snapshot (types registered `realtime_inline`); never sent in Phase 0.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

/// One user in a `presence` frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PresenceEntry {
    /// The user.
    pub user_id: String,
    /// `viewing` or `editing`.
    pub state: String,
}

/// The kind of system state retained by the hub.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SystemKind {
    /// Maintenance mode.
    Maintenance,
    /// A new release is live.
    Release,
    /// The instance is being moved to another server (OV4f).
    Move,
}

/// The body of a `system` frame; `kind` is its own tag.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SystemBody {
    /// A new release is live.
    Release {
        /// The server's version.
        server_version: String,
        /// The oldest client version the server still supports.
        min_client_version: String,
    },
    /// Maintenance mode.
    Maintenance {
        /// Whether writes are refused.
        read_only: bool,
        /// A message for people.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
    /// The state of a move of the instance to another server (OV4f, plan D2): `moving` freezes
    /// writes, `normal` lifts it, `moved` names the new address.
    Move {
        /// `normal`, `moving` or `moved`.
        state: String,
        /// The new origin once moved.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        moved_to: Option<String>,
    },
}

impl SystemBody {
    /// The kind of system state this body represents.
    #[must_use]
    pub const fn kind(&self) -> SystemKind {
        match self {
            Self::Maintenance { .. } => SystemKind::Maintenance,
            Self::Release { .. } => SystemKind::Release,
            Self::Move { .. } => SystemKind::Move,
        }
    }
}

/// A frame from the server.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum ServerFrame {
    /// The answer to `hello`.
    Welcome {
        /// The connection id (for support and logs).
        session: String,
        /// The server's version.
        server_version: String,
        /// The oldest client version the server still supports.
        min_client_version: String,
        /// The feed position the connection was registered at.
        feed_seq: u64,
    },
    /// A change of an entity or link.
    Change(Box<ChangeFrame>),
    /// A content-free notification on `user:me` or `activity:*`.
    Notify {
        /// The subscription.
        sub: String,
        /// What happened (`inbox.item.created`).
        kind: String,
        /// The entity concerned.
        #[serde(default, rename = "ref", skip_serializing_if = "Option::is_none")]
        reference: Option<String>,
        /// The item concerned.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
    },
    /// A piece of a stream.
    Chunk {
        /// The subscription.
        sub: String,
        /// The stream offset.
        offset: u64,
        /// The payload.
        data: Value,
    },
    /// A stream range the server cannot replay.
    Gap {
        /// The subscription.
        sub: String,
        /// First missing offset.
        from: u64,
        /// Last missing offset.
        to: u64,
    },
    /// Who is at a location.
    Presence {
        /// The entity ref.
        location: String,
        /// The users there.
        users: Vec<PresenceEntry>,
    },
    /// The client must refetch.
    Resync {
        /// The subscriptions concerned; everything when absent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subs: Option<Vec<String>>,
        /// Why.
        reason: ResyncReason,
    },
    /// A system announcement.
    System(SystemBody),
    /// The server is going away; reconnect after the delay.
    Reconnect {
        /// Milliseconds to wait before reconnecting.
        after_ms: u32,
    },
    /// A refused frame or subscription.
    Error {
        /// The subscription concerned; the client drops it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sub: Option<String>,
        /// What went wrong.
        code: ErrorCode,
        /// A human-readable detail.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
    /// The answer to `ping`.
    Pong,
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};
    use wrapt_core::actor::{Actor, AgentInfo, AgentKind};
    use wrapt_core::id::{GrantId, UserId};

    use super::*;

    // The examples of ADR-0005, verbatim (the same strings as `protocol.test.ts`).
    const WELCOME: &str = r#"{"t":"welcome","session":"…","server_version":"2026.10.20+def456","min_client_version":"2026.10.14","feed_seq":184223}"#;
    const CHANGE: &str = r#"{"t":"change","subs":["s1","s2"],"ref":"T-205","event_type":"tasks.task.updated","op":"updated",
 "version":13,"fields":["status"],"actor":{"type":"agent","user_id":"…","agent":{"kind":"thread","ref":"TH-1"}},
 "at":"2026-10-20T13:06:11.402Z","feed_seq":184224,"event_id":"…","causation_id":"…","client_key":"01JB…"}"#;
    const NOTIFY: &str =
        r#"{"t":"notify","sub":"s6","kind":"inbox.item.created","ref":"T-205","id":"…"}"#;
    const CHUNK: &str = r#"{"t":"chunk","sub":"s4","offset":5121,"data":{"kind":"message","role":"assistant","text":"Looking at the diff…"}}"#;
    const GAP: &str = r#"{"t":"gap","sub":"s4","from":5121,"to":5300}"#;
    const PRESENCE: &str =
        r#"{"t":"presence","location":"T-205","users":[{"user_id":"…","state":"editing"}]}"#;
    const RESYNC: &str = r#"{"t":"resync","subs":["s2"],"reason":"acl_changed"}"#;
    const SYSTEM: &str = r#"{"t":"system","kind":"release","server_version":"2026.10.21+0a1b2c","min_client_version":"2026.10.21"}"#;
    const RECONNECT: &str = r#"{"t":"reconnect","after_ms":2300}"#;
    const ERROR: &str = r#"{"t":"error","sub":"s5","code":"forbidden"}"#;
    const PONG: &str = r#"{"t":"pong"}"#;

    fn value(text: &str) -> Value {
        serde_json::from_str(text).expect("valid json")
    }

    fn round_trip_server(text: &str) -> ServerFrame {
        let frame: ServerFrame = serde_json::from_str(text).expect("deserializes");
        assert_eq!(
            serde_json::to_value(&frame).expect("serializes"),
            value(text),
            "re-serializes to the same JSON"
        );
        frame
    }

    #[test]
    fn every_adr_example_round_trips() {
        assert!(matches!(
            round_trip_server(WELCOME),
            ServerFrame::Welcome { .. }
        ));
        assert!(matches!(round_trip_server(CHANGE), ServerFrame::Change(_)));
        assert!(matches!(
            round_trip_server(NOTIFY),
            ServerFrame::Notify { .. }
        ));
        assert!(matches!(
            round_trip_server(CHUNK),
            ServerFrame::Chunk { .. }
        ));
        assert!(matches!(round_trip_server(GAP), ServerFrame::Gap { .. }));
        assert!(matches!(
            round_trip_server(PRESENCE),
            ServerFrame::Presence { .. }
        ));
        assert!(matches!(
            round_trip_server(RESYNC),
            ServerFrame::Resync { .. }
        ));
        assert!(matches!(
            round_trip_server(SYSTEM),
            ServerFrame::System(SystemBody::Release { .. })
        ));
        assert!(matches!(
            round_trip_server(RECONNECT),
            ServerFrame::Reconnect { after_ms: 2300 }
        ));
        assert!(matches!(
            round_trip_server(ERROR),
            ServerFrame::Error { .. }
        ));
        assert!(matches!(round_trip_server(PONG), ServerFrame::Pong));
    }

    #[test]
    fn the_change_example_keeps_every_field() {
        let ServerFrame::Change(change) = round_trip_server(CHANGE) else {
            panic!("not a change");
        };
        assert_eq!(change.subs, ["s1", "s2"]);
        assert_eq!(change.reference, "T-205");
        assert_eq!(change.op, ChangeOp::Updated);
        assert_eq!(change.version, Some(13));
        assert_eq!(change.fields.as_deref(), Some(&["status".to_owned()][..]));
        assert_eq!(change.feed_seq, 184_224);
        assert_eq!(change.client_key.as_deref(), Some("01JB…"));
        let actor = change.actor;
        assert_eq!(actor.kind, "agent");
        let agent = actor.agent.expect("agent");
        assert_eq!(
            (agent.kind.as_str(), agent.reference.as_str()),
            ("thread", "TH-1")
        );
    }

    #[test]
    fn a_change_omits_absent_optional_fields() {
        let change = ServerFrame::Change(Box::new(ChangeFrame {
            subs: vec!["s1".into()],
            reference: "WG-1".into(),
            event_type: "widgets.widget.created".into(),
            op: ChangeOp::Created,
            version: None,
            fields: None,
            actor: WireActor {
                kind: "user".into(),
                user_id: "u1".into(),
                agent: None,
            },
            at: "2026-10-20T13:06:11.402Z".into(),
            feed_seq: 7,
            event_id: "e1".into(),
            causation_id: None,
            client_key: Some("key-1".into()),
            data: None,
        }));
        assert_eq!(
            serde_json::to_value(&change).expect("serializes"),
            json!({
                "t": "change", "subs": ["s1"], "ref": "WG-1",
                "event_type": "widgets.widget.created", "op": "created",
                "actor": {"type": "user", "user_id": "u1"},
                "at": "2026-10-20T13:06:11.402Z", "feed_seq": 7, "event_id": "e1",
                "client_key": "key-1"
            })
        );
    }

    #[test]
    fn system_frames_carry_a_second_tag() {
        round_trip_server(SYSTEM);
        let maintenance = round_trip_server(
            r#"{"t":"system","kind":"maintenance","read_only":true,"message":"Upgrade"}"#,
        );
        assert!(matches!(
            maintenance,
            ServerFrame::System(SystemBody::Maintenance {
                read_only: true,
                message: Some(_)
            })
        ));
        let bare = round_trip_server(r#"{"t":"system","kind":"maintenance","read_only":false}"#);
        assert!(matches!(
            bare,
            ServerFrame::System(SystemBody::Maintenance {
                read_only: false,
                message: None
            })
        ));
        assert!(serde_json::from_str::<ServerFrame>(r#"{"t":"system","kind":"other"}"#).is_err());
    }

    #[test]
    fn resync_without_subs_means_everything() {
        let frame = round_trip_server(r#"{"t":"resync","reason":"resume_too_old"}"#);
        assert_eq!(
            frame,
            ServerFrame::Resync {
                subs: None,
                reason: ResyncReason::ResumeTooOld
            }
        );
    }

    #[test]
    fn the_event_type_verb_gives_the_op() {
        for (event_type, op) in [
            ("tasks.task.created", ChangeOp::Created),
            ("tasks.task.updated", ChangeOp::Updated),
            ("tasks.task.archived", ChangeOp::Archived),
            ("tasks.task.restored", ChangeOp::Restored),
            ("tasks.task.deleted", ChangeOp::Deleted),
            ("graph.entity.merged", ChangeOp::Merged),
            ("graph.link.created", ChangeOp::Created),
            ("tasks.task.poked", ChangeOp::Updated),
            ("nodots", ChangeOp::Updated),
            ("", ChangeOp::Updated),
        ] {
            assert_eq!(ChangeOp::from_event_type(event_type), op, "{event_type}");
        }
    }

    #[test]
    fn a_user_actor_has_no_agent_on_the_wire() {
        let user = UserId::new();
        let wire = WireActor::from(&Actor::User { user_id: user });
        assert_eq!(
            serde_json::to_value(&wire).expect("serializes"),
            json!({"type": "user", "user_id": user.to_string()})
        );
    }

    #[test]
    fn an_agent_actor_shows_kind_and_ref_but_not_grant_or_provider() {
        let user = UserId::new();
        let actor = Actor::Agent {
            user_id: user,
            agent: AgentInfo {
                kind: AgentKind::Thread,
                reference: "TH-1".parse().expect("ref"),
                grant_id: GrantId::new(),
                provider: "claude_code".into(),
            },
        };
        assert_eq!(
            serde_json::to_value(WireActor::from(&actor)).expect("serializes"),
            json!({
                "type": "agent", "user_id": user.to_string(),
                "agent": {"kind": "thread", "ref": "TH-1"}
            })
        );
        let looped = Actor::Agent {
            user_id: user,
            agent: AgentInfo {
                kind: AgentKind::LoopRun,
                reference: "L-3/run-42".parse().expect("ref"),
                grant_id: GrantId::new(),
                provider: "codex".into(),
            },
        };
        let wire = WireActor::from(&looped);
        assert_eq!(wire.agent.expect("agent").kind, "loop_run");
        let system = Actor::System {
            user_id: user,
            component: "outbox_publisher".into(),
        };
        assert_eq!(WireActor::from(&system).kind, "system");
        let integration = Actor::Integration {
            user_id: user,
            integration: "github".into(),
        };
        assert_eq!(WireActor::from(&integration).kind, "integration");
    }

    #[test]
    fn the_wire_time_has_milliseconds_in_utc() {
        let ts: jiff::Timestamp = "2026-10-20T13:06:11.4Z".parse().expect("timestamp");
        assert_eq!(wire_time(ts), "2026-10-20T13:06:11.400Z");
        let whole: jiff::Timestamp = "2026-10-20T13:06:11Z".parse().expect("timestamp");
        assert_eq!(wire_time(whole), "2026-10-20T13:06:11.000Z");
    }

    #[test]
    fn client_frames_round_trip() {
        for text in [
            r#"{"t":"hello","client":"web/2026.10.20","subs":[]}"#,
            r#"{"t":"hello","client":"web/2026.10.20","resume":{"feed_seq":184223},"subs":[{"id":"s1","topic":"entity:T-205"},{"id":"s4","topic":"channel:thread:TH-1/output","from":5121}]}"#,
            r#"{"t":"sub","id":"s7","topic":"collection:tasks"}"#,
            r#"{"t":"sub","id":"s7","topic":"channel:thread:TH-1/output","from":9}"#,
            r#"{"t":"unsub","id":"s7"}"#,
            r#"{"t":"presence","location":"T-205","state":"editing"}"#,
            r#"{"t":"ping"}"#,
        ] {
            let frame: ClientFrame = serde_json::from_str(text).expect("deserializes");
            assert_eq!(
                serde_json::to_value(&frame).expect("serializes"),
                value(text),
                "{text}"
            );
        }
    }

    #[test]
    fn hello_with_and_without_resume() {
        let with: ClientFrame = serde_json::from_str(
            r#"{"t":"hello","client":"web","resume":{"feed_seq":5},"subs":[]}"#,
        )
        .expect("parses");
        let ClientFrame::Hello { resume, .. } = with else {
            panic!("not hello")
        };
        assert_eq!(resume, Some(Resume { feed_seq: 5 }));
        let without: ClientFrame =
            serde_json::from_str(r#"{"t":"hello","client":"web","subs":[]}"#).expect("parses");
        let ClientFrame::Hello { resume, .. } = without else {
            panic!("not hello")
        };
        assert_eq!(resume, None);
    }

    #[test]
    fn an_unknown_t_is_a_deserialization_error() {
        // The connection answers `error {code: "invalid_frame"}` and stays open (D11).
        assert!(serde_json::from_str::<ClientFrame>(r#"{"t":"future"}"#).is_err());
        assert!(serde_json::from_str::<ClientFrame>(r#"{"client":"x"}"#).is_err());
        assert!(serde_json::from_str::<ClientFrame>("not json").is_err());
    }

    #[test]
    fn error_codes_resync_reasons_and_close_codes_have_their_adr_names() {
        let codes: Vec<&str> = ErrorCode::ALL.iter().map(|c| c.as_str()).collect();
        assert_eq!(
            codes,
            [
                "forbidden",
                "invalid_topic",
                "invalid_frame",
                "too_many_subscriptions",
                "duplicate_subscription",
                "unsupported",
                "hello_required"
            ]
        );
        let reasons: Vec<&str> = ResyncReason::ALL.iter().map(|r| r.as_str()).collect();
        assert_eq!(
            reasons,
            [
                "acl_changed",
                "resume_too_old",
                "resume_invalid",
                "notify_lost",
                "graph_changed"
            ]
        );
        for code in ErrorCode::ALL {
            assert_eq!(
                serde_json::to_value(code).expect("serializes"),
                json!(code.as_str())
            );
        }
        for reason in ResyncReason::ALL {
            assert_eq!(
                serde_json::to_value(reason).expect("serializes"),
                json!(reason.as_str())
            );
        }
        let closes: Vec<(u16, &str)> = CloseCode::ALL
            .iter()
            .map(|c| (c.code(), c.name()))
            .collect();
        assert_eq!(
            closes,
            [
                (4401, "auth_ended"),
                (4008, "slow_consumer"),
                (1012, "restart"),
                (1003, "unsupported_data"),
                (1008, "policy"),
                (1013, "try_again_later"),
                (1001, "going_away"),
            ]
        );
        assert_eq!(MAX_SUBSCRIPTIONS, 200);
    }
}

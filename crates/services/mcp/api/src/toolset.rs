//! Toolsets: the groups of tools a grant opens (ADR-0012 item 4, ADR-0115).

use std::cmp::Ordering;
use std::fmt;

use serde::{Deserialize, Serialize};
use wrapt_core::agent::{TOOLSET_IDS, registered_plugin_toolset};

/// A toolset: an interned id. The 33 built-in toolsets are associated consts (`Toolset::Tasks`,
/// `Toolset::TasksWrite`, ...) whose ids (`tasks`, `tasks-write`, `product-sql`, ...) are the ones
/// `identity.agent_grant.toolsets` and every PRD §9 use. A plugin adds toolsets with ids of the
/// form `<plugin>.<toolset>`, registered at startup with
/// [`wrapt_core::agent::register_plugin_toolset`] and found by [`Toolset::parse`].
///
/// Ordering puts the built-in toolsets first, in registry order, then plugin toolsets by id.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Toolset(&'static str);

/// Sent as its id.
impl Serialize for Toolset {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.0)
    }
}

impl<'de> Deserialize<'de> for Toolset {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let id = String::deserialize(d)?;
        Self::parse(&id).ok_or_else(|| serde::de::Error::custom("unknown toolset"))
    }
}

impl fmt::Debug for Toolset {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Toolset").field(&self.0).finish()
    }
}

impl Ord for Toolset {
    fn cmp(&self, other: &Self) -> Ordering {
        let rank = |t: &Self| {
            TOOLSET_IDS
                .iter()
                .position(|id| *id == t.0)
                .unwrap_or(usize::MAX)
        };
        rank(self)
            .cmp(&rank(other))
            .then_with(|| self.0.cmp(other.0))
    }
}

impl PartialOrd for Toolset {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[allow(non_upper_case_globals)]
impl Toolset {
    /// The platform tools every agent has (`wrapt.*`, `search.*`, `activity.*`, `links.*`).
    pub const Core: Self = Self("core");
    /// Tasks, read.
    pub const Tasks: Self = Self("tasks");
    /// Tasks, write.
    pub const TasksWrite: Self = Self("tasks-write");
    /// Notes, read.
    pub const Notes: Self = Self("notes");
    /// Notes, write.
    pub const NotesWrite: Self = Self("notes-write");
    /// Meetings, read.
    pub const Meetings: Self = Self("meetings");
    /// Meetings, write.
    pub const MeetingsWrite: Self = Self("meetings-write");
    /// Threads, read.
    pub const Threads: Self = Self("threads");
    /// Threads, write.
    pub const ThreadsWrite: Self = Self("threads-write");
    /// Loops, read.
    pub const Loops: Self = Self("loops");
    /// Loops, write.
    pub const LoopsWrite: Self = Self("loops-write");
    /// Web analytics, read.
    pub const Web: Self = Self("web");
    /// Web analytics, write.
    pub const WebWrite: Self = Self("web-write");
    /// Product analytics, read.
    pub const Product: Self = Self("product");
    /// Product analytics, write.
    pub const ProductWrite: Self = Self("product-write");
    /// Product analytics: read-only SQL.
    pub const ProductSql: Self = Self("product-sql");
    /// A/B tests, read.
    pub const Ab: Self = Self("ab");
    /// A/B tests, write.
    pub const AbWrite: Self = Self("ab-write");
    /// Revenue analytics, read.
    pub const Revenue: Self = Self("revenue");
    /// Revenue analytics, write.
    pub const RevenueWrite: Self = Self("revenue-write");
    /// CRM, read.
    pub const Crm: Self = Self("crm");
    /// CRM, write.
    pub const CrmWrite: Self = Self("crm-write");
    /// Boards, read.
    pub const Boards: Self = Self("boards");
    /// Boards, write.
    pub const BoardsWrite: Self = Self("boards-write");
    /// Campaigns, read.
    pub const Campaigns: Self = Self("campaigns");
    /// Campaigns, write.
    pub const CampaignsWrite: Self = Self("campaigns-write");
    /// Campaigns: the lead-link tools (and later the partner tools).
    pub const CampaignsPartners: Self = Self("campaigns-partners");
    /// Outreach (Mail), read: the caller's own drafts.
    pub const Outreach: Self = Self("outreach");
    /// Outreach (Mail), write: `outreach.draft`, always review-gated; no tool can send.
    pub const OutreachWrite: Self = Self("outreach-write");
    /// Inbox (reads and writes).
    pub const Inbox: Self = Self("inbox");
    /// Review queue (reads and writes).
    pub const Review: Self = Self("review");
    /// Comments (reads and writes).
    pub const Comments: Self = Self("comments");
    /// Internet search and fetch (reads).
    pub const Internet: Self = Self("internet");

    /// Every built-in toolset, in the order of `wrapt_core::principal::TOOLSET_IDS`.
    pub const ALL: &'static [Self] = &[
        Self::Core,
        Self::Tasks,
        Self::TasksWrite,
        Self::Notes,
        Self::NotesWrite,
        Self::Meetings,
        Self::MeetingsWrite,
        Self::Threads,
        Self::ThreadsWrite,
        Self::Loops,
        Self::LoopsWrite,
        Self::Web,
        Self::WebWrite,
        Self::Product,
        Self::ProductWrite,
        Self::ProductSql,
        Self::Ab,
        Self::AbWrite,
        Self::Revenue,
        Self::RevenueWrite,
        Self::Crm,
        Self::CrmWrite,
        Self::Boards,
        Self::BoardsWrite,
        Self::Campaigns,
        Self::CampaignsWrite,
        Self::CampaignsPartners,
        Self::Outreach,
        Self::OutreachWrite,
        Self::Inbox,
        Self::Review,
        Self::Comments,
        Self::Internet,
    ];

    /// The id, e.g. `tasks-write` or `demo.read`.
    #[must_use]
    pub const fn id(self) -> &'static str {
        self.0
    }

    /// Whether this is a plugin toolset (`<plugin>.<toolset>`).
    #[must_use]
    pub fn is_plugin(self) -> bool {
        self.0.contains('.')
    }

    /// The toolset with this id: a built-in id verbatim, or a plugin id registered with
    /// [`wrapt_core::agent::register_plugin_toolset`]. Anything else is `None`.
    #[must_use]
    pub fn parse(id: &str) -> Option<Self> {
        if let Some(t) = Self::ALL.iter().copied().find(|t| t.0 == id) {
            return Some(t);
        }
        registered_plugin_toolset(id).map(Self)
    }

    /// The module whose tool prefix and scopes the toolset uses: `None` for [`Toolset::Core`]
    /// (its tools use the platform prefixes `wrapt`, `search`, `activity` and `links`).
    /// `product-sql` belongs to `product`.
    #[must_use]
    pub fn module(self) -> Option<&'static str> {
        match self {
            Self::Core => None,
            Self::Tasks | Self::TasksWrite => Some("tasks"),
            Self::Notes | Self::NotesWrite => Some("notes"),
            Self::Meetings | Self::MeetingsWrite => Some("meetings"),
            Self::Threads | Self::ThreadsWrite => Some("threads"),
            Self::Loops | Self::LoopsWrite => Some("loops"),
            Self::Web | Self::WebWrite => Some("web"),
            Self::Product | Self::ProductWrite | Self::ProductSql => Some("product"),
            Self::Ab | Self::AbWrite => Some("ab"),
            Self::Revenue | Self::RevenueWrite => Some("revenue"),
            Self::Crm | Self::CrmWrite => Some("crm"),
            Self::Boards | Self::BoardsWrite => Some("boards"),
            Self::Campaigns | Self::CampaignsWrite | Self::CampaignsPartners => Some("campaigns"),
            Self::Outreach | Self::OutreachWrite => Some("outreach"),
            Self::Inbox => Some("inbox"),
            Self::Review => Some("review"),
            Self::Comments => Some("comments"),
            Self::Internet => Some("internet"),
            _ => self.0.split_once('.').map(|(plugin, _)| plugin),
        }
    }

    /// Whether this is a `<module>-write` toolset (only those; `product-sql` is a read toolset).
    #[must_use]
    pub fn is_write(self) -> bool {
        let plugin_write = self
            .0
            .split_once('.')
            .is_some_and(|(_, t)| t == "write" || t.ends_with("-write"));
        plugin_write
            || matches!(
                self,
                Self::TasksWrite
                    | Self::NotesWrite
                    | Self::MeetingsWrite
                    | Self::ThreadsWrite
                    | Self::LoopsWrite
                    | Self::WebWrite
                    | Self::ProductWrite
                    | Self::AbWrite
                    | Self::RevenueWrite
                    | Self::CrmWrite
                    | Self::BoardsWrite
                    | Self::CampaignsWrite
                    | Self::CampaignsPartners
                    | Self::OutreachWrite
            )
    }

    /// Whether the toolset belongs to a module with a read and a write toolset (the split of
    /// ADR-0012 item 4 applies to these).
    #[must_use]
    pub fn is_paired(self) -> bool {
        self.is_plugin()
            || !matches!(
                self,
                Self::Core | Self::Inbox | Self::Review | Self::Comments | Self::Internet
            )
    }
}

//! The effective egress policy and its decisions (ADR-0055 sections 4 and 5, AG3 plan D4).
//!
//! One pure function turns the global lists and a thread's or loop's inputs into an
//! [`EffectivePolicy`]; the VM proxy, `internet.fetch` and `internet.search` all ask it, so they
//! cannot disagree (ADR-0055 decision driver 3). The deny-list is checked first everywhere.

use std::fmt;

use serde::{Deserialize, Serialize};
use wrapt_core::principal::DataClassSet;

use crate::host::{Host, HostError, HostPattern, any_matches};
use crate::lists::GlobalLists;

/// The only port CONNECT tunnels and https fetches may use.
pub const HTTPS_PORT: u16 = 443;
/// The only port plain-HTTP forwarding and http fetches may use.
pub const HTTP_PORT: u16 = 80;

/// What the owning module (Threads or Loops) feeds into the policy.
#[derive(Debug, Clone, Default)]
pub struct PolicyInputs {
    /// `thread.yaml` `egress` entries.
    pub repo_entries: Vec<HostPattern>,
    /// Hosts Threads adds for the thread's coding-agent driver (kept apart for the audit trail).
    pub driver_entries: Vec<HostPattern>,
    /// Approved exceptions.
    pub exceptions: Vec<HostPattern>,
    /// The restricted data classes switched on (ADR-0057 control 6).
    pub restricted: DataClassSet,
    /// The thread's open-web toggle, or a loop's `internet: fetch` declaration.
    pub open_web_requested: bool,
}

/// The URL scheme of a fetch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Scheme {
    /// `http:`, port 80.
    Http,
    /// `https:`, port 443.
    Https,
}

/// Why a request was allowed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Basis {
    /// The effective allow set (global, repo, driver, exceptions).
    Allowlist,
    /// The curated documentation list (fetch only).
    Docs,
    /// Open web (fetch only).
    OpenWeb,
    /// `internet.search` is available.
    Search,
}

/// Why a request was denied.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DenyReason {
    /// Not a valid host name.
    InvalidHost,
    /// The host is an IP address in some notation.
    IpLiteral,
    /// On the global deny-list.
    DenyListed,
    /// Not in the allow set.
    NotAllowed,
    /// A port or scheme the policy never allows.
    PortNotAllowed,
    /// Every resolved address is private, link-local, metadata or otherwise not global unicast.
    ForbiddenAddress,
    /// The name did not resolve to any address.
    Unresolved,
    /// A restricted data class is on, so `internet.search` is off.
    SearchRestricted,
}

impl DenyReason {
    /// The wire and log name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InvalidHost => "invalid_host",
            Self::IpLiteral => "ip_literal",
            Self::DenyListed => "deny_listed",
            Self::NotAllowed => "not_allowed",
            Self::PortNotAllowed => "port_not_allowed",
            Self::ForbiddenAddress => "forbidden_address",
            Self::Unresolved => "unresolved",
            Self::SearchRestricted => "search_restricted",
        }
    }
}

impl fmt::Display for DenyReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl From<HostError> for DenyReason {
    fn from(e: HostError) -> Self {
        match e {
            HostError::IpLiteral => Self::IpLiteral,
            _ => Self::InvalidHost,
        }
    }
}

/// The outcome of a policy question.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "decision", content = "why", rename_all = "snake_case")]
pub enum Decision {
    /// Allowed, and why.
    Allow(Basis),
    /// Denied, and why.
    Deny(DenyReason),
}

impl Decision {
    /// Whether the request is allowed.
    #[must_use]
    pub const fn is_allow(self) -> bool {
        matches!(self, Self::Allow(_))
    }

    /// The reason, when denied.
    #[must_use]
    pub const fn deny_reason(self) -> Option<DenyReason> {
        match self {
            Self::Deny(r) => Some(r),
            Self::Allow(_) => None,
        }
    }
}

/// Who may approve an egress exception (THR-FR-32).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExceptionAuthority {
    /// The thread's owner.
    Owner,
    /// Only an admin, because a restricted class is on.
    AdminOnly,
}

/// The policy for one thread or loop run. This is the directory DTO the egress tier receives.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffectivePolicy {
    /// Global allow-list, repo, driver and exception entries (deduplicated).
    pub allow: Vec<HostPattern>,
    /// The global deny-list.
    pub deny: Vec<HostPattern>,
    /// The curated documentation hosts, fetch only.
    pub docs: Vec<HostPattern>,
    /// Any restricted data class is on.
    pub restricted: bool,
    /// Open-web fetch is on (requested and no restricted class).
    pub open_web: bool,
    /// `internet.search` is available (no restricted class).
    pub search: bool,
}

impl EffectivePolicy {
    /// Computes the policy: allow = global ∪ repo ∪ driver ∪ exceptions; deny = global deny;
    /// open web needs the request and no restricted class; search needs no restricted class.
    #[must_use]
    pub fn compute(lists: &GlobalLists, inputs: &PolicyInputs) -> Self {
        let mut allow: Vec<HostPattern> = Vec::new();
        for p in lists
            .allow
            .iter()
            .chain(&inputs.repo_entries)
            .chain(&inputs.driver_entries)
            .chain(&inputs.exceptions)
        {
            if !allow.contains(p) {
                allow.push(p.clone());
            }
        }
        let restricted = !inputs.restricted.is_empty();
        Self {
            allow,
            deny: lists.deny.clone(),
            docs: lists.docs.clone(),
            restricted,
            open_web: inputs.open_web_requested && !restricted,
            search: !restricted,
        }
    }

    /// A policy that denies everything.
    #[must_use]
    pub fn deny_all() -> Self {
        Self {
            allow: Vec::new(),
            deny: Vec::new(),
            docs: Vec::new(),
            restricted: false,
            open_web: false,
            search: false,
        }
    }

    /// The policy with `internet.fetch` switched off: the allow set, the documentation list and
    /// open web are cleared, the deny-list stays. For a loop that declared search but not fetch
    /// (LOOP-FR-26: the two are declared and enforced independently). Search is unchanged.
    #[must_use]
    pub fn without_fetch(mut self) -> Self {
        self.allow.clear();
        self.docs.clear();
        self.open_web = false;
        self
    }

    /// The policy with `internet.search` switched off. For a loop that declared fetch but not
    /// search. Fetch is unchanged.
    #[must_use]
    pub const fn without_search(mut self) -> Self {
        self.search = false;
        self
    }

    fn host_gate(&self, host: &str) -> Result<Host, DenyReason> {
        let host = Host::parse(host)?;
        if any_matches(&self.deny, &host) {
            return Err(DenyReason::DenyListed);
        }
        Ok(host)
    }

    /// A VM connection: CONNECT to port 443 or plain HTTP to port 80. Allowed iff the port is one
    /// of those and the allow set matches; the deny-list wins.
    #[must_use]
    pub fn connect(&self, host: &str, port: u16) -> Decision {
        let host = match self.host_gate(host) {
            Ok(h) => h,
            Err(r) => return Decision::Deny(r),
        };
        if port != HTTPS_PORT && port != HTTP_PORT {
            return Decision::Deny(DenyReason::PortNotAllowed);
        }
        if any_matches(&self.allow, &host) {
            Decision::Allow(Basis::Allowlist)
        } else {
            Decision::Deny(DenyReason::NotAllowed)
        }
    }

    /// An `internet.fetch` hop: `https` on 443 or `http` on 80; the allow set, the documentation
    /// list, or open web; the deny-list wins.
    #[must_use]
    pub fn fetch(&self, host: &str, scheme: Scheme, port: u16) -> Decision {
        let host = match self.host_gate(host) {
            Ok(h) => h,
            Err(r) => return Decision::Deny(r),
        };
        let port_ok = matches!(
            (scheme, port),
            (Scheme::Https, HTTPS_PORT) | (Scheme::Http, HTTP_PORT)
        );
        if !port_ok {
            return Decision::Deny(DenyReason::PortNotAllowed);
        }
        if any_matches(&self.allow, &host) {
            Decision::Allow(Basis::Allowlist)
        } else if any_matches(&self.docs, &host) {
            Decision::Allow(Basis::Docs)
        } else if self.open_web && !self.restricted {
            // Checked again here: a policy deserialised from the wire must not open the web
            // while a restricted class is on, whatever its `open_web` field says.
            Decision::Allow(Basis::OpenWeb)
        } else {
            Decision::Deny(DenyReason::NotAllowed)
        }
    }

    /// `internet.search`: available unless a restricted class is on.
    #[must_use]
    pub const fn search(&self) -> Decision {
        if self.search && !self.restricted {
            Decision::Allow(Basis::Search)
        } else {
            Decision::Deny(DenyReason::SearchRestricted)
        }
    }

    /// Who may add an exception to this policy.
    #[must_use]
    pub const fn exception_authority(&self) -> ExceptionAuthority {
        if self.restricted {
            ExceptionAuthority::AdminOnly
        } else {
            ExceptionAuthority::Owner
        }
    }
}

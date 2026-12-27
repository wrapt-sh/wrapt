//! What a plugin registers at run time must be inside what its manifest declares
//! (ADR-0115 section 4: "code that registers anything outside it fails").

use std::collections::BTreeSet;
use std::fmt;

use crate::manifest::Manifest;

/// Everything a plugin's code registered, as plain names.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Registered {
    /// MCP tool names.
    pub tools: Vec<String>,
    /// MCP toolsets.
    pub toolsets: Vec<String>,
    /// Scopes.
    pub scopes: Vec<String>,
    /// Settings keys.
    pub settings: Vec<String>,
    /// Event types published.
    pub events_published: Vec<String>,
    /// Event types consumed.
    pub events_consumed: Vec<String>,
    /// Job kinds.
    pub jobs: Vec<String>,
    /// Data classes.
    pub data_classes: Vec<String>,
    /// Search providers.
    pub search_providers: Vec<String>,
    /// Review-queue handlers.
    pub review_handlers: Vec<String>,
}

/// The kind of a violation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ViolationKind {
    /// A tool not in `permissions.mcp_tools`.
    ToolNotDeclared,
    /// A toolset not in `permissions.toolsets`.
    ToolsetNotDeclared,
    /// A scope not in `permissions.scopes`.
    ScopeNotDeclared,
    /// A settings key not in `permissions.settings`.
    SettingNotDeclared,
    /// An event published but not in `permissions.events_publish`.
    EventPublishNotDeclared,
    /// An event consumed but not in `permissions.events_consume`.
    EventConsumeNotDeclared,
    /// A job kind not in `permissions.jobs`.
    JobNotDeclared,
    /// A data class not in `permissions.data_classes`.
    DataClassNotDeclared,
    /// A search provider not in `permissions.search_providers`.
    SearchProviderNotDeclared,
    /// A review handler not in `permissions.review_handlers`.
    ReviewHandlerNotDeclared,
}

impl ViolationKind {
    /// The manifest field the registration should have been listed in.
    #[must_use]
    pub fn field(self) -> &'static str {
        match self {
            Self::ToolNotDeclared => "permissions.mcp_tools",
            Self::ToolsetNotDeclared => "permissions.toolsets",
            Self::ScopeNotDeclared => "permissions.scopes",
            Self::SettingNotDeclared => "permissions.settings",
            Self::EventPublishNotDeclared => "permissions.events_publish",
            Self::EventConsumeNotDeclared => "permissions.events_consume",
            Self::JobNotDeclared => "permissions.jobs",
            Self::DataClassNotDeclared => "permissions.data_classes",
            Self::SearchProviderNotDeclared => "permissions.search_providers",
            Self::ReviewHandlerNotDeclared => "permissions.review_handlers",
        }
    }
}

/// One registration the manifest does not declare.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Violation {
    /// What kind of registration.
    pub kind: ViolationKind,
    /// The registered name.
    pub name: String,
}

impl fmt::Display for Violation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:?}: {:?} is registered but not listed in {}",
            self.kind,
            self.name,
            self.kind.field()
        )
    }
}

fn missing(
    out: &mut BTreeSet<Violation>,
    kind: ViolationKind,
    registered: &[String],
    declared: &[String],
) {
    for name in registered {
        if !declared.contains(name) {
            out.insert(Violation {
                kind,
                name: name.clone(),
            });
        }
    }
}

/// Registrations that are not in the manifest permissions, sorted and without duplicates.
#[must_use]
pub fn registrations(manifest: &Manifest, registered: &Registered) -> Vec<Violation> {
    let p = &manifest.permissions;
    let mut out = BTreeSet::new();
    missing(
        &mut out,
        ViolationKind::ToolNotDeclared,
        &registered.tools,
        &p.mcp_tools
            .iter()
            .map(|t| t.name.clone())
            .collect::<Vec<_>>(),
    );
    missing(
        &mut out,
        ViolationKind::ToolsetNotDeclared,
        &registered.toolsets,
        &p.toolsets,
    );
    missing(
        &mut out,
        ViolationKind::ScopeNotDeclared,
        &registered.scopes,
        &p.scopes,
    );
    missing(
        &mut out,
        ViolationKind::SettingNotDeclared,
        &registered.settings,
        &p.settings,
    );
    missing(
        &mut out,
        ViolationKind::EventPublishNotDeclared,
        &registered.events_published,
        &p.events_publish,
    );
    missing(
        &mut out,
        ViolationKind::EventConsumeNotDeclared,
        &registered.events_consumed,
        &p.events_consume,
    );
    missing(
        &mut out,
        ViolationKind::JobNotDeclared,
        &registered.jobs,
        &p.jobs,
    );
    missing(
        &mut out,
        ViolationKind::DataClassNotDeclared,
        &registered.data_classes,
        &p.data_classes,
    );
    missing(
        &mut out,
        ViolationKind::SearchProviderNotDeclared,
        &registered.search_providers,
        &p.search_providers,
    );
    missing(
        &mut out,
        ViolationKind::ReviewHandlerNotDeclared,
        &registered.review_handlers,
        &p.review_handlers,
    );
    out.into_iter().collect()
}

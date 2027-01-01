//! What the plugins add to the shell (ADR-0115, module author guide section 5): their Inbox types,
//! describers and condition checks, their proposal kinds and comment rules, and the handles they
//! take from the shell once its services exist.
//!
//! Each plugin that has any of these writes them in its own adapter, in `shell(parts, &lates)`,
//! and says `shell = true` in `wiring.toml`; the generated `shell_parts` calls the adapters of the
//! plugins in this build in the lock's registration order. The shell's adapter makes the
//! [`ShellParts`] and names no plugin.

use std::collections::HashMap;
use std::sync::Arc;

use wrapt_core::refs::Prefix;
use wrapt_shell::{ShellDeps, ShellRegistryBuilder};
use wrapt_shell_api::{
    ApplyHandler, CommentPolicy, CommentService, ConditionCheck, InboxDescriber, InboxService,
    InboxTypeSpec, ProposalService,
};

use crate::Platform;

/// The shell's services, for the handles a plugin takes from it.
pub(crate) struct ShellServices {
    deps: ShellDeps,
}

impl ShellServices {
    pub(crate) const fn new(deps: ShellDeps) -> Self {
        Self { deps }
    }

    /// The proposal gate: where an agent's held changes go.
    pub(crate) fn proposals(&self) -> Arc<dyn ProposalService> {
        wrapt_shell::proposal_service(self.deps.clone())
    }

    /// The Inbox.
    pub(crate) fn inbox(&self) -> Arc<dyn InboxService> {
        wrapt_shell::inbox_service(self.deps.clone())
    }

    /// The comments.
    pub(crate) fn comments(&self) -> Arc<dyn CommentService> {
        wrapt_shell::comment_service(self.deps.clone())
    }
}

/// Hands a plugin the shell's services.
type Bind = Box<dyn FnOnce(&Platform, &ShellServices)>;

/// What the plugins add to the shell, collected before its registry is built.
pub(crate) struct ShellParts {
    builder: ShellRegistryBuilder,
    /// The module that owns each prefix with a comment rule: the rule is not asked while the
    /// module is not enabled.
    comment_owners: HashMap<Prefix, &'static str>,
    binds: Vec<Bind>,
}

impl ShellParts {
    /// Starts with what the shell and the core register themselves.
    pub(crate) fn new(builder: ShellRegistryBuilder) -> Self {
        Self {
            builder,
            comment_owners: HashMap::new(),
            binds: Vec::new(),
        }
    }

    fn add(&mut self, add: impl FnOnce(ShellRegistryBuilder) -> ShellRegistryBuilder) {
        self.builder = add(std::mem::take(&mut self.builder));
    }

    /// The Inbox types of `module` and the describers that turn events into its items.
    pub(crate) fn inbox(
        &mut self,
        module: &'static str,
        types: impl IntoIterator<Item = InboxTypeSpec>,
        describers: impl IntoIterator<Item = (&'static str, Arc<dyn InboxDescriber>)>,
    ) {
        self.add(|builder| {
            types
                .into_iter()
                .fold(builder, wrapt_shell::ShellRegistryBuilder::inbox_type)
        });
        self.add(|builder| {
            describers
                .into_iter()
                .fold(builder, |b, (kind, d)| b.describer_of(module, kind, d))
        });
    }

    /// The checks of the condition types among the Inbox types.
    pub(crate) fn conditions(
        &mut self,
        checks: impl IntoIterator<Item = (&'static str, Arc<dyn ConditionCheck>)>,
    ) {
        self.add(|builder| {
            checks
                .into_iter()
                .fold(builder, |b, (kind, check)| b.condition(kind, check))
        });
    }

    /// The handlers of the module's proposal kinds.
    pub(crate) fn proposals(&mut self, handlers: impl IntoIterator<Item = Arc<dyn ApplyHandler>>) {
        self.add(|builder| {
            handlers
                .into_iter()
                .fold(builder, ShellRegistryBuilder::apply_handler)
        });
    }

    /// Who may comment on the entities of `prefix`, which `module` owns.
    pub(crate) fn comments(
        &mut self,
        module: &'static str,
        prefix: Prefix,
        policy: Arc<dyn CommentPolicy>,
    ) {
        self.comment_owners.insert(prefix, module);
        self.add(|builder| builder.comment_policy(prefix, policy));
    }

    /// Runs `bind` once the shell's services exist, in every process role.
    pub(crate) fn bind(&mut self, bind: impl FnOnce(&Platform, &ShellServices) + 'static) {
        self.binds.push(Box::new(bind));
    }

    /// The registry, the owners of the prefixes with a comment rule, and the handles to bind.
    pub(crate) fn finish(
        self,
    ) -> (
        ShellRegistryBuilder,
        HashMap<Prefix, &'static str>,
        ShellBinds,
    ) {
        (self.builder, self.comment_owners, ShellBinds(self.binds))
    }
}

/// The handles the plugins take from the shell.
pub(crate) struct ShellBinds(Vec<Bind>);

impl ShellBinds {
    /// Hands them out.
    pub(crate) fn run(self, p: &Platform, deps: ShellDeps) {
        let services = ShellServices::new(deps);
        for bind in self.0 {
            bind(p, &services);
        }
    }
}

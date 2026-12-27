//! The agent alarm hook (ADR-0057 control 14, AG6a plan D12): how the platform tells a module
//! that an agent credential misbehaved, so the module can contain the thread or loop run that owns
//! the grant.
//!
//! Identity raises [`AgentAlarmKind::TokenSandboxMismatch`] and the MCP gateway raises
//! [`AgentAlarmKind::WriteRateLimited`]. The composition registers at most one [`AgentAlarm`]
//! (`AppBuilder::agent_alarm`); without one, raising is a no-op.
//!
//! The hook is **fire and forget**: [`AgentAlarm::raise`] is synchronous, returns at once and
//! cannot fail, because it runs on the request path of the very credential under suspicion.
//! An implementation that needs IO spawns a task or enqueues a durable job (Threads enqueues
//! `threads.contain`, which works on every instance) and logs its own failures.

use std::fmt;
use std::sync::{Arc, OnceLock};

use crate::Ctx;
use crate::id::GrantId;

/// What happened to an agent grant.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum AgentAlarmKind {
    /// A live agent token was presented on the sandbox listener by a sandbox other than the one
    /// the grant is bound to (token replay). The request was refused.
    TokenSandboxMismatch {
        /// The grant the token belongs to.
        grant_id: GrantId,
        /// The sandbox id the caller presented, if it is a well-formed sandbox id; `None` when it
        /// is not (the raw header is never passed on).
        presented_sandbox: Option<String>,
    },
    /// The agent write charge refused a write (the agent's daily write budget is spent).
    WriteRateLimited {
        /// The grant the caller acts under.
        grant_id: GrantId,
    },
}

impl AgentAlarmKind {
    /// The grant the alarm is about.
    #[must_use]
    pub const fn grant_id(&self) -> GrantId {
        match self {
            Self::TokenSandboxMismatch { grant_id, .. } | Self::WriteRateLimited { grant_id } => {
                *grant_id
            }
        }
    }
}

/// Receives agent alarms. See the [module documentation](self).
pub trait AgentAlarm: Send + Sync {
    /// Raises `kind`. Must return quickly and must not panic; `cx` is the context of the request
    /// (or the platform's own) the alarm came from.
    fn raise(&self, cx: &Ctx, kind: AgentAlarmKind);
}

/// An [`AgentAlarm`] bound after construction, for an implementation that needs handles the
/// composition builds later (such as the jobs handle). Raising before [`bind`](Self::bind) is a
/// no-op, and the first bind wins.
#[derive(Clone, Default)]
pub struct LateAgentAlarm {
    inner: Arc<OnceLock<Arc<dyn AgentAlarm>>>,
}

impl LateAgentAlarm {
    /// An unbound alarm.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Binds the implementation; returns `false` when one was bound already.
    pub fn bind(&self, alarm: Arc<dyn AgentAlarm>) -> bool {
        self.inner.set(alarm).is_ok()
    }
}

impl AgentAlarm for LateAgentAlarm {
    fn raise(&self, cx: &Ctx, kind: AgentAlarmKind) {
        if let Some(alarm) = self.inner.get() {
            alarm.raise(cx, kind);
        }
    }
}

impl fmt::Debug for LateAgentAlarm {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LateAgentAlarm")
            .field("bound", &self.inner.get().is_some())
            .finish()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::time::SystemClock;

    #[derive(Default)]
    struct Recorder(Mutex<Vec<AgentAlarmKind>>);

    impl AgentAlarm for Recorder {
        fn raise(&self, _cx: &Ctx, kind: AgentAlarmKind) {
            self.0.lock().unwrap().push(kind);
        }
    }

    #[test]
    fn a_late_alarm_is_a_no_op_until_bound_and_the_first_bind_wins() {
        let cx = Ctx::system("test", Arc::new(SystemClock));
        let late = LateAgentAlarm::new();
        let grant_id = GrantId::new();
        let kind = AgentAlarmKind::WriteRateLimited { grant_id };
        late.raise(&cx, kind.clone());
        let first = Arc::new(Recorder::default());
        assert!(late.bind(first.clone()));
        assert!(!late.bind(Arc::new(Recorder::default())));
        late.raise(&cx, kind.clone());
        assert_eq!(*first.0.lock().unwrap(), vec![kind.clone()]);
        assert_eq!(kind.grant_id(), grant_id);
    }
}

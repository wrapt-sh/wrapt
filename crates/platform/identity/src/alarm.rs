//! The agent alarm of token replay (ADR-0057 control 14, AG6a plan D12): what identity does when a
//! live `hrn_agt_` token is presented on the sandbox listener by a sandbox other than the one its
//! grant is bound to.
//!
//! The request is refused exactly as before (`unauthenticated`). In addition, at most once per
//! grant per minute (the throttle covers both, so a replaying client cannot turn the refusals into
//! database load), identity writes a security audit row
//! ([`IdentityEvent::AgentTokenSandboxMismatch`]) and raises
//! [`AgentAlarmKind::TokenSandboxMismatch`] on the registered [`AgentAlarm`]. Neither can fail the
//! request: errors are logged, and with no alarm registered the hook is a no-op.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use wrapt_core::alarm::{AgentAlarm, AgentAlarmKind};
use wrapt_core::id::{GrantId, UserId};
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;

use crate::agents::valid_sandbox_id;
use crate::events::IdentityEvent;
use crate::secrets::plus;
use crate::{Identity, IdentityError, SCHEMA};

/// How often one grant may raise the mismatch alarm.
const MISMATCH_EVERY_SECS: i64 = 60;

/// The registered hook and the throttle.
#[derive(Default)]
pub(crate) struct AlarmState {
    hook: OnceLock<Arc<dyn AgentAlarm>>,
    last: Mutex<HashMap<GrantId, Timestamp>>,
}

impl AlarmState {
    /// Whether `grant` may raise now; records the time when it may.
    fn claim(&self, grant: GrantId, now: Timestamp) -> bool {
        let mut last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(at) = last.get(&grant)
            && now < plus(*at, MISMATCH_EVERY_SECS)
        {
            return false;
        }
        last.retain(|_, at| now < plus(*at, MISMATCH_EVERY_SECS));
        last.insert(grant, now);
        true
    }
}

impl Identity {
    /// Registers the hook that receives identity's agent alarms (once; the first registration
    /// wins and `false` says there was one). The composition calls it with
    /// `AppBuilder::agent_alarm`'s hook. Without one, alarms are not raised.
    pub fn set_agent_alarm(&self, alarm: Arc<dyn AgentAlarm>) -> bool {
        self.alarm().hook.set(alarm).is_ok()
    }

    /// A live token of `grant` was presented by `presented`, which is not the grant's sandbox.
    /// Audits and raises, throttled; never fails.
    pub(crate) async fn token_sandbox_mismatch(
        &self,
        grant: GrantId,
        user: UserId,
        presented: &str,
        now: Timestamp,
    ) {
        if !self.alarm().claim(grant, now) {
            return;
        }
        let presented_sandbox = valid_sandbox_id(presented).then(|| presented.to_owned());
        let cx = self.system_cx();
        if let Err(error) = self
            .record_mismatch(&cx, grant, user, presented_sandbox.clone())
            .await
        {
            tracing::warn!(%error, %grant, "the token-replay audit row could not be written");
        }
        if let Some(hook) = self.alarm().hook.get() {
            hook.raise(
                &cx,
                AgentAlarmKind::TokenSandboxMismatch {
                    grant_id: grant,
                    presented_sandbox,
                },
            );
        }
    }

    async fn record_mismatch(
        &self,
        cx: &wrapt_core::Ctx,
        grant: GrantId,
        user: UserId,
        presented_sandbox: Option<String>,
    ) -> Result<(), IdentityError> {
        let mut tx = Tx::begin(self.db(), SCHEMA, cx).await?;
        let recorded = self
            .sink()
            .record(
                &mut tx,
                IdentityEvent::AgentTokenSandboxMismatch {
                    grant_id: grant,
                    user_id: user,
                    presented_sandbox,
                },
            )
            .await;
        match recorded {
            Ok(()) => Ok(tx.commit().await?),
            Err(e) => {
                tx.rollback().await?;
                Err(e)
            }
        }
    }
}

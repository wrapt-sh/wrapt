//! The contracts that installed plugins answer, for whoever calls them in the server.

use wrapt_core::ErrorCode;
use wrapt_core::remote::{Call as ContractCall, Carried, Carrier, Lost};
use wrapt_plugin_link::wire::{self, PLUGIN};
use wrapt_plugin_link::{Answer, Call, Caller, LinkError};

use super::calls::{CallError, repeat_of};
use super::{Offer, Programs};
use crate::Plugins;

/// Brings the calls of a contract to the plugin that answers this major version of it now. Which
/// one that is can change at any time, and there may be none. See [`Plugins::carrier`].
#[derive(Clone)]
pub struct PluginCarrier {
    plugins: Plugins,
    version: u32,
}

impl Plugins {
    /// The client's way to version `version` of any contract, for `Remote<Trait>::new`. It can be
    /// made before the programs are bound.
    #[must_use]
    pub fn carrier(&self, version: u32) -> PluginCarrier {
        PluginCarrier {
            plugins: self.clone(),
            version,
        }
    }
}

impl Programs {
    /// The enabled plugin that answers version `version` of `contract`.
    #[must_use]
    pub fn provider(&self, contract: &str, version: u32) -> Option<Offer> {
        // The name of a contract begins with the module of the plugin, so there is at most one.
        self.offers()
            .iter()
            .find(|o| o.enabled && o.manifest.provides.contracts.get(contract) == Some(&version))
            .cloned()
    }
}

impl Carrier for PluginCarrier {
    fn carry<'a>(&'a self, call: ContractCall<'a>) -> Carried<'a> {
        Box::pin(async move {
            let caller = Caller::of(&match call.cx {
                Some(cx) => cx.clone(),
                None => self.programs()?.cx(),
            });
            // A key of its own: what the server sends twice is for the method itself to notice.
            let key = format!("contract:{}", uuid::Uuid::new_v4());
            let (contract, method) = (call.contract, call.method);
            self.pass_on(&caller, contract, method, call.arguments.to_vec(), key)
                .await
        })
    }
}

impl PluginCarrier {
    /// As [`carry`](Carrier::carry), for a caller and a name that come from another plugin. The
    /// plugin that answers sees exactly this caller. It does a call that writes once for each
    /// `key`, and gives a repeat the first answer.
    ///
    /// # Errors
    /// [`Lost`], which says whether the call may have been done.
    pub async fn pass_on(
        &self,
        caller: &Caller,
        contract: &str,
        method: &str,
        arguments: Vec<u8>,
        key: String,
    ) -> Result<Vec<u8>, Lost> {
        let programs = self.programs()?;
        let plugin = programs
            .provider(contract, self.version)
            .ok_or_else(|| Lost::NotReached(format!("no plugin that is on provides {contract}")))?;
        // Only what the plugin says it answers goes into the path.
        let described = plugin
            .describe
            .contracts
            .iter()
            .find(|c| c.name == contract);
        let has = |methods: &[String]| methods.iter().any(|m| m == method);
        let writes = match described {
            Some(c) if has(&c.writes) => true,
            Some(c) if has(&c.reads) => false,
            _ => {
                return Err(Lost::Refused {
                    code: ErrorCode::NotFound,
                    message: format!("the plugin does not answer {contract}/{method}"),
                });
            }
        };
        let path = format!("{PLUGIN}/contract/{contract}/{method}");
        let mut request = Call::post(&path, &());
        request.body = arguments.into();
        request.idempotency = writes.then_some(&key);
        let asked = programs.ask(&plugin.id, Some(caller), &request).await;
        let answer = asked.map_err(lost).and_then(|(answer, _)| read(&answer));
        answer.inspect_err(|error| {
            // What the plugin says may name people, and this log can leave the server.
            let why = match error {
                Lost::Refused { code, .. } => format!("it refused: {code}"),
                lost => lost.to_string(),
            };
            tracing::warn!(
                plugin = plugin.id,
                contract,
                method,
                why,
                "a contract gave no answer"
            );
        })
    }

    fn programs(&self) -> Result<&Programs, Lost> {
        self.plugins
            .process_plugins()
            .ok_or_else(|| Lost::NotReached("this process of Wrapt runs no plugins".to_owned()))
    }
}

pub(super) fn read(answer: &Answer) -> Result<Vec<u8>, Lost> {
    if repeat_of(answer) == Some(wire::RUNNING) {
        return Err(Lost::NoAnswer("the plugin still works on it".to_owned()));
    }
    if answer.status.is_success() {
        return Ok(answer.body.to_vec());
    }
    let problem = answer.json::<()>().err();
    Err(problem.map_or_else(
        || Lost::NoAnswer(answer.status.to_string()),
        |e| lost(e.into()),
    ))
}

const BEING_UPDATED: &str = "the plugin is being updated";
const SWITCHED_OFF: &str = "the plugin is switched off";

/// Only a refusal has the plugin's words: they are for the one who asked.
pub(super) fn lost(error: CallError) -> Lost {
    match error {
        CallError::Link(LinkError::Refused {
            status,
            code,
            detail,
        }) => match status {
            400..500 => Lost::Refused {
                code: code.parse().unwrap_or(ErrorCode::MalformedRequest),
                message: detail,
            },
            503 if code == wire::PAUSED => Lost::NotReached(BEING_UPDATED.to_owned()),
            503 if code == wire::OFF => Lost::NotReached(SWITCHED_OFF.to_owned()),
            _ => Lost::NoAnswer(format!("the plugin answered {status}")),
        },
        CallError::NotRunning | CallError::Link(LinkError::Unreachable(_)) => {
            Lost::NotReached(error.to_string())
        }
        CallError::Link(_) => Lost::NoAnswer(error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answer(status: u16, body: &str) -> Answer {
        Answer {
            status: axum::http::StatusCode::from_u16(status).unwrap(),
            headers: axum::http::HeaderMap::new(),
            body: body.to_owned().into(),
        }
    }

    #[test]
    fn only_what_certainly_did_not_happen_counts_as_not_done() {
        assert_eq!(read(&answer(200, "{\"ok\":1}")).unwrap(), b"{\"ok\":1}");
        let paused = read(&answer(503, r#"{"code":"plugin_paused","detail":"wait"}"#));
        let why = BEING_UPDATED.to_owned();
        assert_eq!(paused, Err(Lost::NotReached(why)));
        let failed = read(&answer(
            500,
            r#"{"code":"Ann Example","detail":"Ann Example"}"#,
        ));
        let why = "the plugin answered 500".to_owned();
        assert_eq!(failed, Err(Lost::NoAnswer(why)));
        let forbidden = read(&answer(403, r#"{"code":"forbidden","detail":"no"}"#));
        let code = ErrorCode::Forbidden;
        let message = "no".to_owned();
        assert_eq!(forbidden, Err(Lost::Refused { code, message }));
        for (status, body) in [
            (503, r#"{"code":"database_unavailable"}"#),
            (500, ""),
            (302, ""),
        ] {
            let read = read(&answer(status, body));
            assert!(matches!(read, Err(Lost::NoAnswer(_))), "{status}: {read:?}");
        }
        let mut running = answer(409, r#"{"code":"idempotency_in_progress"}"#);
        let value = axum::http::HeaderValue::from_static(wire::RUNNING);
        running.headers.insert(wire::REPEAT, value);
        assert!(matches!(read(&running), Err(Lost::NoAnswer(_))));
        assert!(matches!(lost(CallError::NotRunning), Lost::NotReached(_)));
        let broken = CallError::Link(LinkError::Broken("reset".to_owned()));
        assert!(matches!(lost(broken), Lost::NoAnswer(_)));
    }
}

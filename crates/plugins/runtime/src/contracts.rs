//! The contracts the plugin answers.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::response::{IntoResponse as _, Response};
use axum::routing::post;
use http::{StatusCode, header};
use wrapt_core::remote::Unserved;
use wrapt_plugin_link::server::refuse;
use wrapt_plugin_link::wire::Contract;
use wrapt_plugin_link::{CallerOf, IdempotencyKey, Rights};

use crate::builder::{ContractHandler, Factory, Host, Provided};
use crate::gate::Work;
use crate::replies::Fingerprint;
use crate::serve::{Plugin, Refused, Served, context, once, unavailable};

/// Every contract by its name.
pub(crate) type Contracts = BTreeMap<&'static str, (Provided, ContractHandler)>;

pub(crate) fn of(
    registered: Vec<(Provided, Factory<ContractHandler>)>,
    host: &Host,
) -> Result<Contracts, String> {
    let mut all = Contracts::new();
    for (provided, make) in registered {
        let name = provided.name;
        if all.insert(name, (provided, make(host))).is_some() {
            return Err(format!("the contract {name} is registered twice"));
        }
    }
    Ok(all)
}

pub(crate) fn described(contracts: &Contracts) -> Vec<Contract> {
    let texts = |list: &[&str]| list.iter().map(|m| (*m).to_owned()).collect();
    contracts
        .values()
        .map(|(c, _)| Contract {
            name: c.name.to_owned(),
            version: c.version,
            reads: texts(c.reads),
            writes: texts(c.writes),
        })
        .collect()
}

pub(crate) fn router() -> Router<Arc<Served>> {
    Router::new().route("/contract/{contract}/{method}", post(answer))
}

async fn answer(
    State(plugin): Plugin,
    Path((contract, method)): Path<(String, String)>,
    who: CallerOf,
    IdempotencyKey(key): IdempotencyKey,
    body: Bytes,
) -> Result<Response, Refused> {
    let unknown = || {
        Refused(
            StatusCode::NOT_FOUND,
            "not_found",
            format!("There is no method {contract}/{method}."),
        )
    };
    let (provided, handler) = plugin.contracts.get(&*contract).ok_or_else(unknown)?;
    let work = if provided.writes.contains(&&*method) {
        Work::Write
    } else if provided.reads.contains(&&*method) {
        Work::Read
    } else {
        return Err(unknown());
    };
    let cx = context(&who, &plugin.host.clock)?;
    let known = plugin.host.core.hold(&who);
    let busy = match plugin.gate.enter(work) {
        Ok(busy) => busy,
        Err(mode) => return Ok(unavailable(mode)),
    };
    let call = Fingerprint::of(&[
        b"contract",
        contract.as_bytes(),
        method.as_bytes(),
        &body,
        &rights_of(&who),
    ]);
    let answered = handler(cx.clone(), method, body);
    let run = async move {
        let _until_done = (known, busy);
        answer_of(answered.await)
    };
    Ok(once(&plugin, cx, key, call, run).await)
}

/// What the caller may do. A repeat with other rights does not get the first answer.
fn rights_of(who: &CallerOf) -> Vec<u8> {
    let mut rights = serde_json::to_value(Rights::of(&who.caller.principal)).unwrap_or_default();
    // The groups come in any order.
    if let Some(ids) = rights["principal_ids"].as_array_mut() {
        ids.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
    }
    rights.to_string().into_bytes()
}

/// What a `serve_<trait>` says, as the answer to the call.
pub(crate) fn answer_of(served: Result<Vec<u8>, Unserved>) -> Response {
    let problem = match served {
        Ok(answer) => {
            return ([(header::CONTENT_TYPE, "application/json")], answer).into_response();
        }
        Err(problem) => problem,
    };
    let (status, code) = match problem {
        Unserved::NoSuchMethod => (StatusCode::NOT_FOUND, "not_found"),
        Unserved::Unreadable(_) => (StatusCode::UNPROCESSABLE_ENTITY, "malformed_request"),
        Unserved::Unwritable(_) => (StatusCode::INTERNAL_SERVER_ERROR, "internal"),
    };
    refuse(status, code, &problem.to_string())
}

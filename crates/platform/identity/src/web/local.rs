//! `POST /auth/local/sign-in` and the step-up page of a `local` session (OV1b plan D7).
//!
//! The local owner has no credential: this computer is the proof. The sign-in needs a proven-local
//! request ([`crate::local_access::proven_local`]), same origin and local mode, rechecked under the
//! instance lock with the session started in the same transaction. Every refusal is the same
//! `404`, so a remote prober learns nothing.

use axum::body::Bytes;
use axum::extract::State;
use axum::response::Response;
use http::StatusCode;
use http::request::Parts;
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::auth::Credentials;

use super::setup::wants_json;
use super::{add_cookie, form_map, html, json_response, peer_ip, redirect, user_agent};
use crate::model::SignInMethod;
use crate::password::SessionRequest;
use crate::{Authentication, Identity, Listener};

fn not_found() -> Response {
    html::page(
        StatusCode::NOT_FOUND,
        "Not found",
        "<p>There is nothing here.</p>",
    )
}

/// The raw `return` value of the post: a JSON field or a form field.
fn raw_return(json: bool, body: &[u8]) -> Option<String> {
    if json {
        let value: Value = serde_json::from_slice(body).ok()?;
        value.get("return")?.as_str().map(str::to_owned)
    } else {
        form_map(body).remove("return")
    }
}

pub(super) async fn sign_in(
    State(identity): State<Identity>,
    parts: Parts,
    body: Bytes,
) -> Response {
    if !identity.proven_local(&parts) || !identity.same_origin(&parts.headers) {
        return not_found();
    }
    let json = wants_json(&parts);
    let ret = identity.return_path(raw_return(json, &body).as_deref());
    let started = identity
        .instance()
        .local_sign_in(&SessionRequest {
            presented: Some(&parts.headers),
            ip: peer_ip(&parts),
            user_agent: user_agent(&parts),
        })
        .await;
    match started {
        Ok(Some(session)) => {
            let response = if json {
                json_response(StatusCode::OK, &json!({"redirect": ret}))
            } else {
                redirect(&ret)
            };
            add_cookie(
                add_cookie(response, &session.set_cookie),
                &session.clear_legacy_cookies,
            )
        }
        Ok(None) => not_found(),
        Err(e) => {
            tracing::warn!(code = ?wrapt_core::HasErrorCode::error_code(&e), "identity: the local sign-in failed");
            not_found()
        }
    }
}

/// The button the server's own sign-in page shows while local sign-in is available.
pub(super) fn sign_in_form(ret: &str) -> String {
    format!(
        "<form method=\"post\" action=\"/auth/local/sign-in\">\
         <input type=\"hidden\" name=\"return\" value=\"{}\">\
         <button type=\"submit\">Continue on this computer</button></form>",
        html::escape(ret)
    )
}

/// Whether local sign-in is on offer to this request: proven local and local mode.
pub(super) async fn available(identity: &Identity, parts: &Parts) -> bool {
    identity.proven_local(parts) && matches!(identity.instance().local_mode().await, Ok(Some(_)))
}

/// The "Confirm it is you" page, for a presented `local` session on a proven-local request while
/// local mode holds; otherwise `None`.
pub(super) async fn step_up_page(
    identity: &Identity,
    parts: &Parts,
    ret: &str,
) -> Option<Response> {
    if !identity.proven_local(parts) {
        return None;
    }
    let resolved = identity
        .resolve(&Credentials {
            listener: Listener::Public,
            session: identity
                .session_cookie_value(&parts.headers)
                .map(str::to_owned),
            authorization: None,
            client_ip: peer_ip(parts),
            sandbox: None,
        })
        .await
        .ok()?;
    let Authentication::Session { principal, session } = resolved else {
        return None;
    };
    if !is_local_session(identity, principal.user_id, session.id).await {
        return None;
    }
    if identity.instance().local_mode().await.ok()? != Some(principal.user_id) {
        return None;
    }
    Some(html::card(
        StatusCode::OK,
        "Confirm it is you",
        &format!(
            "<div class=\"text\"><h1>Confirm it is you</h1><p class=\"muted\">Confirm that you are \
             using Wrapt on this computer. This keeps sensitive actions, such as creating your \
             account, behind a fresh sign-in.</p></div>{}",
            sign_in_form(ret)
        ),
    ))
}

/// Whether `session` of `user` is live and was started by the local sign-in.
async fn is_local_session(
    identity: &Identity,
    user: wrapt_core::id::UserId,
    session: Uuid,
) -> bool {
    let cx = identity.system_cx();
    let result = async {
        let mut tx = wrapt_db::Tx::begin(identity.db(), crate::SCHEMA, &cx).await?;
        let method: Option<String> = sqlx::query_scalar(
            "SELECT sign_in_method FROM identity.session \
             WHERE id = $1 AND user_id = $2 AND revoked_at IS NULL",
        )
        .bind(session)
        .bind(user.as_uuid())
        .fetch_optional(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok::<_, crate::IdentityError>(method)
    }
    .await;
    matches!(result, Ok(Some(m)) if m == SignInMethod::Local.as_str())
}

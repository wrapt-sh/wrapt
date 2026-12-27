//! `GET /auth/options` (OS6g, plan D3): what the SPA's sign-in pages need before a session
//! exists. Anonymous and `no-store`, like the other pre-session `/auth` routes (the same
//! `anonymous_auth` rate bucket, out of OpenAPI). It carries the instance name, whether setup is
//! pending, the enabled sign-in methods (password and passkey flags, external providers) exactly as the server's sign-in page lists them to anyone,
//! and the sign-up mode; no domain list, count or secret. `local` says whether the request is
//! proven to come from the computer the instance runs on (OV1b, `local_access`); `local_sign_in`
//! whether this browser signs in without a form (local mode).

use axum::extract::State;
use axum::response::Response;
use http::StatusCode;
use http::request::Parts;
use serde_json::{Value, json};

use super::{json_response, start_path};
use crate::providers::ProviderKind;
use crate::setup::SetupState;
use crate::{Identity, IdentityError};

/// The name shown when nothing says otherwise.
const DEFAULT_NAME: &str = "Wrapt";

async fn body(identity: &Identity, local: bool) -> Result<Value, IdentityError> {
    let providers = identity.effective_providers().await?;
    let password = providers
        .iter()
        .find(|p| p.kind == ProviderKind::Password)
        .map_or(identity.config().password.enabled, |p| p.enabled);
    let passkey = identity.passkey_enabled().await? && identity.passkey_relying_party().is_some();
    let magic_link = providers
        .iter()
        .any(|p| p.enabled && p.kind == ProviderKind::MagicLink);
    let external: Vec<Value> = providers
        .iter()
        .filter(|p| p.enabled && p.kind == ProviderKind::Oidc)
        .map(|p| {
            let mut entry = json!({
                "slug": p.slug,
                "display_name": p.display_name,
                "start_path": start_path(p),
            });
            if let Some(preset) = p.preset {
                entry["preset"] = json!(preset.as_str());
            }
            entry
        })
        .collect();
    let instance = identity.instance();
    let setup = match instance.state().await? {
        SetupState::Pending => "pending",
        SetupState::Complete => "complete",
    };
    let name = match identity.instance_name_source() {
        Some(source) => source.instance_name().await,
        None => None,
    }
    .filter(|n| !n.trim().is_empty())
    .unwrap_or_else(|| DEFAULT_NAME.to_owned());
    Ok(json!({
        "instance_name": name,
        "setup": setup,
        "admin_exists": instance.has_admin().await?,
        "password": password,
        "passkey": passkey,
        "magic_link": magic_link,
        "providers": external,
        "signup": identity.current_signup_policy().await?.mode.as_str(),
        "signup_email": identity.emailed_path_available().await?,
        "local": local,
        "local_sign_in": local && instance.local_mode().await?.is_some(),
        "mail": identity.reset_notifier().is_some()
            || identity.signup_notifier().is_some()
            || identity.magic_notifier().is_some(),
    }))
}

pub(super) async fn options(State(identity): State<Identity>, parts: Parts) -> Response {
    match body(&identity, identity.proven_local(&parts)).await {
        Ok(value) => json_response(StatusCode::OK, &value),
        Err(e) => {
            tracing::warn!(code = ?wrapt_core::HasErrorCode::error_code(&e), "identity: the sign-in options could not be read");
            json_response(
                StatusCode::SERVICE_UNAVAILABLE,
                &json!({"error": "unavailable"}),
            )
        }
    }
}

//! The Inbox item of a connection that needs a person (SV3 D8): `harness.connection_reauth`.
//!
//! `wrapt` is the platform's module name (`integrations` is not in `MODULES`), and the
//! integrations service crate may not depend on `wrapt-shell-api`, so the type and its
//! describer live in the shell's adapter. The service emits
//! `integrations.connection.reauth_required` with the people to tell (the owner of a user
//! connection, the active admins of an org connection); the describer turns it into one item
//! each. The item is about the connection, so `integrations.connection.connected` (the
//! reconnect) resolves it. The screens it points at (`/admin/integrations`,
//! `/settings/connections`) are follow-ups, so the link is a plain path in the body.

use std::sync::Arc;

use async_trait::async_trait;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::id::UserId;
use wrapt_integrations_api::dto::ScopeKind;
use wrapt_integrations_api::events::{
    CONNECTION_CONNECTED, CONNECTION_REAUTH_REQUIRED, ConnectionReauthRequiredV1,
};
use wrapt_shell_api::{
    Channel, ConditionCheck, ConditionItem, EventView, InboxClass, InboxDescriber, InboxDraft,
    InboxTypeSpec, Lifecycle, PrimaryAction, Severity,
};

/// The Inbox type id.
pub const TYPE_ID: &str = "harness.connection_reauth";

/// The type: an alert that stays until the connection is made again.
#[must_use]
pub fn inbox_type() -> InboxTypeSpec {
    InboxTypeSpec {
        id: TYPE_ID,
        class: InboxClass::Alert,
        severity: Severity::Bad,
        lifecycle: Lifecycle::Condition,
        group_key: Some("connection:{connection}"),
        default_channels: &[Channel::InApp, Channel::EmailImmediate],
        resolve_on: &[CONNECTION_CONNECTED],
        rate_limit_per_hour: 20,
        done_allowed: false,
    }
}

/// The describer of the reauth event.
#[must_use]
pub fn inbox_describer(
    names: impl Fn(&str) -> Option<String> + Send + Sync + 'static,
) -> (&'static str, Arc<dyn InboxDescriber>) {
    (
        CONNECTION_REAUTH_REQUIRED,
        Arc::new(Reauth {
            names: Arc::new(names),
        }),
    )
}

/// The condition check: a snoozed item reopens, because only `connected` ends the condition and
/// that resolves the item itself.
#[must_use]
pub fn condition_check() -> (&'static str, Arc<dyn ConditionCheck>) {
    (TYPE_ID, Arc::new(StillBroken))
}

struct StillBroken;

#[async_trait]
impl ConditionCheck for StillBroken {
    async fn still_true(&self, _cx: &Ctx, _item: &ConditionItem) -> bool {
        true
    }
}

/// How a provider id reads in a title. The first-party connectors' labels the title has always
/// used stay; any other provider reads as the connector's catalog name (`Descriptor.name`), then
/// as its capitalised id.
fn provider_name(id: &str, catalog: &dyn Fn(&str) -> Option<String>) -> String {
    match id {
        "github" | "github_user" => "GitHub".to_owned(),
        "google" => "Google Calendar".to_owned(),
        other => catalog(other).unwrap_or_else(|| {
            let mut chars = other.chars();
            chars.next().map_or_else(String::new, |first| {
                first.to_uppercase().chain(chars).collect()
            })
        }),
    }
}

/// Resolves a provider id to the connector's display name.
type CatalogNames = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

struct Reauth {
    names: CatalogNames,
}

impl InboxDescriber for Reauth {
    fn describe(&self, event: &EventView) -> Vec<InboxDraft> {
        if event.event_type != CONNECTION_REAUTH_REQUIRED {
            return Vec::new();
        }
        let Ok(payload) =
            serde_json::from_value::<ConnectionReauthRequiredV1>(event.payload.clone())
        else {
            return Vec::new();
        };
        let recipients: Vec<UserId> = payload
            .recipients
            .iter()
            .copied()
            .map(UserId::from_uuid)
            .collect();
        if recipients.is_empty() {
            return Vec::new();
        }
        let facts = &payload.connection;
        let provider = provider_name(&facts.provider, &*self.names);
        let connection: Uuid = facts.connection_id;
        let screen = match facts.scope_kind {
            ScopeKind::Org => "/admin/integrations",
            ScopeKind::User => "/settings/connections",
        };
        vec![InboxDraft {
            project_id: None,
            type_id: TYPE_ID.to_owned(),
            recipients,
            subject_ref: Some(event.subject_ref.clone()),
            source_ref: None,
            title: format!("{provider} needs to be reconnected"),
            body_md: format!(
                "The {provider} connection `{}` stopped working: the provider no longer accepts \
                 its credentials. Reconnect it at {screen}.",
                facts.display_name
            ),
            due_at: None,
            group_vars: [("connection".to_owned(), connection.to_string())]
                .into_iter()
                .collect(),
            primary_action: PrimaryAction::Open,
            dedupe_key: Some(format!("{TYPE_ID}:{connection}")),
            test: false,
        }]
    }
}

#[cfg(test)]
mod tests {
    use super::provider_name;

    fn none(_: &str) -> Option<String> {
        None
    }

    #[test]
    fn providers_read_as_their_display_names() {
        assert_eq!(provider_name("github", &none), "GitHub");
        assert_eq!(provider_name("github_user", &none), "GitHub");
        assert_eq!(provider_name("google", &none), "Google Calendar");
        assert_eq!(provider_name("stripe", &none), "Stripe");
    }

    #[test]
    fn a_provider_the_core_does_not_name_reads_as_its_catalog_name() {
        // The label of a vendor comes from the connector's descriptor, not from this file.
        let catalog = |id: &str| (id == "acme").then(|| "Acme Cloud".to_owned());
        assert_eq!(provider_name("acme", &catalog), "Acme Cloud");
        assert_eq!(provider_name("acme", &none), "Acme");
        assert_eq!(provider_name("github", &catalog), "GitHub");
    }
}

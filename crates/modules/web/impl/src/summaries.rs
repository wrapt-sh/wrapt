//! Member-readable property summaries (plan DT5 D8). The analytics directory returns
//! the full property; this module passes on only what the frame needs: never write keys or
//! internal networks, and only the current browser key.

use wrapt_analytics_api::Property;
use wrapt_authz::Action;
use wrapt_core::Ctx;
use wrapt_web_api::{WebConsentPolicy, WebError, WebProperty, WebPropertyList};

use crate::service::{Service, directory_error};

fn summary(p: Property) -> WebProperty {
    let browser_key = p
        .browser_keys
        .into_iter()
        .find(|k| k.expires_at.is_none())
        .map(|k| k.key);
    WebProperty {
        slug: p.slug,
        name: p.name,
        kind: p.kind,
        namespace: p.namespace,
        timezone: p.timezone,
        hosts: p.hosts,
        browser_key,
        consent_policy: WebConsentPolicy {
            version: p.consent_policy.version,
            default_mode: p.consent_policy.default_mode,
            modes: p.consent_policy.modes,
        },
    }
}

impl Service {
    /// Every property, by slug.
    ///
    /// # Errors
    /// Disabled, forbidden (guests: not found) or a store failure.
    pub async fn web_properties(&self, cx: &Ctx) -> Result<WebPropertyList, WebError> {
        self.gate(cx, Action::Read)?;
        let all = self
            .deps
            .properties
            .properties(cx)
            .await
            .map_err(directory_error)?;
        Ok(WebPropertyList {
            items: all.into_iter().map(summary).collect(),
            country_source: (self.deps.country_source)(),
        })
    }

    /// One property by slug.
    ///
    /// # Errors
    /// Disabled, not found, forbidden or a store failure.
    pub async fn web_property(&self, cx: &Ctx, slug: &str) -> Result<WebProperty, WebError> {
        self.gate(cx, Action::Read)?;
        let p = self
            .deps
            .properties
            .property(cx, slug)
            .await
            .map_err(directory_error)?;
        Ok(summary(p))
    }
}

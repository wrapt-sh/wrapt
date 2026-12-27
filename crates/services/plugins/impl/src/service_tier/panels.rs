//! Iframe panels of service plugins (PL8-2, D1): the absolute panel URLs and the origins the
//! server allows in `frame-src`. Everything is read from the approved (installed) manifest.

use url::Url;
use wrapt_plugin_sdk::manifest::Manifest;
use wrapt_plugins_api::PanelRef;

/// The panels of `manifest` with absolute URLs: the approved `service.endpoint` joined with each
/// panel path, exactly one slash between them, no query and no fragment. Empty when the manifest
/// has no service block, no panels or an unusable endpoint.
pub(crate) fn panel_refs(manifest: &Manifest) -> Vec<PanelRef> {
    let Some(service) = manifest.service.as_ref() else {
        return Vec::new();
    };
    let Ok(base) = Url::parse(&service.endpoint) else {
        return Vec::new();
    };
    service
        .panels
        .iter()
        .map(|p| {
            let mut url = base.clone();
            url.set_query(None);
            url.set_fragment(None);
            let path = p.path.split(['?', '#']).next().unwrap_or("");
            let joined = format!(
                "{}/{}",
                url.path().trim_end_matches('/'),
                path.trim_start_matches('/')
            );
            url.set_path(&joined);
            PanelRef {
                id: p.id.clone(),
                title: p.title.clone(),
                url: url.to_string(),
            }
        })
        .collect()
}

/// The origin (`scheme://host[:port]`, default port omitted) of the approved endpoint of
/// `manifest`, when it declares at least one panel; `None` otherwise or when the endpoint is not
/// an http(s) URL with a host.
pub(crate) fn panel_origin(manifest: &Manifest) -> Option<String> {
    let service = manifest.service.as_ref()?;
    if service.panels.is_empty() {
        return None;
    }
    let url = Url::parse(&service.endpoint).ok()?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return None;
    }
    Some(url.origin().ascii_serialization())
}

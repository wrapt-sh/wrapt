//! User-agent parsing with `ua-parser` over the vendored uap-core `regexes.yaml`
//! (`data/uap-core`, Apache-2.0), behind a 100,000-entry cache (plan DT3 D8).

use std::sync::Arc;

use moka::sync::Cache;
use ua_parser::{Extractor, Regexes};

const REGEXES: &str = include_str!("../../data/uap-core/regexes.yaml");
/// User agents longer than this are cut before parsing (and before they become a cache key).
const MAX_UA_CHARS: usize = 512;
/// The cache's capacity.
pub const CACHE_ENTRIES: u64 = 100_000;

/// A user agent's browser, operating system and device class.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UaInfo {
    /// Browser family (`Chrome`, `Mobile Safari`).
    pub browser: String,
    /// Browser version, up to three parts.
    pub browser_version: String,
    /// Operating system family.
    pub os: String,
    /// `desktop`, `mobile`, `tablet`, `tv` or empty when the user agent is empty.
    pub device_type: String,
}

/// The parser and its cache.
pub struct UaParser {
    extractor: Extractor<'static>,
    cache: Cache<String, Arc<UaInfo>>,
}

/// The vendored data did not compile (a build problem, never a runtime input).
#[derive(Debug, thiserror::Error)]
#[error("the vendored uap-core regexes are invalid: {0}")]
pub struct UaDataError(String);

fn join(parts: [Option<&str>; 3]) -> String {
    parts
        .into_iter()
        .map_while(|p| p.filter(|p| !p.is_empty()))
        .collect::<Vec<_>>()
        .join(".")
}

fn device_type(ua: &str) -> &'static str {
    if ua.is_empty() {
        return "";
    }
    let has = |needle: &str| ua.contains(needle);
    if has("iPad") || has("Tablet") || has("Kindle") || (has("Android") && !has("Mobile")) {
        "tablet"
    } else if has("SmartTV") || has("Smart-TV") || has("AppleTV") || has("Roku") || has("Tizen") {
        "tv"
    } else if has("Mobile") || has("iPhone") || has("iPod") || has("Android") {
        "mobile"
    } else {
        "desktop"
    }
}

impl UaParser {
    /// Compiles the vendored data.
    ///
    /// # Errors
    /// [`UaDataError`] if the embedded file does not parse.
    pub fn new() -> Result<Self, UaDataError> {
        let regexes: Regexes<'static> =
            serde_norway::from_str(REGEXES).map_err(|e| UaDataError(e.to_string()))?;
        let extractor = Extractor::try_from(regexes).map_err(|e| UaDataError(e.to_string()))?;
        Ok(Self {
            extractor,
            cache: Cache::new(CACHE_ENTRIES),
        })
    }

    /// Parses `ua` (cached).
    #[must_use]
    pub fn parse(&self, ua: &str) -> Arc<UaInfo> {
        let ua: String = ua.chars().take(MAX_UA_CHARS).collect();
        if let Some(hit) = self.cache.get(&ua) {
            return hit;
        }
        let (browser, os, _device) = self.extractor.extract(&ua);
        let clean = |family: &str| {
            if family == "Other" {
                String::new()
            } else {
                family.to_owned()
            }
        };
        let info = Arc::new(UaInfo {
            browser: browser
                .as_ref()
                .map(|b| clean(&b.family))
                .unwrap_or_default(),
            browser_version: browser
                .as_ref()
                .map(|b| join([b.major, b.minor, b.patch]))
                .unwrap_or_default(),
            os: os.as_ref().map(|o| clean(&o.os)).unwrap_or_default(),
            device_type: device_type(&ua).to_owned(),
        });
        self.cache.insert(ua, Arc::clone(&info));
        info
    }
}

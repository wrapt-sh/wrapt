//! Enrichment (plan DT3 D8, ADR-0060 step 4): the client address, geo and ASN, the user agent,
//! the bot verdict and the referrer class. The address lives only in request memory (WEB-FR-18).

pub mod bot;
pub mod geo;
pub mod referrer;
pub mod ua;
pub mod url;

use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::Arc;

use self::bot::{Bots, BotsError};
use self::geo::{CountryTable, Geo, GeoInfo};
use self::referrer::Referrers;
use self::ua::{UaDataError, UaInfo, UaParser};
use wrapt_analytics_api::SnapshotConsentPolicy;

use crate::config::{CollectConfig, GeoConfig};
use crate::consent::{Region, resolve_mode, stricter};

/// A failure to build the enricher from the vendored data and the configured files.
#[derive(Debug, thiserror::Error)]
pub enum EnrichError {
    /// The user-agent data.
    #[error(transparent)]
    Ua(#[from] UaDataError),
    /// The bot lists.
    #[error(transparent)]
    Bots(#[from] BotsError),
}

/// What the enricher takes from the configuration.
#[derive(Debug, Clone, Default)]
pub struct EnrichConfig {
    /// See [`CollectConfig::trusted_proxy_hops`].
    pub trusted_proxy_hops: u8,
    /// See [`CollectConfig::trust_country_header`].
    pub trust_country_header: bool,
    /// The geo files.
    pub geo: GeoConfig,
    /// The optional crawler-range file.
    pub crawler_ranges: Option<PathBuf>,
}

impl From<&CollectConfig> for EnrichConfig {
    fn from(c: &CollectConfig) -> Self {
        Self {
            trusted_proxy_hops: c.trusted_proxy_hops,
            trust_country_header: c.trust_country_header,
            geo: c.geo.clone(),
            crawler_ranges: c.bots.crawler_ranges.clone(),
        }
    }
}

/// Where a visitor is.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Location {
    /// ISO country code, upper case; `None` when unknown.
    pub country: Option<String>,
    /// The subdivision code without the country (`CA`), when known.
    pub subdivision: Option<String>,
    /// The `region` column: `US-CA`, else the subdivision's name, else empty.
    pub region: String,
    /// The city.
    pub city: String,
    /// The autonomous system number, `0` when unknown.
    pub asn: u32,
}

impl Location {
    /// The policy key of the subdivision: `US-CA`.
    #[must_use]
    pub fn subdivision_key(&self) -> Option<String> {
        Some(format!(
            "{}-{}",
            self.country.as_deref()?,
            self.subdivision.as_deref()?
        ))
    }
}

/// What a request says about where its visitor is.
#[derive(Debug, Clone, Copy, Default)]
pub struct Whereabouts<'a> {
    /// The visitor's address.
    pub ip: Option<IpAddr>,
    /// A second public address the request names for the visitor ([`crate::way::Visitor::hint`]).
    pub hint: Option<IpAddr>,
    /// The CDN's country header.
    pub country_header: Option<&'a str>,
    /// The CDN's region header.
    pub region_header: Option<&'a str>,
}

/// A valid two-letter country code, upper case. `XX` and `ZZ` say that the country is unknown, as
/// does Cloudflare's `T1` for Tor, which is not two letters.
#[must_use]
pub fn country_code(value: Option<&str>) -> Option<String> {
    // Spaces and tabs only, as in the SDKs (`sdks/conformance`, `modes.json`).
    let v = value?.trim_matches([' ', '\t']);
    (v.len() == 2 && v.bytes().all(|b| b.is_ascii_alphabetic()))
        .then(|| v.to_ascii_uppercase())
        .filter(|code| code != "XX" && code != "ZZ")
}

/// A valid subdivision code from a CDN header, upper case.
#[must_use]
pub fn region_code(value: Option<&str>) -> Option<String> {
    let v = value?.trim();
    (!v.is_empty() && v.len() <= 3 && v.bytes().all(|b| b.is_ascii_alphanumeric()))
        .then(|| v.to_ascii_uppercase())
}

/// The enrichment toolbox.
pub struct Enricher {
    cfg: EnrichConfig,
    geo: Geo,
    ua: UaParser,
    bots: Bots,
    referrers: Referrers,
}

impl Enricher {
    /// Builds the enricher: compiles the vendored data and opens the configured files.
    ///
    /// # Errors
    /// [`EnrichError`] if the vendored data or a configured range file is invalid.
    pub fn new(cfg: EnrichConfig) -> Result<Self, EnrichError> {
        let geo = Geo::open(&cfg.geo);
        let bots = Bots::new(cfg.crawler_ranges.as_deref())?;
        Ok(Self {
            cfg,
            geo,
            ua: UaParser::new()?,
            bots,
            referrers: Referrers::default(),
        })
    }

    /// Replaces the geo readers (tests pass in-memory databases).
    #[must_use]
    pub fn with_geo(mut self, geo: Geo) -> Self {
        self.geo = geo;
        self
    }

    /// Replaces the bot detector.
    #[must_use]
    pub fn with_bots(mut self, bots: Bots) -> Self {
        self.bots = bots;
        self
    }

    /// Whether a table that knows countries is open.
    #[must_use]
    pub fn countries(&self) -> Option<CountryTable> {
        self.geo.countries()
    }

    /// The client address: the socket address, or with `trusted_proxy_hops = n` the entry `n`
    /// places from the right of `X-Forwarded-For` (each trusted proxy appended one). Fewer
    /// entries than hops, or an unparsable entry, fall back to the socket address.
    #[must_use]
    pub fn client_ip(&self, socket: Option<IpAddr>, forwarded_for: Option<&str>) -> Option<IpAddr> {
        let hops = usize::from(self.cfg.trusted_proxy_hops);
        if hops == 0 {
            return socket;
        }
        let from_header = forwarded_for.and_then(|h| {
            let entries: Vec<&str> = h.split(',').map(str::trim).collect();
            let entry = entries.get(entries.len().checked_sub(hops)?)?;
            entry.parse::<IpAddr>().ok()
        });
        from_header.or(socket)
    }

    /// Geo and ASN for `ip`. The CDN's country and region headers replace the database's
    /// country and subdivision only when `trust_country_header` is on and the country header is
    /// valid; city and ASN always come from the databases.
    #[must_use]
    pub fn locate(
        &self,
        ip: Option<IpAddr>,
        country_header: Option<&str>,
        region_header: Option<&str>,
    ) -> Location {
        let geo: GeoInfo = ip.map(|ip| self.geo.lookup(ip)).unwrap_or_default();
        let trusted = if self.cfg.trust_country_header {
            country_code(country_header)
        } else {
            None
        };
        let (country, subdivision, subdivision_name) = match trusted {
            Some(country) => {
                let header_region = region_code(region_header);
                if header_region.is_some() {
                    (Some(country), header_region, None)
                } else if geo.country.as_deref() == Some(country.as_str()) {
                    (Some(country), geo.subdivision_code, geo.subdivision_name)
                } else {
                    (Some(country), None, None)
                }
            }
            None => (geo.country, geo.subdivision_code, geo.subdivision_name),
        };
        let region = match (&country, &subdivision, subdivision_name) {
            (Some(c), Some(s), _) => format!("{c}-{s}"),
            (_, _, Some(name)) => name,
            _ => String::new(),
        };
        Location {
            country,
            subdivision,
            region,
            city: geo.city,
            asn: geo.asn,
        }
    }

    /// Where the visitor is and the consent mode that counts. `hint` is a second address the
    /// request names for the visitor: when the two give different modes, the stricter one counts.
    #[must_use]
    pub fn region(
        &self,
        policy: &SnapshotConsentPolicy,
        from: &Whereabouts<'_>,
    ) -> (Location, Region) {
        let location = self.locate(from.ip, from.country_header, from.region_header);
        let resolve = |l: &Location| {
            resolve_mode(policy, l.country.as_deref(), l.subdivision_key().as_deref())
        };
        let region = resolve(&location);
        let other = from
            .hint
            .map(|ip| resolve(&self.locate(Some(ip), None, None)));
        let region = match other {
            Some(other) if stricter(region.mode, other.mode) != region.mode => other,
            _ => region,
        };
        (location, region)
    }

    /// Parses a user agent (cached).
    #[must_use]
    pub fn user_agent(&self, ua: &str) -> Arc<UaInfo> {
        self.ua.parse(ua)
    }

    /// The bot detector.
    #[must_use]
    pub fn bots(&self) -> &Bots {
        &self.bots
    }

    /// The referrer classifier.
    #[must_use]
    pub fn referrers(&self) -> &Referrers {
        &self.referrers
    }
}

//! City and ASN lookups over MaxMind-format files (plan DT3 D8): a GeoIP2-City-compatible
//! file (DB-IP Lite City or similar) and an ASN file in the IPinfo Lite form
//! (`asn: "AS64500"`, `as_name`) or the GeoLite2-ASN form (`autonomous_system_number`,
//! `autonomous_system_organization`). A missing file leaves the fields empty with a startup
//! warning. The edge never downloads a database.

use std::collections::BTreeMap;
use std::net::IpAddr;

use maxminddb::Reader;
use serde::Deserialize;

use super::country_code;
use crate::config::GeoConfig;

/// A failure to read a database.
#[derive(Debug, thiserror::Error)]
pub enum GeoError {
    /// The bytes are not a valid MaxMind database.
    #[error("not a MaxMind DB: {0}")]
    Invalid(#[from] maxminddb::MaxMindDbError),
}

/// What a lookup knows about an address. Empty where a database is missing or has no entry.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GeoInfo {
    /// ISO 3166-1 country code, upper case.
    pub country: Option<String>,
    /// ISO 3166-2 subdivision code without the country (`CA` for `US-CA`), when the database
    /// has one.
    pub subdivision_code: Option<String>,
    /// The subdivision's English name, when the database has one.
    pub subdivision_name: Option<String>,
    /// The city's English name.
    pub city: String,
    /// The autonomous system number, `0` when unknown.
    pub asn: u32,
    /// The autonomous system's organisation.
    pub as_name: String,
}

#[derive(Default, Deserialize)]
struct Names {
    #[serde(default)]
    names: BTreeMap<String, String>,
}

#[derive(Default, Deserialize)]
struct CountryRecord {
    #[serde(default)]
    iso_code: Option<String>,
}

#[derive(Default, Deserialize)]
struct SubdivisionRecord {
    #[serde(default)]
    iso_code: Option<String>,
    #[serde(default)]
    names: BTreeMap<String, String>,
}

#[derive(Default, Deserialize)]
struct CityRecord {
    #[serde(default)]
    country: Option<CountryRecord>,
    #[serde(default)]
    subdivisions: Vec<SubdivisionRecord>,
    #[serde(default)]
    city: Option<Names>,
}

#[derive(Default, Deserialize)]
struct AsnRecord {
    #[serde(default)]
    asn: Option<String>,
    #[serde(default)]
    as_name: Option<String>,
    #[serde(default)]
    autonomous_system_number: Option<u32>,
    #[serde(default)]
    autonomous_system_organization: Option<String>,
}

/// Whose table gives the countries, as the file itself says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CountryTable {
    /// DB-IP's. Its free tables ask for a link to db-ip.com where their results are shown.
    DbIp,
    /// Another one.
    Other,
}

/// The two optional readers.
#[derive(Default)]
pub struct Geo {
    city: Option<Reader<Vec<u8>>>,
    asn: Option<Reader<Vec<u8>>>,
}

impl Geo {
    /// No databases: every lookup is empty.
    #[must_use]
    pub fn empty() -> Self {
        Self::default()
    }

    /// Opens the files named in `[collect.geo]`. A missing or unreadable file is a warning, not
    /// an error: the fields stay empty.
    #[must_use]
    pub fn open(config: &GeoConfig) -> Self {
        let load = |label: &str, path: &Option<std::path::PathBuf>| {
            let path = path.as_ref()?;
            match std::fs::read(path)
                .map_err(|e| e.to_string())
                .and_then(|bytes| Reader::from_source(bytes).map_err(|e| e.to_string()))
            {
                Ok(reader) => Some(reader),
                Err(error) => {
                    tracing::warn!(db = label, path = %path.display(), %error,
                        "geo database unavailable; its fields stay empty");
                    None
                }
            }
        };
        Self {
            city: load("city", &config.city_db),
            asn: load("asn", &config.asn_db),
        }
    }

    /// The open table that knows countries. A file with countries only will do.
    #[must_use]
    pub fn countries(&self) -> Option<CountryTable> {
        let table = self.city.as_ref()?;
        Some(if table.metadata().database_type.starts_with("DBIP-") {
            CountryTable::DbIp
        } else {
            CountryTable::Other
        })
    }

    /// Builds from database bytes (tests generate them in memory).
    ///
    /// # Errors
    /// [`GeoError`] when a buffer is not a MaxMind database.
    pub fn from_bytes(city: Option<Vec<u8>>, asn: Option<Vec<u8>>) -> Result<Self, GeoError> {
        Ok(Self {
            city: city.map(Reader::from_source).transpose()?,
            asn: asn.map(Reader::from_source).transpose()?,
        })
    }

    /// Looks `ip` up in both databases.
    #[must_use]
    pub fn lookup(&self, ip: IpAddr) -> GeoInfo {
        let mut info = GeoInfo::default();
        if let Some(record) = self
            .city
            .as_ref()
            .and_then(|r| r.lookup(ip).ok())
            .and_then(|r| r.decode::<CityRecord>().ok().flatten())
        {
            info.country = country_code(record.country.and_then(|c| c.iso_code).as_deref());
            if let Some(sub) = record.subdivisions.into_iter().next() {
                info.subdivision_code = sub
                    .iso_code
                    .map(|c| c.to_ascii_uppercase())
                    .filter(|c| !c.is_empty());
                info.subdivision_name = sub.names.get("en").cloned();
            }
            info.city = record
                .city
                .and_then(|c| c.names.get("en").cloned())
                .unwrap_or_default();
        }
        if let Some(record) = self
            .asn
            .as_ref()
            .and_then(|r| r.lookup(ip).ok())
            .and_then(|r| r.decode::<AsnRecord>().ok().flatten())
        {
            info.asn = record
                .autonomous_system_number
                .or_else(|| {
                    record
                        .asn
                        .as_deref()
                        .and_then(|a| a.trim_start_matches(['A', 'S', 'a', 's']).parse().ok())
                })
                .unwrap_or(0);
            info.as_name = record
                .autonomous_system_organization
                .or(record.as_name)
                .unwrap_or_default();
        }
        info
    }
}

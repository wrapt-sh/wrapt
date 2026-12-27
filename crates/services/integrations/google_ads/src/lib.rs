//! The Google Ads connector (CM6b, ADR-0108 as amended).
//!
//! Read-only: the only calls ever sent are `searchStream` (a POST that reads), `listAccessibleCustomers`
//! (GET) and the OAuth token endpoint. One polled stream, [`sync::STREAM`]
//! (`google_ad_report_day`), per connection.
//!
//! * [`config`]: the connection config and the base URL rule.
//! * [`client`]: the read-only HTTP wrapper, the pinned version ([`client::GOOGLE_ADS_VERSION`])
//!   and the error map.
//! * [`oauth`]: the refresh-token exchange and the in-memory access-token cache.
//! * [`money`]: `cost_micros` to minor units, exactly.
//! * [`gaql`]: the query builders and the `utm_campaign` extraction.
//! * [`discovery`]: accessible accounts and the advertiser accounts under managers.
//! * [`connector`]: [`GoogleAdsConnector`] (descriptor, connect, rediscover).
//! * [`sync`]: the stream.

pub mod client;
pub mod config;
pub mod connector;
pub mod discovery;
pub mod gaql;
pub mod money;
pub mod oauth;
pub mod sync;

pub use connector::{GoogleAdsConnector, GoogleAdsSettings};

//! The LinkedIn Ads connector (CM6c, ADR-0108 as amended).
//!
//! Read-only: only `GET` requests go to the Marketing API (the token calls are `POST`s to the
//! OAuth endpoints) and the scopes are `r_ads_reporting` and `r_ads`. One polled stream,
//! [`sync::STREAM`] (`linkedin_ad_report_day`), per connection:
//!
//! * once a day a discovery item per ad account (name, currency, status, token expiry);
//! * then the runs Campaigns asks for through the `AdImportDirectory` (`plan`), each read for its
//!   own account and window only: daily campaign rows (`adAnalytics`, at most 31 days a call),
//!   campaign names, reach in separate calls, and one completion item that is authoritative only
//!   when every call was read to its end and an account read succeeded in the same run.
//!
//! * [`config`]: the connection config, the server settings and the base URL rule.
//! * [`api`]: the client, the pinned version ([`api::LINKEDIN_VERSION`]), the error map and the
//!   Rest.li helpers.
//! * [`money`]: exact decimal spend to minor units.
//! * [`connector`]: [`LinkedinAdsConnector`] (descriptor, connect, rediscover).
//! * [`sync`]: the stream.
//! * [`refresh`]: the refresh grant.

pub mod api;
pub mod config;
pub mod connector;
pub mod money;
pub mod refresh;
pub mod sync;

pub use config::LinkedinSettings;
pub use connector::{LinkedinAdsConnector, PROVIDER_ID};

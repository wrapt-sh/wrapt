//! The Meta Ads connector (CM6a, ADR-0108 as amended).
//!
//! Read-only: only `GET` requests are ever sent and the scope is `ads_read`. One polled stream,
//! [`sync::STREAM`] (`meta_ad_report_day`), per connection:
//!
//! * once a day a discovery item (accounts, currency, timezone, token expiry);
//! * then the runs Campaigns asks for through the `AdImportDirectory` (`plan`), each read for its
//!   own account and window only: daily campaign (and optionally ad-set) rows, `utm_campaign`
//!   values from ad `url_tags`, reach in a separate call, and one completion item that is
//!   authoritative only when every page was read and an account read succeeded in the same run.
//!
//! * [`config`]: the connection config and the base URL rule.
//! * [`graph`]: the Graph client, the pinned version ([`graph::GRAPH_VERSION`]) and the error map.
//! * [`money`]: exact decimal spend to minor units.
//! * [`connector`]: [`MetaAdsConnector`] (descriptor, connect, rediscover).
//! * [`sync`]: the stream.

pub mod config;
pub mod connector;
pub mod graph;
pub mod money;
pub mod sync;

pub use connector::MetaAdsConnector;

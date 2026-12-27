//! Seed packs (OS7c, ADR-0121 D3): a company's starter content as a directory of data files.
//!
//! A pack holds `pack.yaml` and up to five optional files: `analytics/metrics.yaml`,
//! `product/insights.yaml`, `product/dashboards.yaml`, `crm/pipelines.yaml` and `crm/fields.yaml`
//! ([`pack`] parses them). Applying a pack
//! ([`apply`]) creates what is missing through the Analytics, Product and CRM service traits and
//! reports what it created and what existed. Core ships the fictional `demo` pack at
//! `seed-packs/demo/`; a company keeps its own pack in its own repository.

pub mod apply;
pub mod pack;

use std::collections::BTreeMap;

pub use apply::{Enabled, Failure, SectionReport, apply};
pub use pack::{Pack, PackError, parse};

/// The files of the built-in pack `name`, `None` for an unknown name. The `demo` pack's metric
/// catalog is the same text the Analytics development seed embeds.
#[must_use]
pub fn builtin_files(name: &str) -> Option<BTreeMap<String, String>> {
    match name {
        "demo" => Some(BTreeMap::from([
            (
                pack::PACK_FILE.to_owned(),
                include_str!("../../../../../seed-packs/demo/pack.yaml").to_owned(),
            ),
            (
                pack::METRICS_FILE.to_owned(),
                include_str!("../../../../../seed-packs/demo/analytics/metrics.yaml").to_owned(),
            ),
            (
                pack::INSIGHTS_FILE.to_owned(),
                include_str!("../../../../../seed-packs/demo/product/insights.yaml").to_owned(),
            ),
            (
                pack::DASHBOARDS_FILE.to_owned(),
                include_str!("../../../../../seed-packs/demo/product/dashboards.yaml").to_owned(),
            ),
        ])),
        _ => None,
    }
}

/// The names of the built-in packs.
pub const BUILTIN: [&str; 1] = ["demo"];

//! wrapt-app integration tests: the Directory's delegation from the CRM, with the real database
//! roles (DR3, ADR-0126 sections 2 and 4). Needs `WRAPT_TEST_DATABASE_URL`.

// These tests are about plugins: the build without them has none.
#![cfg(feature = "bundled-plugins")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

#[allow(clippy::too_many_lines)]
#[path = "../support/mod.rs"]
mod support;

mod authz_equivalence;
mod caller_replay;
mod company_trash;
mod creation;
mod creation_replay;
mod crm_role;
mod crm_tolerant_reads;
mod crm_tx;
mod drift;
mod entity_sources;
mod extensions;
mod extensions_analytics;
mod extensions_revenue;
mod flip;
mod gate;
mod merge;
mod merge_plugins;
mod merge_record;
mod openers_race;
mod peek;
mod purge_trash;
mod r1_lifecycle;
mod r2_world;
mod resolver;
mod rest_merge;
mod reverse_write;
mod search_copy_wait;
mod search_results_equivalent;
mod search_sources;
mod search_stage_follows_deal;
mod search_unadopted_lead;
mod search_upgrade;
mod source_visibility;
mod sources_crm;
mod sources_meetings;
mod sources_privacy;
mod unmerge;
mod unmerge_campaigns;
mod unmerge_crm;
mod unmerge_meetings;
mod unmerge_revenue;
mod unmerge_tasks;

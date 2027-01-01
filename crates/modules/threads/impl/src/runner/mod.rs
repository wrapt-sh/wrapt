//! Runner profiles (OS4b, ADR-0117 section 5): the registry, the resolution of a thread's
//! profile, the announce of a control plane's provider and the fenced lease that gives each
//! profile one owner.
//!
//! * [`repo`]: the `threads.runner_profile` rows.
//! * [`schema`]: kinds, name rules, the derived `cross_thread` and the identity-determining keys.
//! * [`resolve`]: thread, then project, then instance; the pin is written once, at the first
//!   sandbox insert.
//! * [`lease`]: TTL, takeover, epoch and the stale-epoch check of reports.
//! * [`ended`]: a paired runner after a restart: its machine says the former owner has ended.
//! * [`health`]: lease-derived health and per-runner running counts (OV4a).
//! * [`binding`]: which control-plane account acts for which profile (OV4a).
//! * [`secrets`]: the delivery of `store:NAME` secrets to a control plane.
//! * [`pairing`]: pairing a machine as a runner (OV4b).
//! * [`link`]: Wrapt's side of the link to paired runners, the hub (OV4c).
//! * [`join`]: the join token of a Wrapt-dials server (OV4d2).
//! * [`link_key`]: Wrapt's own key on the link to paired runners (OV4c).
//! * [`choice`]: the runners a person may name and the defaults they see (OV4e).
//! * [`rebind`]: the managed local runner's one move to a key identity (OV3).
//! * [`announce`]: the implicit `default` profile and the backend-identity guard.

pub mod admin;
mod announce;
pub mod binding;
pub mod chart_tgz;
pub(crate) mod choice;
pub mod cloud;
pub(crate) mod ended;
pub(crate) mod guest;
pub(crate) mod health;
pub mod join;
pub(crate) mod join_api;
pub(crate) mod lease;
pub mod lima;
pub mod link;
pub mod link_key;
pub mod local;
pub mod pairing;
pub(crate) mod pairing_api;
pub(crate) mod pairing_confirm;
pub mod rebind;
pub(crate) mod repo;
pub(crate) mod resolve;
pub mod schema;
pub(crate) mod secrets;
pub mod validate;

pub(crate) mod api;

pub use admin::{
    NewProfile, create_profile, list_profiles, patch_profile_config, set_profile_enabled,
    set_project_default,
};
pub use announce::{announce, announce_as, announce_for, profile_view};
pub use lease::{MAX_OPERATION, TTL};
pub use rebind::rebind;
pub use repo::human_members;
pub use schema::DEFAULT_PROFILE;

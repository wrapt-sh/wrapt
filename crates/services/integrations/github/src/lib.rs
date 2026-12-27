//! The GitHub App connector (SV3 D14-D17, ADR-0015).
//!
//! * [`GithubConnector`] implements the SDK of `wrapt-integrations-api` (descriptor and
//!   discovery, the read-only installation token, webhooks, the `github_pull_request`,
//!   `github_branch` and `github_check_suite` streams) and the domain traits
//!   [`GithubRepoAccess`] (per-thread tokens, ADR-0055 G2) and [`GithubApi`] (reading a pull
//!   request, ADR-0035).
//! * The composition root builds it with [`GithubConnector::from_config`], registers
//!   [`GithubConnector::connector`] with the core, then calls [`GithubConnector::bind_host`] with
//!   the core's `Host`. Without a usable key `from_config` answers `None` and GitHub is "not
//!   configured"; [`no_github`] is the matching [`GithubRepoAccess`].
//! * Only the App's JWT is signed here (RS256 via `aws-lc-rs`); no token is stored: installation
//!   tokens are minted per use or by the core's refresher.
//!
//! [`GithubRepoAccess`]: wrapt_integrations_api::domain::GithubRepoAccess
//! [`GithubApi`]: wrapt_integrations_api::domain::GithubApi

pub mod access;
mod checks;
pub mod client;
pub mod config;
pub mod connector;
pub mod jwt;
pub mod model;
mod sync;
pub mod user;
pub mod webhook;

pub use access::{DbMintAudit, MintAudit, MintOutcome, MintRecord, THREAD_PERMISSIONS, no_github};
pub use config::{DEFAULT_API_BASE_URL, DEFAULT_OAUTH_BASE_URL, GithubConfig, GithubUserSettings};
pub use connector::{GithubConnector, READ_PERMISSIONS, descriptor, unconfigured};
pub use user::{GithubUserConnector, unconfigured as user_unconfigured, user_descriptor};

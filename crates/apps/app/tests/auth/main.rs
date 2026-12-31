//! wrapt-app integration tests: auth. Each module is a former test binary.

// Without the plugins some helpers have no caller: their tests are not compiled.
#![cfg_attr(not(feature = "bundled-plugins"), allow(dead_code, unused_imports))]

#[path = "../support/mod.rs"]
mod support;

mod api_auth;
mod api_auth_providers;
mod api_invites;
mod api_local_account;
mod api_local_profile;
mod api_magic_link;
mod api_onboarding;
mod api_onboarding_gate;
mod api_onboarding_policy;
mod api_passkeys;
mod api_password;
mod api_password_reset;
mod api_signup;
#[cfg(feature = "bundled-plugins")]
mod desktop_pat;
mod instance_environment;
mod instance_setup;
mod instance_setup_boot;
mod instance_setup_steps;
mod me_sign_in_methods;

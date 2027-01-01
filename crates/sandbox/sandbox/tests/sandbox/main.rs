//! wrapt-sandbox integration tests: sandbox. Each module is a former test binary.

#[allow(clippy::print_stderr)]
#[path = "../control/fake_core.rs"]
mod fake_core;
#[path = "../control/fake_kube_api.rs"]
mod fake_kube_api;
#[allow(clippy::expect_used, clippy::print_stderr, clippy::unwrap_used)]
#[path = "../control/fixtures.rs"]
mod fixtures;
#[path = "../control/provider.rs"]
mod provider;
#[allow(
    clippy::expect_used,
    clippy::print_stderr,
    clippy::unwrap_used,
    reason = "G6 explicitly reports bounded CLI observations"
)]
#[path = "../vm/mod.rs"]
mod vm;

mod cli;
mod contract_fake;
mod contract_host;
mod contract_k8s;
mod contract_local;
mod control_bridge;
mod control_cli;
mod control_core_client;
mod control_dial_out;
mod control_dial_out_tls;
mod control_dial_out_worker;
mod control_orphan_volumes;
mod control_parent;
mod control_planner;
mod control_relay;
mod control_runners;
mod control_runtime;
mod control_worker;
mod fencing;
mod guest_link;
mod home_checks;
mod home_helper;
mod home_rig;
mod host_doctor;
mod host_doctor_bin;
mod host_policy;
mod host_process;
mod host_provider;
mod host_volume;
mod host_worktree;
mod k8s_role;
mod lima_setup_output;
mod local_spec;
mod runner_agent;
mod runner_agent_home;
mod runner_agent_k8s;
mod runner_calls;
mod runner_check;
mod runner_doctor_bin;
mod runner_secrets;
mod vm_agents;
mod vm_containment;
mod vm_contract;
mod vm_control;
mod vm_image;

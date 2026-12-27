//! OV4g2 T4: the shared capability checks of plan D3, one reason at a time.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::home_rig::{NOW, Rig};
use wrapt_runner_link::agent::{HomeCapability, HomeReason};
use wrapt_sandbox::{
    home::{home_capability, journal},
    runner_agent::RunnerKind,
};

fn reason(rig: &Rig, kind: RunnerKind) -> Option<HomeReason> {
    // Regenerate the fakes through a helper run that has nothing to do.
    rig.run();
    match home_capability(&rig.env, kind, &rig.fingerprint) {
        HomeCapability::Available { .. } => None,
        HomeCapability::Unavailable { reason } => Some(reason),
    }
}

#[test]
fn home_checks_available_on_a_clean_ubuntu_docker_machine() {
    let rig = Rig::new();
    rig.run();
    assert_eq!(
        home_capability(&rig.env, RunnerKind::Docker, &rig.fingerprint),
        HomeCapability::Available {
            fingerprint: rig.fingerprint.clone(),
            os: "ubuntu-24.04".into(),
            kind: "docker".into(),
        }
    );
}

#[test]
fn home_checks_kind_is_only_docker() {
    let rig = Rig::new();
    assert_eq!(reason(&rig, RunnerKind::Lima), Some(HomeReason::Kind));
    assert_eq!(reason(&rig, RunnerKind::K8s), Some(HomeReason::Kind));
}

#[test]
fn home_checks_not_offered_without_home_conf() {
    let rig = Rig::new();
    std::fs::remove_file(&rig.env.home_conf).unwrap();
    assert_eq!(
        reason(&rig, RunnerKind::Docker),
        Some(HomeReason::NotOffered)
    );
}

#[test]
fn home_checks_not_linux_unless_ubuntu_2404() {
    let rig = Rig::new();
    std::fs::write(&rig.env.os_release, "ID=ubuntu\nVERSION_ID=\"22.04\"\n").unwrap();
    assert_eq!(reason(&rig, RunnerKind::Docker), Some(HomeReason::NotLinux));
    std::fs::write(&rig.env.os_release, "ID=debian\nVERSION_ID=\"24.04\"\n").unwrap();
    assert_eq!(reason(&rig, RunnerKind::Docker), Some(HomeReason::NotLinux));
    std::fs::remove_file(&rig.env.os_release).unwrap();
    assert_eq!(reason(&rig, RunnerKind::Docker), Some(HomeReason::NotLinux));
}

#[test]
fn home_checks_no_helper_when_a_unit_is_missing() {
    let rig = Rig::new();
    std::fs::remove_file(&rig.env.unit_service).unwrap();
    assert_eq!(reason(&rig, RunnerKind::Docker), Some(HomeReason::NoHelper));
    let rig = Rig::new();
    std::fs::remove_file(&rig.env.unit_path).unwrap();
    assert_eq!(reason(&rig, RunnerKind::Docker), Some(HomeReason::NoHelper));
}

#[test]
fn home_checks_image_store_needs_containerd_and_never_switches_it() {
    let mut rig = Rig::new();
    rig.docker_rules.push((
        "info -f {{.DriverStatus}}".into(),
        "echo '[[Backing Filesystem extfs]]'".into(),
    ));
    assert_eq!(
        reason(&rig, RunnerKind::Docker),
        Some(HomeReason::ImageStore)
    );
    // Only reads: no call changes Docker's settings.
    assert!(rig.steps().is_empty());
}

#[test]
fn home_checks_compose_must_be_2_35_or_newer() {
    for (answer, expected) in [
        ("echo 2.34.9", Some(HomeReason::ComposeMissing)),
        ("echo 1.29.2", Some(HomeReason::ComposeMissing)),
        ("echo oops", Some(HomeReason::ComposeMissing)),
        ("exit 1", Some(HomeReason::ComposeMissing)),
        ("echo 2.35.0", None),
        ("echo v2.40.1", None),
        ("echo 3.0.0", None),
    ] {
        let mut rig = Rig::new();
        rig.docker_rules
            .push(("compose version --short".into(), answer.into()));
        assert_eq!(reason(&rig, RunnerKind::Docker), expected, "{answer}");
    }
}

#[test]
fn home_checks_ports_busy_only_for_listening_sockets_on_the_four_ports() {
    for port in [80, 443, 8080, 8090] {
        let rig = Rig::new();
        rig.set_listening(port);
        assert_eq!(
            reason(&rig, RunnerKind::Docker),
            Some(HomeReason::PortsBusy)
        );
    }
    // A listener on another port, and an established connection on 443, are fine.
    let rig = Rig::new();
    rig.set_listening(22);
    let line = "   1: 0100007F:01BB 0100007F:9999 01 00000000:00000000 00:00000000 00000000     0        0 2\n";
    let mut text = std::fs::read_to_string(&rig.env.proc_tcp[0]).unwrap();
    text.push_str(line);
    std::fs::write(&rig.env.proc_tcp[0], text).unwrap();
    assert_eq!(reason(&rig, RunnerKind::Docker), None);
    // tcp6 counts too.
    let rig = Rig::new();
    std::fs::write(
        &rig.env.proc_tcp[1],
        "  sl\n   0: 00000000000000000000000000000000:01BB 00000000000000000000000000000000:0000 0A 0:0 0:0 0 0 0 1\n",
    )
    .unwrap();
    assert_eq!(
        reason(&rig, RunnerKind::Docker),
        Some(HomeReason::PortsBusy)
    );
}

#[test]
fn home_checks_already_installed_for_unowned_resources_or_stack_home() {
    let mut rig = Rig::new();
    rig.docker_rules.push((
        "ps -a -q --filter label=com.docker.compose.project=wrapt-home".into(),
        "echo c1".into(),
    ));
    assert_eq!(
        reason(&rig, RunnerKind::Docker),
        Some(HomeReason::AlreadyInstalled)
    );
    let mut rig = Rig::new();
    rig.docker_rules.push((
        "volume ls -q --filter label=com.docker.compose.project=wrapt-home".into(),
        "echo wrapt-home_pgdata".into(),
    ));
    assert_eq!(
        reason(&rig, RunnerKind::Docker),
        Some(HomeReason::AlreadyInstalled)
    );
    let rig = Rig::new();
    std::fs::create_dir_all(rig.env.home.join("server")).unwrap();
    assert_eq!(
        reason(&rig, RunnerKind::Docker),
        Some(HomeReason::AlreadyInstalled)
    );
}

#[test]
fn home_checks_a_stack_a_journal_entry_owns_is_not_already_installed() {
    let mut rig = Rig::new();
    rig.docker_rules.push((
        "ps -a -q --filter label=com.docker.compose.project=wrapt-home".into(),
        "echo c1".into(),
    ));
    let grant = rig.grant_install();
    rig.seed(&grant, |r| r.stack_started = true);
    assert!(journal::owns_stack(rig.home()));
    assert_eq!(reason(&rig, RunnerKind::Docker), None);
    let _ = NOW;
}

#[test]
fn home_checks_a_self_hosted_workplace_stack_is_invisible() {
    // The default rig answers a stopped, populated `workplace` stack to its own label queries.
    let rig = Rig::new();
    assert_eq!(reason(&rig, RunnerKind::Docker), None);
    rig.assert_never_names_workplace();
}

// ---- OV4g4: a stack Wrapt left counts as replaceable ----

fn capability(rig: &Rig) -> Option<HomeReason> {
    // The fakes only; no helper run (a non-terminal entry would be driven by it).
    rig.install_cli();
    match home_capability(&rig.env, RunnerKind::Docker, &rig.fingerprint) {
        HomeCapability::Available { .. } => None,
        HomeCapability::Unavailable { reason } => Some(reason),
    }
}

#[test]
fn home_checks_a_stack_wrapt_left_is_available_while_it_holds_the_ports() {
    let mut rig = Rig::new();
    let g = rig.left_stack(false);
    assert_eq!(capability(&rig), None);
    // Nothing was taken down by asking.
    assert!(rig.steps().is_empty());
    assert!(rig.record(&g.grant).unwrap().stack_started);
}

#[test]
fn home_checks_without_the_mark_the_stack_keeps_the_ports_busy() {
    let mut rig = Rig::new();
    let g = rig.left_stack(false);
    rig.seed_agent_entry(&g, None);
    assert_eq!(capability(&rig), Some(HomeReason::PortsBusy));
}

#[test]
fn home_checks_a_foreign_or_a_second_marker_or_a_second_owner_keeps_it_busy() {
    let mut rig = Rig::new();
    let g = rig.left_stack(false);
    let stack = rig.home().join("server");
    std::fs::write(
        stack.join("install-0194a6c0-0000-7000-8000-00000000ee01"),
        "x",
    )
    .unwrap();
    assert_eq!(capability(&rig), Some(HomeReason::PortsBusy));
    std::fs::remove_file(stack.join("install-0194a6c0-0000-7000-8000-00000000ee01")).unwrap();
    assert_eq!(capability(&rig), None);
    let other = rig.grant_install();
    rig.seed(&other, |r| {
        r.state = wrapt_runner_link::agent::InstallState::Ready;
        r.stack_started = true;
    });
    assert_eq!(capability(&rig), Some(HomeReason::PortsBusy));
    let _ = g;
}

#[test]
fn home_checks_a_stack_claimed_by_a_live_install_is_busy_and_by_an_ended_one_available() {
    use wrapt_runner_link::agent::InstallState;
    let mut rig = Rig::new();
    let g = rig.left_stack(false);
    let n = rig.grant_install();
    let mut record = journal::InstallRecord::accepted(&n, NOW);
    record.state = InstallState::Pulling;
    journal::write_record(rig.home(), &record).unwrap();
    let mut claimed = rig.record(&g.grant).unwrap();
    claimed.replaced_by = Some(n.grant.clone());
    journal::write_record(rig.home(), &claimed).unwrap();
    assert_eq!(capability(&rig), Some(HomeReason::PortsBusy));
    // The claimant failed: the claim no longer holds the stack, whatever is left of its marker.
    record.state = InstallState::Failed;
    journal::write_record(rig.home(), &record).unwrap();
    assert_eq!(capability(&rig), None);
    std::fs::remove_dir_all(rig.home().join("server")).unwrap();
    assert_eq!(capability(&rig), None);
}

#[test]
fn home_checks_a_replaced_record_no_longer_makes_the_stack_replaceable() {
    // After the replacement G owns nothing: a stray container is "already installed" again.
    let mut rig = Rig::new();
    let g = rig.left_stack(false);
    let mut done = rig.record(&g.grant).unwrap();
    done.stack_started = false;
    done.removed = true;
    journal::write_record(rig.home(), &done).unwrap();
    assert_eq!(capability(&rig), Some(HomeReason::PortsBusy));
}

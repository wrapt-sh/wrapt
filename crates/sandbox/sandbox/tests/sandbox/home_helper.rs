//! OV4g2 T4: the root helper `wrapt-sandbox home helper` against fake programs on a fake root:
//! D4's exact argv lists, the tampered requests, every refusal and failing step, the removal and
//! the crash points of D4a on the helper's side.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::type_complexity)]

use std::os::unix::fs::PermissionsExt;

use crate::home_rig::{
    CONTAINER, HASH, NEEDS_STACK_FILES, NOW, Rig, TAG, WRITE_STACK_FILES, server_image, web_image,
};
use wrapt_runner_link::{
    LinkKey,
    agent::{GrantOp, HomeGrant, HomeReason, InstallState, SignedGrant, sign_grant},
};
use wrapt_sandbox::home::journal;

const FIXTURE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/home-server-up.argv"
);

fn call(program: &str, rest: &[&str]) -> Vec<String> {
    let mut c = vec![program.to_owned()];
    c.extend(rest.iter().map(|s| (*s).to_owned()));
    c
}

/// The fixture's `server up` argv, with the setup-token path of the rig.
fn fixture_argv(rig: &Rig) -> Vec<String> {
    std::fs::read_to_string(FIXTURE)
        .unwrap()
        .lines()
        .map(|l| {
            if l == "/etc/wrapt/setup-token.sha256" {
                rig.env.setup_token_file.to_string_lossy().into_owned()
            } else {
                l.to_owned()
            }
        })
        .collect()
}

fn failed_with(rig: &Rig, grant: &str, reason: HomeReason) {
    let record = rig.record(grant).expect("an entry");
    assert_eq!(record.state, InstallState::Failed, "{record:?}");
    assert_eq!(record.reason, Some(reason), "{record:?}");
    assert!(record.message.as_deref().is_some_and(|m| !m.is_empty()));
    assert!(!record.is_terminal() || record.state == InstallState::Failed);
}

fn down() -> Vec<String> {
    call(
        "wrapt",
        &[
            "server",
            "down",
            "--project",
            "wrapt-home",
            "--delete-data",
            "--yes",
        ],
    )
}

fn happy_steps(rig: &Rig) -> Vec<Vec<String>> {
    let tmp = rig
        .home()
        .join("bin/wrapt.tmp")
        .to_string_lossy()
        .into_owned();
    vec![
        call("docker", &["pull", &server_image()]),
        call("docker", &["pull", &web_image()]),
        call(
            "docker",
            &[
                "tag",
                &server_image(),
                &format!("ghcr.io/example/wrapt:{TAG}"),
            ],
        ),
        call(
            "docker",
            &[
                "tag",
                &web_image(),
                &format!("ghcr.io/example/wrapt-web:{TAG}"),
            ],
        ),
        call("docker", &["create", &server_image()]),
        call(
            "docker",
            &["cp", &format!("{CONTAINER}:/usr/local/bin/wrapt"), &tmp],
        ),
        call("docker", &["rm", CONTAINER]),
        {
            let mut c = vec!["wrapt".to_owned()];
            c.extend(fixture_argv(rig));
            c
        },
        call("ufw", &["allow", "443/tcp", "comment", "wrapt-server"]),
    ]
}

// ---- the happy path ----

#[test]
fn home_helper_happy_path_runs_exactly_the_argv_of_d4() {
    let rig = Rig::new();
    let grant = rig.grant_install();
    let request = rig.put_request(&grant);
    rig.run();

    assert_eq!(rig.steps(), happy_steps(&rig));
    let record = rig.record(&grant.grant).unwrap();
    assert_eq!(record.state, InstallState::Ready);
    assert!(record.stack_started && record.ufw_added);
    assert!(!request.exists(), "the request is consumed");
    rig.assert_never_names_workplace();
    rig.assert_protected_unchanged();
    rig.assert_no_hash_leak();

    // The extracted program, the hash file and the marker.
    let bin = rig.home().join("bin/wrapt");
    assert_eq!(
        std::fs::metadata(&bin).unwrap().permissions().mode() & 0o777,
        0o755
    );
    let hash_file = &rig.env.setup_token_file;
    assert_eq!(std::fs::read_to_string(hash_file).unwrap().trim(), HASH);
    assert_eq!(
        std::fs::metadata(hash_file).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(
        rig.home()
            .join("server")
            .join(format!("install-{}", grant.grant))
            .exists()
    );
    // The private grant is 0600, the public entry 0644 (and holds no hash: checked above).
    let private = journal::private_path(rig.home(), &grant.grant).unwrap();
    assert_eq!(
        std::fs::metadata(private).unwrap().permissions().mode() & 0o777,
        0o600
    );
}

#[test]
fn home_helper_the_wrapt_program_gets_exactly_the_three_variables() {
    let rig = Rig::new();
    rig.put_request(&rig.grant_install());
    rig.run();
    let log = std::fs::read_to_string(rig.env_log()).unwrap();
    let block = log
        .split("--- ")
        .find(|b| b.starts_with("wrapt\n"))
        .unwrap();
    let vars: Vec<&str> = block
        .lines()
        .skip(1)
        .filter(|l| !l.starts_with("PWD=") && !l.starts_with("SHLVL=") && !l.starts_with("_="))
        .collect();
    let mut sorted = vars.clone();
    sorted.sort_unstable();
    let home_server = format!("WRAPT_SERVER_HOME={}", rig.home().join("server").display());
    assert_eq!(
        sorted,
        vec![
            "PATH=/usr/sbin:/usr/bin:/sbin:/bin",
            "WRAPT_IMAGE=ghcr.io/example/wrapt",
            home_server.as_str(),
            "WRAPT_WEB_IMAGE=ghcr.io/example/wrapt-web",
        ]
    );
    // Every other program runs with the fixed PATH alone.
    for block in log
        .split("--- ")
        .filter(|b| b.starts_with("docker\n") || b.starts_with("ufw\n"))
    {
        let vars: Vec<&str> = block
            .lines()
            .skip(1)
            .filter(|l| !l.starts_with("PWD=") && !l.starts_with("SHLVL=") && !l.starts_with("_="))
            .collect();
        assert_eq!(vars, vec!["PATH=/usr/sbin:/usr/bin:/sbin:/bin"]);
    }
}

#[test]
fn home_helper_without_files_domain_or_home_network_omits_those_flags() {
    let rig = Rig::new();
    let mut grant = rig.grant_install();
    grant.files_domain = None;
    grant.home_network = Some(false);
    rig.put_request(&grant);
    rig.run();
    let up = rig
        .steps()
        .into_iter()
        .find(|c| c[0] == "wrapt")
        .expect("server up ran");
    let mut expected = fixture_argv(&rig);
    let at = expected.iter().position(|a| a == "--files-domain").unwrap();
    expected.drain(at..=at + 1);
    expected.retain(|a| a != "--home-network");
    assert_eq!(up[1..].to_vec(), expected);
}

#[test]
fn home_helper_ufw_inactive_makes_no_ufw_change() {
    let mut rig = Rig::new();
    rig.ufw_rules
        .push(("status".into(), "echo 'Status: inactive'".into()));
    let grant = rig.grant_install();
    rig.put_request(&grant);
    rig.run();
    assert!(rig.steps().iter().all(|c| c[0] != "ufw"));
    let record = rig.record(&grant.grant).unwrap();
    assert_eq!(record.state, InstallState::Ready);
    assert!(!record.ufw_added);
}

#[test]
fn home_helper_a_second_run_does_nothing() {
    let rig = Rig::new();
    rig.put_request(&rig.grant_install());
    rig.run();
    let before = rig.calls().len();
    rig.run();
    assert_eq!(rig.calls().len(), before);
}

// ---- tampered requests ----

fn assert_ignored(rig: &Rig, request: &std::path::Path) {
    rig.run();
    assert!(rig.calls().is_empty(), "a program ran: {:?}", rig.calls());
    assert!(rig.records().is_empty(), "an entry was left");
    assert!(
        !request.exists() && request.symlink_metadata().is_err(),
        "the request stays"
    );
    rig.assert_protected_unchanged();
}

#[test]
fn home_helper_tampered_requests_run_nothing_and_leave_no_entry() {
    // Each case builds a request, runs the helper and checks nothing happened.
    let cases: Vec<(&str, Box<dyn Fn(&Rig) -> std::path::PathBuf>)> = vec![
        (
            "bad signature",
            Box::new(|rig| {
                let grant = rig.grant_install();
                let SignedGrant { grant: text, .. } = rig.sign(&grant);
                let other = sign_grant(&LinkKey::generate(), &grant);
                rig.put_signed(
                    &grant.grant,
                    &SignedGrant {
                        grant: text,
                        signature: other.signature,
                    },
                )
            }),
        ),
        (
            "wrong fingerprint",
            Box::new(|rig| {
                let mut grant = rig.grant_install();
                grant.fingerprint = "SHA256:elsewhere".into();
                rig.put_request(&grant)
            }),
        ),
        (
            "wrong pairing",
            Box::new(|rig| {
                let mut grant = rig.grant_install();
                grant.pairing = "pairing-2".into();
                rig.put_request(&grant)
            }),
        ),
        (
            "expired",
            Box::new(|rig| {
                let mut grant = rig.grant_install();
                grant.issued_at = NOW - 5000;
                grant.expires_at = NOW - 4400;
                rig.put_request(&grant)
            }),
        ),
        (
            "an image of another repository",
            Box::new(|rig| {
                let mut grant = rig.grant_install();
                grant.server_image = Some(format!("evil.example/wrapt@sha256:{}", "a".repeat(64)));
                rig.put_request(&grant)
            }),
        ),
        (
            "a domain that smuggles a flag",
            Box::new(|rig| {
                let mut grant = rig.grant_install();
                grant.domain = Some("-x;rm".into());
                rig.put_request(&grant)
            }),
        ),
        (
            "already spent",
            Box::new(|rig| {
                let grant = rig.grant_install();
                rig.seed(&grant, |r| {
                    r.state = InstallState::Ready;
                });
                rig.put_request(&grant)
            }),
        ),
        (
            "over 16 KiB",
            Box::new(|rig| {
                let path = rig.spool().join("big.json");
                std::fs::write(&path, vec![b' '; 20 * 1024]).unwrap();
                path
            }),
        ),
        (
            "invalid JSON",
            Box::new(|rig| {
                let path = rig.spool().join("junk.json");
                std::fs::write(&path, b"{not json").unwrap();
                path
            }),
        ),
    ];
    for (name, make) in cases {
        let rig = Rig::new();
        let request = make(&rig);
        // The spent case seeds a record: it is the only one allowed to exist.
        let seeded = rig.records().len();
        rig.run();
        assert!(
            rig.calls().is_empty(),
            "{name}: a program ran: {:?}",
            rig.calls()
        );
        assert_eq!(rig.records().len(), seeded, "{name}: an entry was added");
        assert!(
            request.symlink_metadata().is_err(),
            "{name}: the request stays"
        );
        rig.assert_protected_unchanged();
    }
}

#[test]
fn home_helper_a_symlinked_request_is_not_followed_and_is_removed() {
    let rig = Rig::new();
    let grant = rig.grant_install();
    let outside = rig.root().join("outside.json");
    let real = rig.put_request(&grant);
    std::fs::rename(&real, &outside).unwrap();
    let link = rig.spool().join(format!("{}.json", grant.grant));
    std::os::unix::fs::symlink(&outside, &link).unwrap();
    assert_ignored(&rig, &link);
    assert!(outside.exists(), "the link's target is left alone");
}

#[test]
fn home_helper_a_symlinked_spool_directory_is_never_read() {
    let rig = Rig::new();
    let grant = rig.grant_install();
    let real = rig.put_request(&grant);
    let moved = rig.root().join("elsewhere");
    std::fs::rename(rig.spool(), &moved).unwrap();
    std::os::unix::fs::symlink(&moved, rig.spool()).unwrap();
    rig.run();
    assert!(rig.calls().is_empty());
    assert!(rig.records().is_empty());
    assert!(
        moved.join(real.file_name().unwrap()).exists(),
        "nothing was deleted through the link"
    );
}

#[test]
fn home_helper_an_unpaired_machine_refuses_every_request() {
    let rig = Rig::new();
    std::fs::remove_file(rig.env.state.join("core-token")).unwrap();
    let request = rig.put_request(&rig.grant_install());
    rig.run();
    assert!(rig.calls().is_empty());
    assert!(rig.records().is_empty());
    assert!(!request.exists());
}

#[test]
fn home_helper_a_machine_without_home_conf_runs_nothing() {
    let rig = Rig::new();
    std::fs::remove_file(&rig.env.home_conf).unwrap();
    let request = rig.put_request(&rig.grant_install());
    rig.run();
    assert!(rig.calls().is_empty());
    assert!(rig.records().is_empty());
    assert!(!request.exists());
}

// ---- verified, then refused by a check ----

fn refused_by_check(rig: &Rig, reason: HomeReason) {
    let grant = rig.grant_install();
    rig.put_request(&grant);
    rig.run();
    failed_with(rig, &grant.grant, reason);
    assert!(
        rig.steps().is_empty(),
        "a check failure changes nothing: {:?}",
        rig.steps()
    );
    rig.assert_never_names_workplace();
    rig.assert_protected_unchanged();
    rig.assert_no_hash_leak();
    assert!(!rig.env.setup_token_file.exists());
}

#[test]
fn home_helper_each_check_failure_ends_failed_with_its_code() {
    let rig = Rig::new();
    std::fs::write(&rig.env.os_release, "ID=debian\nVERSION_ID=\"12\"\n").unwrap();
    refused_by_check(&rig, HomeReason::NotLinux);

    let rig = Rig::new();
    std::fs::remove_file(&rig.env.unit_service).unwrap();
    refused_by_check(&rig, HomeReason::NoHelper);

    let mut rig = Rig::new();
    rig.docker_rules
        .push(("info -f {{.DriverStatus}}".into(), "echo '[[x y]]'".into()));
    refused_by_check(&rig, HomeReason::ImageStore);

    let mut rig = Rig::new();
    rig.docker_rules
        .push(("compose version --short".into(), "echo 2.1.0".into()));
    refused_by_check(&rig, HomeReason::ComposeMissing);

    let rig = Rig::new();
    rig.set_listening(8080);
    refused_by_check(&rig, HomeReason::PortsBusy);

    let mut rig = Rig::new();
    rig.docker_rules.push((
        "ps -a -q --filter label=com.docker.compose.project=wrapt-home".into(),
        "echo leftover".into(),
    ));
    refused_by_check(&rig, HomeReason::AlreadyInstalled);
    let _ = &mut rig;
}

#[test]
fn home_helper_leftover_unowned_volumes_or_stack_home_are_refused() {
    let mut rig = Rig::new();
    rig.docker_rules.push((
        "volume ls -q --filter label=com.docker.compose.project=wrapt-home".into(),
        "echo wrapt-home_pgdata".into(),
    ));
    refused_by_check(&rig, HomeReason::AlreadyInstalled);

    let rig = Rig::new();
    std::fs::create_dir_all(rig.home().join("server")).unwrap();
    refused_by_check(&rig, HomeReason::AlreadyInstalled);
    // The leftover directory is not ours to remove.
    assert!(rig.home().join("server").exists());
}

#[test]
fn home_helper_a_second_install_beside_an_owned_stack_is_refused() {
    let rig = Rig::new();
    let first = rig.grant_install();
    rig.seed(&first, |r| {
        r.state = InstallState::Ready;
        r.stack_started = true;
    });
    let second = rig.grant_install();
    rig.put_request(&second);
    rig.run();
    failed_with(&rig, &second.grant, HomeReason::AlreadyInstalled);
    assert!(rig.steps().is_empty());
    assert!(rig.record(&first.grant).unwrap().stack_started);
}

// ---- failing steps ----

fn failing_step(
    rule: impl FnOnce(&mut Rig),
    reason: HomeReason,
    after_up: bool,
    expect_ufw_delete: bool,
) {
    let mut rig = Rig::new();
    rule(&mut rig);
    let grant = rig.grant_install();
    rig.put_request(&grant);
    rig.run();
    failed_with(&rig, &grant.grant, reason);
    let steps = rig.steps();
    let ran_down = steps.contains(&down());
    assert_eq!(
        ran_down, after_up,
        "server down only after the server-up step: {steps:?}"
    );
    if after_up {
        // `down` comes after `up`, and nothing else follows it but the firewall cleanup.
        let up = steps
            .iter()
            .position(|c| c[0] == "wrapt" && c[1] == "server" && c[2] == "up")
            .unwrap();
        let at = steps.iter().position(|c| c == &down()).unwrap();
        assert!(at > up);
        assert!(
            !rig.record(&grant.grant).unwrap().stack_started,
            "the stack is released"
        );
        assert!(
            !rig.home().join("server").exists(),
            "the stack home of this install is gone"
        );
    }
    assert_eq!(
        steps.contains(&call("ufw", &["delete", "allow", "443/tcp"])),
        expect_ufw_delete
    );
    rig.assert_never_names_workplace();
    rig.assert_protected_unchanged();
    rig.assert_no_hash_leak();
}

#[test]
fn home_helper_each_failing_step_ends_failed_and_cleans_up_after_server_up_only() {
    failing_step(
        |r| {
            r.docker_rules
                .push(("pull ghcr.io/example/wrapt-web".into(), "exit 1".into()));
        },
        HomeReason::PullFailed,
        false,
        false,
    );
    failing_step(
        |r| {
            r.docker_rules
                .push(("tag ghcr.io/example/wrapt-web@".into(), "exit 1".into()));
        },
        HomeReason::PullFailed,
        false,
        false,
    );
    failing_step(
        |r| {
            r.docker_rules.push(("create ".into(), "exit 1".into()));
        },
        HomeReason::PullFailed,
        false,
        false,
    );
    failing_step(
        |r| {
            r.wrapt_rules
                .push(("server up".into(), format!("{WRITE_STACK_FILES}; exit 1")));
        },
        HomeReason::StartFailed,
        true,
        false,
    );
    failing_step(
        |r| {
            r.ufw_rules.push(("allow ".into(), "exit 1".into()));
        },
        HomeReason::PortFailed,
        true,
        true,
    );
    failing_step(
        |r| r.health.store(503, std::sync::atomic::Ordering::Relaxed),
        HomeReason::NotReady,
        true,
        true,
    );
}

#[test]
fn home_helper_image_without_cli_when_docker_cp_fails() {
    let mut rig = Rig::new();
    rig.docker_rules.push(("cp ".into(), "exit 1".into()));
    let grant = rig.grant_install();
    rig.put_request(&grant);
    rig.run();
    failed_with(&rig, &grant.grant, HomeReason::ImageWithoutCli);
    let steps = rig.steps();
    // The helper container is removed, nothing was started and no program was left behind.
    assert!(steps.contains(&call("docker", &["rm", CONTAINER])));
    assert!(steps.iter().all(|c| c[0] != "wrapt"));
    assert!(!rig.home().join("bin/wrapt").exists());
    assert!(!rig.env.setup_token_file.exists());
    rig.assert_protected_unchanged();
}

// ---- removal ----

fn installed(rig: &Rig) -> String {
    let grant = rig.grant_install();
    rig.put_request(&grant);
    rig.run();
    assert_eq!(rig.record(&grant.grant).unwrap().state, InstallState::Ready);
    grant.grant
}

#[test]
fn home_helper_remove_with_its_own_marker_takes_the_stack_down_and_the_firewall_rule() {
    let rig = Rig::new();
    let install = installed(&rig);
    let before = rig.calls().len();
    let removal = rig.grant_remove(&install);
    rig.put_request(&removal);
    rig.run();
    let steps: Vec<_> = rig
        .steps()
        .into_iter()
        .skip(before.min(rig.steps().len()))
        .collect();
    let tail: Vec<_> = rig.steps().into_iter().rev().take(2).collect();
    assert_eq!(
        tail.into_iter().rev().collect::<Vec<_>>(),
        vec![down(), call("ufw", &["delete", "allow", "443/tcp"])]
    );
    let _ = steps;
    assert_eq!(
        rig.record(&removal.grant).unwrap().state,
        InstallState::Ready
    );
    let target = rig.record(&install).unwrap();
    assert!(target.removed && !target.stack_started && !target.ufw_added);
    assert!(!rig.home().join("server").exists());
    assert!(!rig.env.setup_token_file.exists());
    rig.assert_never_names_workplace();
    rig.assert_protected_unchanged();
    rig.assert_no_hash_leak();
    // A removed install owns nothing: Wrapt can be installed again.
    assert!(!journal::owns_stack(rig.home()));
}

#[test]
fn home_helper_remove_with_a_foreign_marker_is_refused() {
    let rig = Rig::new();
    let install = installed(&rig);
    let stack = rig.home().join("server");
    std::fs::remove_file(stack.join(format!("install-{install}"))).unwrap();
    std::fs::write(
        stack.join("install-0194a6c0-0000-7000-8000-00000000ffff"),
        "x",
    )
    .unwrap();
    let removal = rig.grant_remove(&install);
    rig.put_request(&removal);
    let ups = rig.steps().len();
    rig.run();
    failed_with(&rig, &removal.grant, HomeReason::RemoveRefused);
    assert_eq!(rig.steps().len(), ups, "no program ran");
    assert!(!rig.steps().contains(&down()));
    assert!(stack.exists());
    assert!(!rig.record(&install).unwrap().removed);
    rig.assert_never_names_workplace();
}

#[test]
fn home_helper_remove_of_an_unknown_install_is_refused() {
    let rig = Rig::new();
    let removal = rig.grant_remove("0194a6c0-0000-7000-8000-00000000aaaa");
    rig.put_request(&removal);
    rig.run();
    failed_with(&rig, &removal.grant, HomeReason::RemoveRefused);
    assert!(rig.steps().is_empty());
}

#[test]
fn home_helper_remove_never_removes_a_stack_that_has_no_install_marker() {
    // A self-hosted stack at the helper's stack home: no marker names it.
    let rig = Rig::new();
    let install = rig.grant_install();
    rig.seed(&install, |r| {
        r.state = InstallState::Ready;
        r.stack_started = true;
    });
    std::fs::create_dir_all(rig.home().join("server")).unwrap();
    let removal = rig.grant_remove(&install.grant);
    rig.put_request(&removal);
    rig.run();
    failed_with(&rig, &removal.grant, HomeReason::RemoveRefused);
    assert!(rig.steps().is_empty());
}

#[test]
fn home_helper_remove_of_an_install_that_never_started_a_stack_succeeds_and_marks_it_removed() {
    // OV4g2 review M1: the reservation is released only when the machine says `ready`, so a
    // failed install (its own cleanup took the stack down, or it never got that far) must be
    // removable.
    let rig = Rig::new();
    let install = rig.grant_install();
    rig.seed(&install, |r| {
        r.state = InstallState::Failed;
        r.reason = Some(HomeReason::PullFailed);
        r.stack_started = false;
        r.ufw_added = false;
    });
    let removal = rig.grant_remove(&install.grant);
    rig.put_request(&removal);
    rig.run();
    assert_eq!(
        rig.record(&removal.grant).unwrap().state,
        InstallState::Ready
    );
    let target = rig.record(&install.grant).unwrap();
    assert!(target.removed && !target.stack_started, "{target:?}");
    assert!(rig.steps().is_empty(), "no program ran: {:?}", rig.steps());
}

#[test]
fn home_helper_remove_without_a_stack_deletes_its_ufw_rule_only_when_no_other_install_owns_a_stack()
{
    let ufw_delete = call("ufw", &["delete", "allow", "443/tcp"]);
    // Alone: the rule this install added goes.
    let rig = Rig::new();
    let install = rig.grant_install();
    rig.seed(&install, |r| {
        r.state = InstallState::Failed;
        r.reason = Some(HomeReason::NotReady);
        r.stack_started = false;
        r.ufw_added = true;
    });
    let removal = rig.grant_remove(&install.grant);
    rig.put_request(&removal);
    rig.run();
    assert_eq!(
        rig.record(&removal.grant).unwrap().state,
        InstallState::Ready
    );
    assert!(rig.steps().contains(&ufw_delete), "{:?}", rig.steps());
    let target = rig.record(&install.grant).unwrap();
    assert!(target.removed && !target.ufw_added, "{target:?}");

    // Another install owns a stack: the shared rule stays.
    let rig = Rig::new();
    let owner = installed(&rig);
    let calls_before = rig.steps().len();
    let failed = rig.grant_install();
    rig.seed(&failed, |r| {
        r.state = InstallState::Failed;
        r.reason = Some(HomeReason::NotReady);
        r.stack_started = false;
        r.ufw_added = true;
    });
    let removal = rig.grant_remove(&failed.grant);
    rig.put_request(&removal);
    rig.run();
    assert_eq!(
        rig.record(&removal.grant).unwrap().state,
        InstallState::Ready
    );
    assert!(rig.record(&failed.grant).unwrap().removed);
    assert_eq!(
        rig.steps()
            .iter()
            .skip(calls_before)
            .filter(|c| **c == ufw_delete)
            .count(),
        0,
        "the rule belongs to the running stack too"
    );
    let owner = rig.record(&owner).unwrap();
    assert!(owner.stack_started && !owner.removed, "{owner:?}");
}

#[test]
fn home_helper_the_status_is_what_the_agent_reads() {
    let rig = Rig::new();
    let install = installed(&rig);
    let status = journal::status_of(rig.home(), &install).unwrap();
    assert_eq!(status.state, InstallState::Ready);
    assert_eq!(status.grant, install);
    assert!(journal::status_of(rig.home(), "not-a-grant").is_none());
    let _ = GrantOp::Install;
}

// ---- crash points (D4a, helper side) ----

#[test]
fn home_helper_entry_written_and_request_still_there_starts_once() {
    let rig = Rig::new();
    let grant = rig.grant_install();
    // Crashed after the entry, before the request was deleted.
    rig.seed(&grant, |_| {});
    let request = rig.put_request(&grant);
    rig.run();
    assert!(!request.exists());
    assert_eq!(rig.record(&grant.grant).unwrap().state, InstallState::Ready);
    let ups = rig.steps().iter().filter(|c| c[0] == "wrapt").count();
    assert_eq!(ups, 1, "started once: {:?}", rig.steps());
    assert_eq!(rig.records().len(), 1);
}

#[test]
fn home_helper_a_crash_after_the_private_grant_before_the_entry_loses_nothing() {
    let rig = Rig::new();
    let grant = rig.grant_install();
    rig.seed(&grant, |_| {});
    let public = journal::record_path(rig.home(), &grant.grant).unwrap();
    std::fs::remove_file(public).unwrap();
    // The grant is not spent yet: its request is still in the spool.
    let request = rig.put_request(&grant);
    rig.run();
    assert!(!request.exists());
    assert_eq!(rig.record(&grant.grant).unwrap().state, InstallState::Ready);
}

#[test]
fn home_helper_interrupted_inside_server_up_resumes_and_completes() {
    let mut rig = Rig::new();
    let grant = rig.grant_install();
    // The first run died inside `server up`: the stack's containers exist and its ports are busy.
    std::fs::create_dir_all(rig.home().join("server")).unwrap();
    std::fs::write(
        rig.home()
            .join("server")
            .join(format!("install-{}", grant.grant)),
        &grant.grant,
    )
    .unwrap();
    rig.seed(&grant, |r| {
        r.state = InstallState::Starting;
        r.stack_started = true;
    });
    rig.docker_rules.push((
        "ps -a -q --filter label=com.docker.compose.project=wrapt-home".into(),
        "echo c1".into(),
    ));
    rig.set_listening(8080);
    rig.run();
    let record = rig.record(&grant.grant).unwrap();
    assert_eq!(record.state, InstallState::Ready, "{record:?}");
    assert_eq!(rig.steps().iter().filter(|c| c[0] == "wrapt").count(), 1);
    rig.assert_protected_unchanged();
}

#[test]
fn home_helper_a_crash_between_the_marker_and_the_journaled_start_resumes() {
    let rig = Rig::new();
    let grant = rig.grant_install();
    std::fs::create_dir_all(rig.home().join("server")).unwrap();
    std::fs::write(
        rig.home()
            .join("server")
            .join(format!("install-{}", grant.grant)),
        &grant.grant,
    )
    .unwrap();
    rig.seed(&grant, |r| r.state = InstallState::Starting);
    rig.run();
    assert_eq!(rig.record(&grant.grant).unwrap().state, InstallState::Ready);
}

#[test]
fn home_helper_an_entry_older_than_30_minutes_fails_interrupted_with_cleanup() {
    let rig = Rig::new();
    let grant = rig.grant_install();
    rig.seed(&grant, |r| {
        r.state = InstallState::OpeningPort;
        r.stack_started = true;
        r.ufw_added = true;
        r.accepted_at = NOW - 1801;
    });
    rig.install_cli();
    let stack = rig.home().join("server");
    std::fs::create_dir_all(&stack).unwrap();
    std::fs::write(stack.join(format!("install-{}", grant.grant)), &grant.grant).unwrap();
    rig.write_stack_files();
    rig.run();
    failed_with(&rig, &grant.grant, HomeReason::Interrupted);
    assert_eq!(
        rig.steps(),
        vec![down(), call("ufw", &["delete", "allow", "443/tcp"])]
    );
    assert!(!stack.exists());
    assert!(!rig.record(&grant.grant).unwrap().stack_started);
    rig.assert_never_names_workplace();
}

#[test]
fn home_helper_the_boot_run_resumes_a_non_terminal_entry_without_any_request() {
    let rig = Rig::new();
    let grant = rig.grant_install();
    rig.seed(&grant, |r| r.state = InstallState::Pulling);
    // A finished one beside it is left alone.
    let done = rig.grant_install();
    rig.seed(&done, |r| r.state = InstallState::Ready);
    rig.run();
    assert_eq!(rig.record(&grant.grant).unwrap().state, InstallState::Ready);
    assert_eq!(rig.steps(), happy_steps(&rig));
}

// ---- OV4g4: a new install replaces the stack of a machine Wrapt left ----

fn steps_text(rig: &Rig) -> Vec<String> {
    rig.steps().iter().map(|c| c.join(" ")).collect()
}

fn ufw_delete() -> Vec<String> {
    call("ufw", &["delete", "allow", "443/tcp"])
}

fn refused_without_change(rig: &Rig, n: &str) {
    let record = rig.record(n).expect("an entry");
    assert_eq!(record.state, InstallState::Failed, "{record:?}");
    assert!(
        matches!(
            record.reason,
            Some(HomeReason::AlreadyInstalled | HomeReason::PortsBusy)
        ),
        "{record:?}"
    );
    assert!(
        !rig.steps()
            .iter()
            .any(|c| c[0] == "wrapt" || c[0] == "docker"),
        "{:?}",
        rig.steps()
    );
}

#[test]
fn home_helper_replaces_a_stack_wrapt_left_in_journaled_phases() {
    let mut rig = Rig::new();
    let g = rig.left_stack(false);
    // The takedown comes before any pull: at the first `docker pull` the setup hash is gone.
    let hash_file = rig.env.setup_token_file.clone();
    std::fs::write(&hash_file, format!("{HASH}\n")).unwrap();
    rig.docker_rules.push((
        "pull ".into(),
        format!(
            "[ -e '{}' ] && echo present >> '{}/hash.seen'",
            hash_file.display(),
            rig.root().display()
        ),
    ));
    let n = rig.grant_install();
    rig.put_request(&n);
    rig.run();

    let mut expected = vec![down().join(" "), ufw_delete().join(" ")];
    expected.extend(happy_steps(&rig).iter().map(|c| c.join(" ")));
    assert_eq!(steps_text(&rig), expected);
    assert!(
        !rig.root().join("hash.seen").exists(),
        "the hash file went first"
    );
    // The claim was journaled before the fake `wrapt` saw `server down`.
    let seen: journal::InstallRecord =
        serde_json::from_slice(&std::fs::read(rig.root().join("claim.snapshot")).unwrap()).unwrap();
    assert_eq!(seen.replaced_by.as_deref(), Some(n.grant.as_str()));
    assert!(seen.stack_started && !seen.removed);
    // G is spent: removed, not started, kept with both files and the claim.
    let old = rig.record(&g.grant).unwrap();
    assert!(
        old.removed && !old.stack_started && !old.ufw_added,
        "{old:?}"
    );
    assert_eq!(old.replaced_by.as_deref(), Some(n.grant.as_str()));
    assert!(journal::record_path(rig.home(), &g.grant).unwrap().exists());
    assert!(
        journal::private_path(rig.home(), &g.grant)
            .unwrap()
            .exists()
    );
    // N runs the usual install and owns the stack alone.
    let new = rig.record(&n.grant).unwrap();
    assert_eq!(new.state, InstallState::Ready, "{new:?}");
    assert!(new.stack_started && new.ufw_added);
    let stack = rig.home().join("server");
    assert!(stack.join(format!("install-{}", n.grant)).exists());
    assert!(!stack.join(format!("install-{}", g.grant)).exists());
    assert_eq!(std::fs::read_to_string(&hash_file).unwrap().trim(), HASH);
    rig.assert_never_names_workplace();
    rig.assert_protected_unchanged();
    rig.assert_no_hash_leak();
}

#[test]
fn home_helper_without_the_mark_the_record_stays_and_blocks_the_install() {
    let mut rig = Rig::new();
    let g = rig.left_stack(false);
    // Wrapt may still fall back to this machine: a forwarded commit alone is not enough.
    rig.seed_agent_entry(&g, None);
    let before = rig.record(&g.grant).unwrap();
    let n = rig.grant_install();
    rig.put_request(&n);
    rig.run();
    refused_without_change(&rig, &n.grant);
    assert_eq!(rig.record(&g.grant).unwrap(), before);
    assert!(rig.home().join("server").exists());
    assert!(!steps_text(&rig).iter().any(|c| c.contains("server down")));
}

#[test]
fn home_helper_a_left_stack_with_a_foreign_or_a_second_marker_is_not_replaced() {
    for extra in ["install-0194a6c0-0000-7000-8000-00000000ee01", "stray"] {
        let mut rig = Rig::new();
        let g = rig.left_stack(false);
        let stack = rig.home().join("server");
        std::fs::write(stack.join(extra), "x").unwrap();
        if extra == "stray" {
            // Not a marker, but the only-marker rule still holds: it is G's.
            std::fs::remove_file(stack.join("stray")).unwrap();
            std::fs::remove_file(stack.join(format!("install-{}", g.grant))).unwrap();
            std::fs::write(
                stack.join("install-0194a6c0-0000-7000-8000-00000000ee02"),
                "x",
            )
            .unwrap();
        }
        let before = rig.record(&g.grant).unwrap();
        let n = rig.grant_install();
        rig.put_request(&n);
        rig.run();
        refused_without_change(&rig, &n.grant);
        assert_eq!(rig.record(&g.grant).unwrap(), before, "{extra}");
        assert!(stack.exists());
    }
}

#[test]
fn home_helper_a_second_record_owning_a_stack_blocks_the_replacement() {
    let mut rig = Rig::new();
    let g = rig.left_stack(false);
    let other = rig.grant_install();
    rig.seed(&other, |r| {
        r.state = InstallState::Ready;
        r.stack_started = true;
    });
    let before = rig.record(&g.grant).unwrap();
    let n = rig.grant_install();
    rig.put_request(&n);
    rig.run();
    refused_without_change(&rig, &n.grant);
    assert_eq!(rig.record(&g.grant).unwrap(), before);
}

#[test]
fn home_helper_a_left_stack_with_no_listener_is_refused_as_already_installed_when_not_replaceable()
{
    let mut rig = Rig::new();
    let g = rig.left_stack(false);
    rig.seed_agent_entry(&g, None);
    std::fs::write(&rig.env.proc_tcp[0], "sl\n").unwrap();
    let n = rig.grant_install();
    rig.put_request(&n);
    rig.run();
    failed_with(&rig, &n.grant, HomeReason::AlreadyInstalled);
    assert!(rig.steps().is_empty());
}

#[test]
fn home_helper_a_failed_takedown_fails_the_install_and_leaves_the_stack_claimed() {
    let mut rig = Rig::new();
    let g = rig.left_stack(true);
    let n = rig.grant_install();
    rig.put_request(&n);
    rig.run();
    failed_with(&rig, &n.grant, HomeReason::AlreadyInstalled);
    let old = rig.record(&g.grant).unwrap();
    assert!(old.stack_started && !old.removed, "{old:?}");
    assert_eq!(old.replaced_by.as_deref(), Some(n.grant.as_str()));
    assert!(rig.home().join("server").exists());
    assert!(!steps_text(&rig).iter().any(|c| c.contains("docker pull")));
    assert!(!rig.record(&n.grant).unwrap().stack_started);
}

#[test]
fn home_helper_an_interrupted_replacement_is_finished_by_the_next_run() {
    let mut rig = Rig::new();
    let g = rig.left_stack(false);
    let n = rig.grant_install();
    // The first run claimed G, took the stack down and removed the stack home, then died before
    // G's last write.
    rig.seed(&n, |r| r.state = InstallState::Checking);
    let mut claimed = rig.record(&g.grant).unwrap();
    claimed.replaced_by = Some(n.grant.clone());
    journal::write_record(rig.home(), &claimed).unwrap();
    std::fs::remove_dir_all(rig.home().join("server")).unwrap();
    std::fs::remove_file(rig.root().join("up")).unwrap();
    std::fs::write(&rig.env.proc_tcp[0], "sl\n").unwrap();
    rig.run();
    let new = rig.record(&n.grant).unwrap();
    assert_eq!(new.state, InstallState::Ready, "{new:?}");
    let old = rig.record(&g.grant).unwrap();
    assert!(
        old.removed && !old.stack_started && !old.ufw_added,
        "{old:?}"
    );
    assert_eq!(old.replaced_by.as_deref(), Some(n.grant.as_str()));
}

#[test]
fn home_helper_a_failed_replacement_leaves_the_stack_claimable_by_the_next_install() {
    let mut rig = Rig::new();
    let g = rig.left_stack(false);
    let n = rig.grant_install();
    rig.seed(&n, |r| {
        r.state = InstallState::Failed;
        r.reason = Some(HomeReason::PullFailed);
    });
    let mut claimed = rig.record(&g.grant).unwrap();
    claimed.replaced_by = Some(n.grant.clone());
    journal::write_record(rig.home(), &claimed).unwrap();
    let n2 = rig.grant_install();
    rig.put_request(&n2);
    rig.run();
    assert_eq!(rig.record(&n2.grant).unwrap().state, InstallState::Ready);
    let old = rig.record(&g.grant).unwrap();
    assert!(old.removed && !old.stack_started, "{old:?}");
    assert_eq!(old.replaced_by.as_deref(), Some(n2.grant.as_str()));
}

#[test]
fn home_helper_a_stack_claimed_by_another_live_install_is_not_replaced() {
    let mut rig = Rig::new();
    let g = rig.left_stack(false);
    // N claimed G and has not ended; its private grant is gone, so it fails only after N2 ran.
    let n = rig.grant_install();
    let mut record = journal::InstallRecord::accepted(&n, NOW + 1);
    record.state = InstallState::Checking;
    journal::write_record(rig.home(), &record).unwrap();
    let mut claimed = rig.record(&g.grant).unwrap();
    claimed.replaced_by = Some(n.grant.clone());
    journal::write_record(rig.home(), &claimed).unwrap();
    let n2 = rig.grant_install();
    rig.put_request(&n2);
    rig.run();
    refused_without_change(&rig, &n2.grant);
    let old = rig.record(&g.grant).unwrap();
    assert!(old.stack_started && !old.removed, "{old:?}");
    assert_eq!(old.replaced_by.as_deref(), Some(n.grant.as_str()));
}

#[test]
fn home_helper_spent_grants_run_nothing_after_a_replacement() {
    let mut rig = Rig::new();
    let g = rig.left_stack(false);
    // A removal of G that was refused earlier is spent too.
    let old_remove = rig.grant_remove(&g.grant);
    rig.seed(&old_remove, |r| {
        r.state = InstallState::Failed;
        r.reason = Some(HomeReason::RemoveRefused);
    });
    let n = rig.grant_install();
    rig.put_request(&n);
    rig.run();
    assert_eq!(rig.record(&n.grant).unwrap().state, InstallState::Ready);
    let records = rig.records();
    let steps = rig.steps();
    for grant in [&g, &old_remove, &n] {
        let request = rig.put_request(grant);
        rig.run();
        assert!(!request.exists(), "the request is consumed");
    }
    assert_eq!(rig.records(), records, "no new entry, no change");
    assert_eq!(rig.steps(), steps, "nothing ran");
    assert!(journal::record_path(rig.home(), &g.grant).unwrap().exists());
    assert!(
        journal::private_path(rig.home(), &g.grant)
            .unwrap()
            .exists()
    );
}

#[test]
fn home_helper_a_claimed_replacement_with_labelled_resources_left_is_refused() {
    for answer in ["echo c1", "exit 1"] {
        let mut rig = Rig::new();
        let g = rig.left_stack(false);
        let n = rig.grant_install();
        rig.seed(&n, |r| r.state = InstallState::Checking);
        let mut claimed = rig.record(&g.grant).unwrap();
        claimed.replaced_by = Some(n.grant.clone());
        journal::write_record(rig.home(), &claimed).unwrap();
        // The stack home is gone, but Docker still shows (or cannot say) what the stack left.
        std::fs::remove_dir_all(rig.home().join("server")).unwrap();
        std::fs::write(&rig.env.proc_tcp[0], "sl\n").unwrap();
        rig.docker_rules.insert(
            0,
            (
                "volume ls -q --filter label=com.docker.compose.project=wrapt-home".into(),
                answer.into(),
            ),
        );
        rig.run();
        failed_with(&rig, &n.grant, HomeReason::AlreadyInstalled);
        let old = rig.record(&g.grant).unwrap();
        assert!(old.stack_started && !old.removed, "{answer}: {old:?}");
        assert_eq!(old.replaced_by.as_deref(), Some(n.grant.as_str()));
    }
}

// ---- a resumable removal (runner follow-ups D4) ----

/// An install G that owns a stack (journaled `ready`, firewall rule recorded) and a removal R of
/// it that an earlier run left `starting`. `edit` changes G; it gets R's grant id. The stack home
/// is not created, and the fake `wrapt` is in place (a `server down` would fail without the
/// stack home, its Compose file and its `.env`).
fn interrupted_removal(
    rig: &Rig,
    edit: impl FnOnce(&mut journal::InstallRecord, &str),
) -> (HomeGrant, HomeGrant) {
    rig.install_cli();
    let g = rig.grant_install();
    let r = rig.grant_remove(&g.grant);
    rig.seed(&g, |t| {
        t.state = InstallState::Ready;
        t.stack_started = true;
        t.ufw_added = true;
        edit(t, &r.grant);
    });
    rig.seed(&r, |t| t.state = InstallState::Starting);
    (g, r)
}

fn marker(rig: &Rig, grant: &str) -> std::path::PathBuf {
    rig.home().join("server").join(format!("install-{grant}"))
}

fn assert_removed_without_down(rig: &Rig, g: &HomeGrant, r: &HomeGrant) {
    let removal = rig.record(&r.grant).unwrap();
    assert_eq!(removal.state, InstallState::Ready, "{removal:?}");
    let target = rig.record(&g.grant).unwrap();
    assert!(
        target.removed && !target.stack_started && !target.ufw_added,
        "{target:?}"
    );
    assert!(!steps_text(rig).iter().any(|c| c.contains("server down")));
    assert!(!rig.home().join("server").exists());
    assert!(!journal::owns_stack(rig.home()));
    rig.assert_never_names_workplace();
}

#[test]
fn home_helper_an_interrupted_removal_whose_stack_home_is_gone_finishes_without_server_down() {
    for claimed in [true, false] {
        // Claimed: a removal that was cut after it took the stack home away. Unclaimed: an
        // install broken by an older helper, which has no claim.
        let rig = Rig::new();
        let (g, r) = interrupted_removal(&rig, |t, by| {
            if claimed {
                t.removal_by = Some(by.to_owned());
            }
        });
        rig.run();
        assert_removed_without_down(&rig, &g, &r);
        assert_eq!(steps_text(&rig), vec![ufw_delete().join(" ")], "{claimed}");
        // A new install then succeeds.
        let n = rig.grant_install();
        rig.put_request(&n);
        rig.run();
        assert_eq!(
            rig.record(&n.grant).unwrap().state,
            InstallState::Ready,
            "{claimed}"
        );
    }
}

#[test]
fn home_helper_a_removal_journals_its_claim_before_server_down_and_the_takedown_before_the_stack_home_goes()
 {
    let mut rig = Rig::new();
    let g = rig.grant_install();
    let record = journal::record_path(rig.home(), &g.grant).unwrap();
    let stack = rig.home().join("server");
    rig.wrapt_rules.push((
        "server down".into(),
        format!(
            "{NEEDS_STACK_FILES}; cp '{}' '{}'",
            record.display(),
            rig.root().join("down.snapshot").display()
        ),
    ));
    // At the firewall step the takedown is over and the stack home has not been touched.
    rig.ufw_rules.push((
        "delete allow".into(),
        format!(
            "cp '{}' '{}'; [ -f '{}' ] && : > '{}'",
            record.display(),
            rig.root().join("ufw.snapshot").display(),
            stack.join(format!("install-{}", g.grant)).display(),
            rig.root().join("ufw.marker-present").display()
        ),
    ));
    rig.put_request(&g);
    rig.run();
    assert_eq!(rig.record(&g.grant).unwrap().state, InstallState::Ready);
    let removal = rig.grant_remove(&g.grant);
    rig.put_request(&removal);
    rig.run();
    assert_eq!(
        rig.record(&removal.grant).unwrap().state,
        InstallState::Ready
    );
    let read = |name: &str| -> journal::InstallRecord {
        serde_json::from_slice(&std::fs::read(rig.root().join(name)).unwrap()).unwrap()
    };
    let at_down = read("down.snapshot");
    assert_eq!(at_down.removal_by.as_deref(), Some(removal.grant.as_str()));
    assert!(at_down.taken_down_at.is_none() && at_down.stack_started && !at_down.removed);
    let at_ufw = read("ufw.snapshot");
    assert!(
        at_ufw.taken_down_at.is_some() && at_ufw.stack_started && !at_ufw.removed,
        "{at_ufw:?}"
    );
    assert!(
        rig.root().join("ufw.marker-present").exists(),
        "the stack home was still there at the firewall step"
    );
    let done = rig.record(&g.grant).unwrap();
    assert!(
        done.removed && !done.stack_started && !done.ufw_added,
        "{done:?}"
    );
    assert!(done.taken_down_at.is_some());
    assert!(!stack.exists());
}

#[test]
fn home_helper_a_taken_down_removal_with_a_cut_stack_home_finishes_without_server_down() {
    let rig = Rig::new();
    let (g, r) = interrupted_removal(&rig, |t, by| {
        t.removal_by = Some(by.to_owned());
        t.taken_down_at = Some(NOW);
    });
    // `remove_dir_all` was cut: the directory is left with no marker, no Compose file, no `.env`.
    std::fs::create_dir_all(rig.home().join("server/backups")).unwrap();
    rig.run();
    assert_removed_without_down(&rig, &g, &r);
    assert_eq!(steps_text(&rig), vec![ufw_delete().join(" ")]);
}

#[test]
fn home_helper_a_taken_down_removal_with_a_foreign_marker_is_refused_and_deletes_nothing() {
    let rig = Rig::new();
    let (g, r) = interrupted_removal(&rig, |t, by| {
        t.removal_by = Some(by.to_owned());
        t.taken_down_at = Some(NOW);
    });
    let foreign = "0194a6c0-0000-7000-8000-00000000ffff";
    std::fs::create_dir_all(rig.home().join("server")).unwrap();
    std::fs::write(marker(&rig, foreign), "x").unwrap();
    rig.run();
    failed_with(&rig, &r.grant, HomeReason::RemoveRefused);
    assert!(rig.steps().is_empty(), "{:?}", rig.steps());
    assert!(marker(&rig, foreign).exists());
    let target = rig.record(&g.grant).unwrap();
    assert!(
        !target.removed && target.stack_started && target.ufw_added,
        "{target:?}"
    );
}

#[test]
fn home_helper_a_removal_interrupted_after_the_firewall_delete_does_not_delete_the_rule_again() {
    let rig = Rig::new();
    let (g, r) = interrupted_removal(&rig, |t, by| {
        t.removal_by = Some(by.to_owned());
        t.taken_down_at = Some(NOW);
        t.ufw_added = false;
    });
    std::fs::create_dir_all(rig.home().join("server")).unwrap();
    std::fs::write(marker(&rig, &g.grant), &g.grant).unwrap();
    rig.run();
    assert_removed_without_down(&rig, &g, &r);
    assert!(rig.steps().is_empty(), "{:?}", rig.steps());
}

#[test]
fn home_helper_a_second_removal_grant_of_the_same_install_finishes_an_interrupted_removal() {
    let rig = Rig::new();
    rig.install_cli();
    let g = rig.grant_install();
    let first = rig.grant_remove(&g.grant);
    rig.seed(&g, |t| {
        t.state = InstallState::Ready;
        t.stack_started = true;
        t.ufw_added = true;
        t.removal_by = Some(first.grant.clone());
    });
    rig.seed(&first, |t| {
        t.state = InstallState::Failed;
        t.reason = Some(HomeReason::RemoveRefused);
    });
    std::fs::create_dir_all(rig.home().join("server")).unwrap();
    std::fs::write(marker(&rig, &g.grant), &g.grant).unwrap();
    rig.write_stack_files();
    let second = rig.grant_remove(&g.grant);
    rig.put_request(&second);
    rig.run();
    assert_eq!(
        rig.record(&second.grant).unwrap().state,
        InstallState::Ready
    );
    assert_eq!(
        steps_text(&rig),
        vec![down().join(" "), ufw_delete().join(" ")]
    );
    let target = rig.record(&g.grant).unwrap();
    assert!(target.removed && !target.stack_started && !target.ufw_added);
    assert!(!rig.home().join("server").exists());
}

#[test]
fn home_helper_a_removal_with_the_stack_home_gone_and_resources_left_is_refused_unchanged() {
    for (claimed, answer) in [
        (true, "echo c1"),
        (true, "exit 1"),
        (false, "echo c1"),
        (false, "exit 1"),
    ] {
        let mut rig = Rig::new();
        rig.docker_rules.insert(
            0,
            (
                "volume ls -q --filter label=com.docker.compose.project=wrapt-home".into(),
                answer.into(),
            ),
        );
        let (g, r) = interrupted_removal(&rig, |t, by| {
            if claimed {
                t.removal_by = Some(by.to_owned());
            }
        });
        rig.run();
        failed_with(&rig, &r.grant, HomeReason::RemoveRefused);
        assert!(rig.steps().is_empty(), "{claimed} {answer}");
        let target = rig.record(&g.grant).unwrap();
        assert!(
            !target.removed && target.stack_started && target.ufw_added,
            "{claimed} {answer}: {target:?}"
        );
        assert!(target.taken_down_at.is_none());
        assert_eq!(target.removal_by.is_some(), claimed);
    }
}

#[test]
fn home_helper_a_replacement_whose_old_stack_home_was_cut_after_the_takedown_skips_server_down() {
    let mut rig = Rig::new();
    let g = rig.left_stack(false);
    let n = rig.grant_install();
    // The first run claimed G, took the stack down and journaled it, then died inside the
    // removal of the stack home: the directory is left with no marker, Compose file or `.env`.
    rig.seed(&n, |r| r.state = InstallState::Checking);
    let mut claimed = rig.record(&g.grant).unwrap();
    claimed.replaced_by = Some(n.grant.clone());
    claimed.taken_down_at = Some(NOW);
    journal::write_record(rig.home(), &claimed).unwrap();
    let stack = rig.home().join("server");
    for name in [
        format!("install-{}", g.grant),
        "compose.selfhost.yaml".into(),
        ".env".into(),
    ] {
        std::fs::remove_file(stack.join(name)).unwrap();
    }
    std::fs::remove_file(rig.root().join("up")).unwrap();
    std::fs::write(&rig.env.proc_tcp[0], "sl\n").unwrap();
    rig.run();
    let new = rig.record(&n.grant).unwrap();
    assert_eq!(new.state, InstallState::Ready, "{new:?}");
    assert!(!steps_text(&rig).iter().any(|c| c.contains("server down")));
    let old = rig.record(&g.grant).unwrap();
    assert!(
        old.removed && !old.stack_started && !old.ufw_added,
        "{old:?}"
    );
    assert_eq!(old.replaced_by.as_deref(), Some(n.grant.as_str()));
}

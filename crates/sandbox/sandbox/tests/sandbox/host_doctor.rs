//! `wrapt runner host doctor` logic on a fake environment (OS4d plan Task 6): every check's ok
//! and refusal wording, the seven prohibitions, the JSON shape and the exit codes. The probe is
//! injected; nothing here reads the real machine.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use wrapt_sandbox::host::doctor::{CheckStatus, DoctorProbe, DoctorReport, diagnose};
use wrapt_sandbox::host::policy::Refusal;
use wrapt_sandbox::host::toolchain::ToolStatus;

const CONFIG: &str = "/srv/config/selfhost.toml";

struct Fake {
    uid: u32,
    config: Result<String, String>,
    users: HashMap<String, u32>,
    login_accounts: Option<u32>,
    tools: HashMap<String, String>,
    sockets: Vec<PathBuf>,
    fs_type: String,
    sudo_ok: bool,
    systemd: bool,
    macos: bool,
    env: HashMap<String, String>,
    current_user: Option<String>,
}

impl Fake {
    fn good() -> Self {
        let tools = [
            ("git", "git version 2.45.0"),
            ("tmux", "tmux 3.4"),
            ("claude", "1.0.0"),
            ("codex", "0.9.0"),
        ]
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
        Self {
            uid: 501,
            config: Ok("[runners.host]\nenabled = true\nacknowledge_server_user = true\n".into()),
            users: HashMap::new(),
            login_accounts: Some(1),
            tools,
            sockets: Vec::new(),
            fs_type: "tmpfs".into(),
            sudo_ok: true,
            systemd: true,
            macos: false,
            env: HashMap::new(),
            current_user: Some("ana".into()),
        }
    }
    fn config(mut self, text: &str) -> Self {
        self.config = Ok(text.to_owned());
        self
    }
}

impl DoctorProbe for Fake {
    fn effective_uid(&self) -> u32 {
        self.uid
    }
    fn home(&self) -> Option<PathBuf> {
        Some("/home/ana".into())
    }
    fn xdg_runtime_dir(&self) -> Option<PathBuf> {
        Some("/run/user/501".into())
    }
    fn cwd(&self) -> Option<PathBuf> {
        Some("/srv/harness".into())
    }
    fn env_var(&self, name: &str) -> Option<String> {
        self.env.get(name).cloned()
    }
    fn current_user(&self) -> Option<String> {
        self.current_user.clone()
    }
    fn host_env(&self) -> Vec<(String, String)> {
        self.env
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }
    fn read_config(&self, _path: &Path) -> Result<String, String> {
        self.config.clone()
    }
    fn user_uid(&self, user: &str) -> Option<u32> {
        self.users.get(user).copied()
    }
    fn login_accounts(&self) -> Option<u32> {
        self.login_accounts
    }
    fn tool(&self, name: &str, _version_arg: &str) -> ToolStatus {
        ToolStatus {
            name: name.to_owned(),
            path: self
                .tools
                .get(name)
                .map(|_| PathBuf::from(format!("/usr/bin/{name}"))),
            version: self.tools.get(name).cloned(),
        }
    }
    fn socket_accessible(&self, socket: &Path) -> bool {
        self.sockets.iter().any(|s| s == socket)
    }
    fn runtime_candidates(&self) -> Vec<PathBuf> {
        vec!["/run/user/501".into(), "/dev/shm".into()]
    }
    fn fs_type(&self, _path: &Path) -> Option<String> {
        Some(self.fs_type.clone())
    }
    fn sudo_works(&self, _user: &str) -> bool {
        self.sudo_ok
    }
    fn systemd_available(&self) -> bool {
        self.systemd
    }
    fn is_macos(&self) -> bool {
        self.macos
    }
}

fn run(fake: &Fake) -> DoctorReport {
    diagnose(fake, Path::new(CONFIG))
}

fn check<'a>(r: &'a DoctorReport, id: &str) -> &'a wrapt_sandbox::host::doctor::Check {
    r.checks
        .iter()
        .find(|c| c.id == id)
        .unwrap_or_else(|| panic!("no check {id}"))
}

fn prohibition(r: &DoctorReport, n: u8) -> &wrapt_sandbox::host::doctor::ProhibitionStatus {
    r.prohibitions.iter().find(|p| p.n == n).unwrap()
}

#[test]
fn a_good_environment_refuses_nothing_and_exits_zero() {
    let r = run(&Fake::good());
    assert_eq!(r.exit_code(), 0, "{}", r.to_text());
    assert_eq!(r.prohibitions.len(), 7);
    for p in &r.prohibitions {
        assert!(p.refusals.is_empty(), "prohibition {} refused", p.n);
    }
    let text = r.to_text();
    assert!(text.contains("1. Shared server: enforced"), "{text}");
    assert!(text.contains("7. Skipping the audit: enforced"), "{text}");
    assert!(text.contains("nothing would be refused"), "{text}");
}

#[test]
fn a_disabled_section_would_refuse_prohibition_one_in_the_policy_words() {
    let r = run(&Fake::good().config("[runners.host]\nenabled = false\n"));
    assert_eq!(r.exit_code(), 1);
    let p = prohibition(&r, 1);
    assert_eq!(p.refusals[0].code(), "host_not_enabled");
    let text = r.to_text();
    assert!(
        text.contains(&format!(
            "1. Shared server: would refuse: {}",
            Refusal::NotEnabled.message()
        )),
        "{text}"
    );
    assert_eq!(check(&r, "config").status, CheckStatus::Warn);
}

#[test]
fn an_unreadable_file_a_bad_file_and_a_missing_section_fail_the_config_check() {
    let mut f = Fake::good();
    f.config = Err("No such file or directory".into());
    let r = run(&f);
    assert_eq!(check(&r, "config").status, CheckStatus::Fail);
    assert!(check(&r, "config").detail.contains("No such file"));
    assert_eq!(r.exit_code(), 1);

    let r = run(&Fake::good().config("[runners.host]\nbogus = 1\n"));
    assert_eq!(check(&r, "config").status, CheckStatus::Fail);
    assert!(check(&r, "config").detail.contains("[runners.host]"));

    let r = run(&Fake::good().config("[other]\nx = 1\n"));
    assert_eq!(check(&r, "config").status, CheckStatus::Fail);
    assert!(
        check(&r, "config")
            .detail
            .contains("no [runners.host] section")
    );
    assert_eq!(prohibition(&r, 1).refusals[0].code(), "host_not_enabled");
}

#[test]
fn a_root_control_plane_fails_and_refuses_prohibition_one() {
    let mut f = Fake::good();
    f.uid = 0;
    let r = run(&f);
    assert_eq!(check(&r, "control_plane_uid").status, CheckStatus::Fail);
    assert_eq!(
        prohibition(&r, 1).refusals[0].code(),
        "control_plane_is_root"
    );
    assert_eq!(r.exit_code(), 1);
}

#[test]
fn members_check_reports_allowed_users_and_assumes_one_member() {
    let r = run(&Fake::good().config(
        "[runners.host]\nenabled = true\nacknowledge_server_user = true\nallowed_users = [\"ana\", \"bo\"]\n",
    ));
    let c = check(&r, "members");
    assert_eq!(c.status, CheckStatus::Ok);
    assert!(
        c.detail.contains("ana") && c.detail.contains("bo"),
        "{}",
        c.detail
    );
    let r = run(&Fake::good());
    assert!(check(&r, "members").detail.contains("only the sole member"));
}

#[test]
fn server_user_without_acknowledgement_would_refuse_prohibition_two() {
    let r = run(&Fake::good().config("[runners.host]\nenabled = true\n"));
    assert_eq!(
        prohibition(&r, 2).refusals[0].code(),
        "server_user_unacknowledged"
    );
    assert_eq!(check(&r, "agent_user").status, CheckStatus::Warn);
    assert_eq!(r.exit_code(), 1);
}

#[test]
fn acknowledged_server_user_is_a_warning_with_the_badge_text() {
    let r = run(&Fake::good());
    let c = check(&r, "agent_user");
    assert_eq!(c.status, CheckStatus::Warn);
    assert!(
        c.detail
            .contains("Runs as the server's user with its files")
    );
    assert_eq!(r.exit_code(), 0);
}

#[test]
fn many_login_accounts_without_agent_user_would_refuse() {
    let mut f = Fake::good();
    f.login_accounts = Some(3);
    let r = run(&f);
    assert_eq!(
        prohibition(&r, 2).refusals[0].code(),
        "multi_account_without_agent_user"
    );
    assert!(check(&r, "agent_user").detail.contains("3 login accounts"));
}

#[test]
fn an_agent_user_must_exist_must_not_be_root_and_is_never_created() {
    let cfg = "[runners.host]\nenabled = true\nagent_user = \"agent\"\n";
    let r = run(&Fake::good().config(cfg));
    let c = check(&r, "agent_user");
    assert_eq!(c.status, CheckStatus::Fail);
    assert!(
        c.detail.contains("does not exist") && c.detail.contains("never creates"),
        "{}",
        c.detail
    );
    assert_eq!(r.exit_code(), 1);

    let mut f = Fake::good().config(cfg);
    f.users.insert("agent".into(), 0);
    let r = run(&f);
    assert_eq!(check(&r, "agent_user").status, CheckStatus::Fail);
    assert_eq!(prohibition(&r, 2).refusals[0].code(), "agent_user_is_root");

    let mut f = Fake::good().config(cfg);
    f.users.insert("agent".into(), 1001);
    let r = run(&f);
    assert_eq!(check(&r, "agent_user").status, CheckStatus::Ok);
    assert_eq!(r.exit_code(), 0, "{}", r.to_text());

    f.sudo_ok = false;
    let r = run(&f);
    let c = check(&r, "agent_user_sudo");
    assert_eq!(c.status, CheckStatus::Fail);
    assert!(c.detail.contains("sudo -n -u agent"), "{}", c.detail);
}

#[test]
fn a_run_root_under_the_server_config_would_refuse_prohibition_three() {
    let r = run(&Fake::good().config(
        "[runners.host]\nenabled = true\nacknowledge_server_user = true\nroot = \"/srv/config/runner\"\n",
    ));
    assert_eq!(check(&r, "run_root").status, CheckStatus::Fail);
    assert_eq!(
        prohibition(&r, 3).refusals[0].code(),
        "path_under_server_secrets"
    );
    let ok = run(&Fake::good());
    assert_eq!(check(&ok, "run_root").status, CheckStatus::Ok);
    assert!(
        check(&ok, "run_root")
            .detail
            .contains("/home/ana/.workplace/runner-host")
    );
}

#[test]
fn a_data_dir_from_the_environment_is_protected_too() {
    let mut f = Fake::good().config(
        "[runners.host]\nenabled = true\nacknowledge_server_user = true\nroot = \"/var/lib/wrapt/x\"\n",
    );
    f.env
        .insert("WRAPT_DATA_DIR".into(), "/var/lib/wrapt".into());
    let r = run(&f);
    assert_eq!(
        prohibition(&r, 3).refusals[0].code(),
        "path_under_server_secrets"
    );
}

#[test]
fn extra_protected_dirs_from_the_environment_are_protected_too() {
    // The server's local files directory travels in WRAPT_PROTECTED_DIRS (OV2 fix, B2).
    let mut f = Fake::good().config(
        "[runners.host]\nenabled = true\nacknowledge_server_user = true\nroot = \"/var/lib/files/runner\"\n",
    );
    f.env.insert(
        "WRAPT_PROTECTED_DIRS".into(),
        "/srv/else:/var/lib/files".into(),
    );
    let r = run(&f);
    assert_eq!(check(&r, "run_root").status, CheckStatus::Fail);
    assert_eq!(
        prohibition(&r, 3).refusals[0].code(),
        "path_under_server_secrets"
    );
}

fn enabling_overrides(f: &mut Fake) {
    f.env
        .insert("WRAPT__RUNNERS__HOST__ENABLED".into(), "true".into());
    f.env.insert(
        "WRAPT__RUNNERS__HOST__ACKNOWLEDGE_SERVER_USER".into(),
        "true".into(),
    );
}

#[test]
fn a_missing_section_does_not_fail_when_the_environment_enables_the_runner() {
    // The shipped default.toml has no [runners.host] table (OV2 fix, M1).
    let shipped = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../config/default.toml"),
    )
    .unwrap();
    let mut f = Fake::good().config(&shipped);
    enabling_overrides(&mut f);
    let r = run(&f);
    assert!(
        r.checks
            .iter()
            .all(|c| !(c.id.starts_with("config") && c.status == CheckStatus::Fail)),
        "{}",
        r.to_text()
    );
    assert_eq!(r.exit_code(), 0, "{}", r.to_text());
    // Without the overrides the missing section still fails.
    let r = run(&Fake::good().config(&shipped));
    assert_eq!(check(&r, "config").status, CheckStatus::Fail);
}

#[test]
fn a_malformed_file_still_fails_even_with_overrides() {
    let mut f = Fake::good().config("[runners.host]\nbogus = 1\n");
    enabling_overrides(&mut f);
    let r = run(&f);
    assert_eq!(check(&r, "config").status, CheckStatus::Fail);
    let mut f = Fake::good();
    f.config = Err("No such file or directory".into());
    enabling_overrides(&mut f);
    assert_eq!(check(&run(&f), "config").status, CheckStatus::Fail);
}

#[test]
fn without_a_memory_volume_the_runner_would_refuse() {
    let mut f = Fake::good();
    f.fs_type = "ext4".into();
    let r = run(&f);
    assert_eq!(check(&r, "runtime_volume").status, CheckStatus::Fail);
    assert_eq!(
        prohibition(&r, 3).refusals[0].code(),
        "no_memory_backed_runtime_dir"
    );
    assert!(
        check(&run(&Fake::good()), "runtime_volume")
            .detail
            .contains("tmpfs")
    );
}

#[test]
fn an_accessible_container_socket_would_refuse_prohibition_four() {
    let mut f = Fake::good();
    f.sockets.push("/var/run/docker.sock".into());
    let r = run(&f);
    assert_eq!(check(&r, "container_sockets").status, CheckStatus::Fail);
    assert_eq!(
        prohibition(&r, 4).refusals[0].code(),
        "container_socket_accessible"
    );
    assert!(r.to_text().contains("/var/run/docker.sock"));
    assert_eq!(r.exit_code(), 1);
}

#[test]
fn allow_host_daemon_turns_the_socket_into_a_warning() {
    let mut f = Fake::good().config(
        "[runners.host]\nenabled = true\nacknowledge_server_user = true\nallow_host_daemon = true\n",
    );
    f.sockets.push("/var/run/docker.sock".into());
    let r = run(&f);
    assert_eq!(check(&r, "container_sockets").status, CheckStatus::Warn);
    assert!(prohibition(&r, 4).refusals.is_empty());
    assert_eq!(r.exit_code(), 0);
}

#[test]
fn docker_host_in_the_environment_is_a_warning() {
    let mut f = Fake::good();
    f.env
        .insert("DOCKER_HOST".into(), "tcp://127.0.0.1:2375".into());
    let r = run(&f);
    let c = check(&r, "docker_host");
    assert_eq!(c.status, CheckStatus::Warn);
    assert!(c.detail.contains("never passed"), "{}", c.detail);
    assert_eq!(r.exit_code(), 0);
    assert_eq!(
        check(&run(&Fake::good()), "docker_host").status,
        CheckStatus::Ok
    );
}

#[test]
fn loops_are_enforced_either_way_and_say_which() {
    let r = run(&Fake::good());
    assert!(
        prohibition(&r, 5).note.contains("refused"),
        "{}",
        prohibition(&r, 5).note
    );
    let r = run(&Fake::good().config(
        "[runners.host]\nenabled = true\nacknowledge_server_user = true\nallow_loops = true\n",
    ));
    assert!(prohibition(&r, 5).note.contains("allow_loops"));
    assert_eq!(r.exit_code(), 0);
}

#[test]
fn git_and_tmux_are_required_and_agent_clis_are_detected() {
    let mut f = Fake::good();
    f.tools.remove("git");
    f.tools.remove("tmux");
    let r = run(&f);
    assert_eq!(check(&r, "git").status, CheckStatus::Fail);
    assert_eq!(check(&r, "tmux").status, CheckStatus::Fail);
    assert_eq!(r.exit_code(), 1);

    let ok = run(&Fake::good());
    assert!(check(&ok, "git").detail.contains("2.45.0"));
    let agents = check(&ok, "agent_clis");
    assert_eq!(agents.status, CheckStatus::Ok);
    assert!(agents.detail.contains("claude") && agents.detail.contains("codex"));

    let mut none = Fake::good();
    none.tools.remove("claude");
    none.tools.remove("codex");
    let r = run(&none);
    assert_eq!(check(&r, "agent_clis").status, CheckStatus::Warn);
    assert_eq!(r.exit_code(), 0);
}

#[test]
fn the_toolchain_bundle_layout_is_verified() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("tc/1.0.0");
    for d in [
        "hooks",
        "skills/claude",
        "skills/codex",
        "bin",
        "agent-driver/src",
    ] {
        std::fs::create_dir_all(root.join(d)).unwrap();
    }
    std::fs::write(root.join("VERSION"), "1.0.0\n").unwrap();
    std::fs::write(root.join("bin/wrapt"), "#!/bin/sh\n").unwrap();
    std::fs::write(root.join("agent-driver/src/main.ts"), "").unwrap();
    let cfg = |d: &Path| {
        format!(
            "[runners.host]\nenabled = true\nacknowledge_server_user = true\ntoolchain_dir = \"{}\"\n",
            d.display()
        )
    };
    let r = run(&Fake::good().config(&cfg(&dir.path().join("tc"))));
    assert_eq!(check(&r, "toolchain").status, CheckStatus::Ok);
    assert!(check(&r, "toolchain").detail.contains("1.0.0"));

    std::fs::remove_file(root.join("bin/wrapt")).unwrap();
    let r = run(&Fake::good().config(&cfg(&dir.path().join("tc"))));
    assert_eq!(check(&r, "toolchain").status, CheckStatus::Fail);
    assert!(check(&r, "toolchain").detail.contains("wp wrapper"));
    assert_eq!(r.exit_code(), 1);

    let unset = run(&Fake::good());
    assert_eq!(check(&unset, "toolchain").status, CheckStatus::Warn);
}

#[test]
fn process_limits_follow_systemd_or_the_macos_fallback() {
    let r = run(&Fake::good());
    assert_eq!(check(&r, "limits").status, CheckStatus::Ok);
    assert!(check(&r, "limits").detail.contains("systemd-run"));
    let mut f = Fake::good();
    f.systemd = false;
    assert_eq!(check(&run(&f), "limits").status, CheckStatus::Warn);
    f.macos = true;
    let c = check(&run(&f), "limits").clone();
    assert_eq!(c.status, CheckStatus::Note);
    assert!(c.detail.contains("process group"));
}

#[test]
fn private_https_repositories_carry_the_credentials_route_note() {
    let c = check(&run(&Fake::good()), "private_repositories").clone();
    assert_eq!(c.status, CheckStatus::Note);
    assert!(c.detail.contains("needs credentials route"));
}

#[test]
fn a_configured_repo_token_turns_the_credentials_note_into_ok() {
    let mut r = run(&Fake::good());
    r.note_repo_token_configured();
    let c = check(&r, "private_repositories").clone();
    assert_eq!(c.status, CheckStatus::Ok);
    assert!(c.detail.contains("repo_token"), "{}", c.detail);
    assert!(!c.detail.contains("needs credentials route"));
    // The note never changes the verdict of the doctor.
    assert_eq!(r.exit_code(), run(&Fake::good()).exit_code());
}

#[test]
fn a_missing_os_user_name_would_refuse_prohibition_seven() {
    let mut f = Fake::good();
    f.current_user = None;
    let r = run(&f);
    assert_eq!(prohibition(&r, 7).refusals[0].code(), "audit_user_missing");
    assert_eq!(r.exit_code(), 1);
}

#[test]
fn json_shape_is_documented_and_stable() {
    let mut f = Fake::good();
    f.sockets.push("/run/docker.sock".into());
    let v = run(&f).to_json();
    assert_eq!(v["ok"], false);
    assert_eq!(v["config_file"], CONFIG);
    assert!(v["runs_as"].is_string());
    let checks = v["checks"].as_array().unwrap();
    assert!(
        checks
            .iter()
            .all(|c| c["id"].is_string() && c["status"].is_string() && c["detail"].is_string())
    );
    assert!(checks.iter().any(|c| c["status"] == "fail"));
    let p = v["prohibitions"].as_array().unwrap();
    assert_eq!(p.len(), 7);
    assert_eq!(p[0]["n"], 1);
    assert_eq!(p[0]["status"], "enforced");
    assert!(p[0]["reason"].is_null());
    assert_eq!(p[3]["n"], 4);
    assert_eq!(p[3]["status"], "would_refuse");
    assert_eq!(p[3]["codes"][0], "container_socket_accessible");
    assert!(
        p[3]["reason"]
            .as_str()
            .unwrap()
            .contains("/run/docker.sock")
    );
    assert_eq!(run(&Fake::good()).to_json()["ok"], true);
}

#[test]
fn m1_the_environment_layer_is_honoured_over_the_file_and_a_bad_one_fails_closed() {
    let mut fake = Fake::good().config("[runners.host]\nenabled = false\n");
    fake.env
        .insert("WRAPT__RUNNERS__HOST__ENABLED".into(), "true".into());
    fake.env.insert(
        "WRAPT__RUNNERS__HOST__ACKNOWLEDGE_SERVER_USER".into(),
        "true".into(),
    );
    let r = run(&fake);
    assert!(
        check(&r, "config_env").detail.contains("enabled = true"),
        "{}",
        r.to_text()
    );
    assert!(prohibition(&r, 1).refusals.is_empty(), "{}", r.to_text());
    let mut bad = Fake::good();
    bad.env
        .insert("WRAPT__RUNNERS__HOST__BOGUS".into(), "1".into());
    let r = run(&bad);
    assert_ne!(r.exit_code(), 0, "{}", r.to_text());
    assert!(check(&r, "config_env").detail.contains("invalid"));
}

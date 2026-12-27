//! Shared rig of the `home_*` tests (OV4g2 T4): a fake machine root, fake `docker`, `ufw` and
//! `wrapt` programs (shell scripts that record their argv and environment and answer canned
//! output), a loopback readiness server and signed grants. Never touches `/etc` or `/var`.
#![allow(clippy::unwrap_used, clippy::expect_used, dead_code)]

use std::{
    io::{Read, Write},
    net::TcpListener,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU16, AtomicU32, Ordering},
    },
    time::Duration,
};

use tempfile::TempDir;
use wrapt_runner_link::{
    LinkKey,
    agent::{GrantOp, HomeGrant, SignedGrant, SpoolRequest, sign_grant},
};
use wrapt_runner_pairing::{LinkDirection, LinkInfo, MachineKey};
use wrapt_sandbox::{
    home::{HomeEnv, journal::InstallRecord, run_helper},
    runner_agent::state::PairingFile,
};

pub const NOW: i64 = 1_800_000_000;
pub const PAIRING: &str = "pairing-1";
pub const SERVER_REPO: &str = "ghcr.io/example/wrapt";
pub const WEB_REPO: &str = "ghcr.io/example/wrapt-web";
pub const HASH: &str = "5e884898da28047151d0e56f8dc6292773603d0d6aabbdd62a11ef721d1542d8";
pub const TAG: &str = "wrapt-home-0123456789ab";
pub const CONTAINER: &str = "0123456789ab";
/// The Compose file the real `wrapt server down` needs in the stack home, with `.env`.
const COMPOSE_FILE: &str = "compose.selfhost.yaml";
/// What a fake `wrapt server up` leaves in the stack home, even when it fails later.
pub const WRITE_STACK_FILES: &str = "mkdir -p \"$WRAPT_SERVER_HOME\"; : > \"$WRAPT_SERVER_HOME/compose.selfhost.yaml\"; : > \"$WRAPT_SERVER_HOME/.env\"";
/// The start of a fake `wrapt server down`: fails without the stack home, its Compose file or
/// its `.env`, as the real one does.
pub const NEEDS_STACK_FILES: &str = "[ -f \"$WRAPT_SERVER_HOME/compose.selfhost.yaml\" ] && [ -f \"$WRAPT_SERVER_HOME/.env\" ] || exit 1";
const US: char = '\u{1f}';

pub fn server_image() -> String {
    format!("{SERVER_REPO}@sha256:{}", "a".repeat(64))
}

pub fn web_image() -> String {
    format!("{WEB_REPO}@sha256:{}", "b".repeat(64))
}

pub struct Rig {
    pub dir: TempDir,
    pub env: HomeEnv,
    pub wrapt_key: LinkKey,
    pub fingerprint: String,
    pub docker_rules: Vec<(String, String)>,
    pub ufw_rules: Vec<(String, String)>,
    pub wrapt_rules: Vec<(String, String)>,
    pub health: Arc<AtomicU16>,
    protected: Vec<(PathBuf, Vec<u8>)>,
}

impl Rig {
    pub fn root(&self) -> &Path {
        self.dir.path()
    }
    pub fn log(&self) -> PathBuf {
        self.root().join("calls.log")
    }
    pub fn env_log(&self) -> PathBuf {
        self.root().join("env.log")
    }
    pub fn spool(&self) -> &Path {
        &self.env.spool
    }
    pub fn home(&self) -> &Path {
        &self.env.home
    }

    pub fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let (state, spool, home, etc, bin) = (
            root.join("state"),
            root.join("state/home-request"),
            root.join("var/wrapt-home"),
            root.join("etc"),
            root.join("fakebin"),
        );
        for d in [
            &state,
            &spool,
            &etc.join("wrapt"),
            &etc.join("systemd/system"),
            &etc.join("docker"),
            &bin,
        ] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::set_permissions(&spool, std::fs::Permissions::from_mode(0o700)).unwrap();
        let machine = MachineKey::load_or_create(&state.join("machine_key")).unwrap();
        let wrapt_key = LinkKey::generate();
        let pairing = PairingFile {
            method: "token".into(),
            core_url: "https://core.example".into(),
            pairing_id: PAIRING.into(),
            joined_at: NOW - 1000,
            link: Some(LinkInfo {
                direction: LinkDirection::RunnerDials,
                wrapt_key: wrapt_key.public_key().to_openssh(),
            }),
            moved: None,
            acknowledged_at: None,
        };
        std::fs::write(
            state.join("pairing.json"),
            serde_json::to_vec(&pairing).unwrap(),
        )
        .unwrap();
        std::fs::write(state.join("core-token"), "not-a-real-token").unwrap();
        std::fs::write(
            etc.join("os-release"),
            "NAME=\"Ubuntu\"\nID=ubuntu\nVERSION_ID=\"24.04\"\n",
        )
        .unwrap();
        std::fs::write(
            etc.join("wrapt/home.conf"),
            format!("server_image_repository={SERVER_REPO}\nweb_image_repository={WEB_REPO}\n"),
        )
        .unwrap();
        std::fs::write(etc.join("systemd/system/wrapt-home.path"), "[Path]\n").unwrap();
        std::fs::write(etc.join("systemd/system/wrapt-home.service"), "[Service]\n").unwrap();
        std::fs::write(
            etc.join("systemd/system/wrapt-runner.service"),
            "[Service]\nRunner\n",
        )
        .unwrap();
        std::fs::write(etc.join("docker/daemon.json"), "{\"log-level\":\"warn\"}").unwrap();
        let header = "  sl  local_address rem_address   st tx_queue rx_queue\n";
        std::fs::write(root.join("tcp"), header).unwrap();
        std::fs::write(root.join("tcp6"), header).unwrap();

        let health = Arc::new(AtomicU16::new(200));
        let url = serve_health(health.clone());
        let env = HomeEnv {
            docker: bin.join("docker"),
            ufw: bin.join("ufw"),
            proc_tcp: vec![root.join("tcp"), root.join("tcp6")],
            os_release: etc.join("os-release"),
            home_conf: etc.join("wrapt/home.conf"),
            unit_path: etc.join("systemd/system/wrapt-home.path"),
            unit_service: etc.join("systemd/system/wrapt-home.service"),
            setup_token_file: etc.join("wrapt/setup-token.sha256"),
            state: state.clone(),
            spool,
            home,
            health_url: url,
            health_attempts: 2,
            health_interval: Duration::from_millis(1),
        };
        let protected = [
            state.join("machine_key"),
            state.join("machine_key.pub"),
            state.join("pairing.json"),
            state.join("core-token"),
            etc.join("systemd/system/wrapt-runner.service"),
            etc.join("docker/daemon.json"),
        ]
        .into_iter()
        .map(|p| {
            let bytes = std::fs::read(&p).unwrap();
            (p, bytes)
        })
        .collect();
        Self {
            fingerprint: machine.fingerprint(),
            dir,
            env,
            wrapt_key,
            docker_rules: Vec::new(),
            ufw_rules: Vec::new(),
            wrapt_rules: Vec::new(),
            health,
            protected,
        }
    }

    /// The runner's state files, its unit and `daemon.json` are byte-identical to the start.
    pub fn assert_protected_unchanged(&self) {
        for (path, bytes) in &self.protected {
            assert_eq!(
                &std::fs::read(path).unwrap(),
                bytes,
                "{} changed",
                path.display()
            );
        }
        assert!(!self.env.state.join("runner.json").exists());
    }

    fn write_fakes(&self) {
        let bin = self.root().join("fakebin");
        let template = self.root().join("wrapt-template");
        let mut docker: Vec<(String, String)> = self.docker_rules.clone();
        docker.extend([
            (
                "info -f {{.DriverStatus}}".to_owned(),
                "echo '[[driver-type io.containerd.snapshotter.v1]]'".to_owned(),
            ),
            (
                "compose version --short".to_owned(),
                "echo 2.35.1".to_owned(),
            ),
            ("create ".to_owned(), format!("echo {CONTAINER}")),
            (
                "cp ".to_owned(),
                format!("cp '{}' \"$3\"", template.display()),
            ),
            // A stopped, populated self-hosted stack the helper must never name.
            (
                "ps -a -q --filter label=com.docker.compose.project=workplace".to_owned(),
                "echo wp1".to_owned(),
            ),
            (
                "volume ls -q --filter label=com.docker.compose.project=workplace".to_owned(),
                "echo workplace_pgdata".to_owned(),
            ),
        ]);
        let mut ufw = self.ufw_rules.clone();
        ufw.push(("status".to_owned(), "echo 'Status: active'".to_owned()));
        write_fake(
            &bin.join("docker"),
            "docker",
            &self.log(),
            &self.env_log(),
            &docker,
        );
        write_fake(&bin.join("ufw"), "ufw", &self.log(), &self.env_log(), &ufw);
        // Like the real program, `server up` leaves the Compose file and `.env` in the stack
        // home, and `server down` runs Compose with both: without the directory, the file or
        // the `.env` it fails (a stack home cut partway by a removal cannot be taken down).
        let mut wrapt = self.wrapt_rules.clone();
        wrapt.push(("server up".to_owned(), WRITE_STACK_FILES.to_owned()));
        wrapt.push(("server down".to_owned(), NEEDS_STACK_FILES.to_owned()));
        write_fake(&template, "wrapt", &self.log(), &self.env_log(), &wrapt);
    }

    /// Puts the (fake) `wrapt` program where a started install left it.
    pub fn install_cli(&self) {
        self.write_fakes();
        wrapt_sandbox::home::journal::ensure_dirs(self.home()).unwrap();
        std::fs::copy(
            self.root().join("wrapt-template"),
            self.env.home.join("bin/wrapt"),
        )
        .unwrap();
    }

    pub fn run(&self) {
        self.run_at(NOW);
    }

    pub fn run_at(&self, now: i64) {
        self.write_fakes();
        run_helper(&self.env, now).unwrap();
    }

    /// Every recorded call: the program name, then its arguments.
    pub fn calls(&self) -> Vec<Vec<String>> {
        std::fs::read_to_string(self.log())
            .unwrap_or_default()
            .lines()
            .map(|l| l.split(US).map(str::to_owned).collect())
            .collect()
    }

    /// The calls that change something: without the read-only queries of the capability checks
    /// (`docker info`, `compose version`, the label queries, `ufw status`).
    pub fn steps(&self) -> Vec<Vec<String>> {
        self.calls()
            .into_iter()
            .filter(|c| {
                let query = match c[0].as_str() {
                    "docker" => matches!(
                        c.get(1).map(String::as_str),
                        Some("info" | "compose" | "ps" | "volume")
                    ),
                    "ufw" => c.get(1).map(String::as_str) == Some("status"),
                    _ => false,
                };
                !query
            })
            .collect()
    }

    pub fn call_texts(&self) -> Vec<String> {
        self.calls().iter().map(|c| c.join(" ")).collect()
    }

    pub fn grant_install(&self) -> HomeGrant {
        HomeGrant {
            op: GrantOp::Install,
            grant: new_id(),
            pairing: PAIRING.into(),
            fingerprint: self.fingerprint.clone(),
            server: "srv-1".into(),
            issued_at: NOW - 10,
            expires_at: NOW + 590,
            server_image: Some(server_image()),
            web_image: Some(web_image()),
            tag: Some(TAG.into()),
            domain: Some("wrapt-home.example".into()),
            files_domain: Some("files.wrapt-home.example".into()),
            home_network: Some(true),
            setup_token_sha256: Some(HASH.into()),
            install: None,
        }
    }

    pub fn grant_remove(&self, install: &str) -> HomeGrant {
        HomeGrant {
            op: GrantOp::Remove,
            grant: new_id(),
            pairing: PAIRING.into(),
            fingerprint: self.fingerprint.clone(),
            server: "srv-1".into(),
            issued_at: NOW - 10,
            expires_at: NOW + 590,
            server_image: None,
            web_image: None,
            tag: None,
            domain: None,
            files_domain: None,
            home_network: None,
            setup_token_sha256: None,
            install: Some(install.to_owned()),
        }
    }

    pub fn sign(&self, grant: &HomeGrant) -> SignedGrant {
        sign_grant(&self.wrapt_key, grant)
    }

    /// Writes the spool request of `grant` (signed by Wrapt's key).
    pub fn put_request(&self, grant: &HomeGrant) -> PathBuf {
        self.put_signed(&grant.grant, &self.sign(grant))
    }

    pub fn put_signed(&self, name: &str, signed: &SignedGrant) -> PathBuf {
        let path = self.spool().join(format!("{name}.json"));
        let bytes = SpoolRequest {
            signed: signed.clone(),
        }
        .to_bytes()
        .unwrap();
        std::fs::write(&path, bytes).unwrap();
        path
    }

    /// Journals `grant` as the helper would after step 1 (the crash tests).
    pub fn seed(&self, grant: &HomeGrant, edit: impl FnOnce(&mut InstallRecord)) -> InstallRecord {
        wrapt_sandbox::home::journal::ensure_dirs(self.home()).unwrap();
        let mut record = InstallRecord::accepted(grant, NOW);
        edit(&mut record);
        wrapt_sandbox::home::journal::accept(self.home(), grant, &record).unwrap();
        record
    }

    /// Writes the agent's entry of `grant` (as the agent keeps it in its state directory), with
    /// the mark that Wrapt left the machine when `left_at` is set (OV4g4).
    pub fn seed_agent_entry(&self, grant: &HomeGrant, left_at: Option<i64>) {
        let dir = self.env.state.join("home/installs");
        std::fs::create_dir_all(&dir).unwrap();
        let mut entry = serde_json::json!({
            "grant": grant.grant,
            "op": grant.op,
            "domain": grant.domain,
            "valid_until": NOW + 600,
            "signed": self.sign(grant),
            "state": "handed",
            "accepted_at": NOW,
            "commit_forwarded": true,
        });
        if let Some(at) = left_at {
            entry["left_at"] = serde_json::json!(at);
        }
        std::fs::write(
            dir.join(format!("{}.json", grant.grant)),
            serde_json::to_vec(&entry).unwrap(),
        )
        .unwrap();
    }

    /// A machine Wrapt left (OV4g4): a ready install G that owns the running stack (marker,
    /// firewall rule, containers up, ports listening) and whose agent entry carries the mark.
    /// The fake `wrapt server down` records G's journal entry as it is at that moment
    /// (`claim.snapshot`), stops the containers and frees the ports; it exits non-zero when
    /// `down_fails`. Call before the first run: the fakes are copied into the helper's `bin`.
    pub fn left_stack(&mut self, down_fails: bool) -> HomeGrant {
        let root = self.root().to_path_buf();
        let g = self.grant_install();
        std::fs::write(root.join("up"), "").unwrap();
        self.set_listening(443);
        self.docker_rules.push((
            "ps -a -q --filter label=com.docker.compose.project=wrapt-home".into(),
            format!("[ -e '{}' ] && echo c1", root.join("up").display()),
        ));
        let record = wrapt_sandbox::home::journal::record_path(self.home(), &g.grant).unwrap();
        let mut down = format!(
            "{NEEDS_STACK_FILES}; cp '{}' '{}'; ",
            record.display(),
            root.join("claim.snapshot").display()
        );
        if down_fails {
            down.push_str("exit 1");
        } else {
            down.push_str(&format!(
                "rm -f '{}'; printf 'sl\\n' > '{}'",
                root.join("up").display(),
                root.join("tcp").display()
            ));
        }
        self.wrapt_rules.push(("server down".into(), down));
        self.install_cli();
        self.seed(&g, |r| {
            r.state = wrapt_runner_link::agent::InstallState::Ready;
            r.stack_started = true;
            r.ufw_added = true;
        });
        let stack = self.home().join("server");
        std::fs::create_dir_all(&stack).unwrap();
        std::fs::write(stack.join(format!("install-{}", g.grant)), &g.grant).unwrap();
        self.write_stack_files();
        self.seed_agent_entry(&g, Some(NOW));
        g
    }

    /// The Compose file and `.env` a started stack leaves in the stack home.
    pub fn write_stack_files(&self) {
        let stack = self.home().join("server");
        std::fs::create_dir_all(&stack).unwrap();
        std::fs::write(stack.join(COMPOSE_FILE), "").unwrap();
        std::fs::write(stack.join(".env"), "").unwrap();
    }

    pub fn record(&self, grant: &str) -> Option<InstallRecord> {
        wrapt_sandbox::home::journal::read_record(self.home(), grant)
    }

    pub fn records(&self) -> Vec<InstallRecord> {
        wrapt_sandbox::home::journal::list_records(self.home())
    }

    /// Nothing the machine shows or records contains the setup hash, except its 0600 file.
    pub fn assert_no_hash_leak(&self) {
        let mut texts = vec![
            std::fs::read_to_string(self.log()).unwrap_or_default(),
            std::fs::read_to_string(self.env_log()).unwrap_or_default(),
        ];
        for record in self.records() {
            texts.push(serde_json::to_string(&record.status()).unwrap());
        }
        let installs = wrapt_sandbox::home::journal::installs_dir(self.home());
        for entry in std::fs::read_dir(installs).into_iter().flatten().flatten() {
            if entry.path().extension().is_some_and(|x| x == "json") {
                texts.push(std::fs::read_to_string(entry.path()).unwrap());
            }
        }
        for text in texts {
            assert!(!text.contains(HASH), "the setup hash leaked: {text}");
        }
    }

    pub fn assert_never_names_workplace(&self) {
        for text in self.call_texts() {
            assert!(!text.contains("workplace"), "named another project: {text}");
        }
        assert!(
            !std::fs::read_to_string(self.env_log())
                .unwrap_or_default()
                .contains("workplace")
        );
    }

    pub fn set_listening(&self, port: u16) {
        let line = format!(
            "   0: 00000000:{port:04X} 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 1\n"
        );
        let path = &self.env.proc_tcp[0];
        let mut text = std::fs::read_to_string(path).unwrap();
        text.push_str(&line);
        std::fs::write(path, text).unwrap();
    }
}

fn new_id() -> String {
    static NEXT: AtomicU32 = AtomicU32::new(1);
    format!(
        "0194a6c0-0000-7000-8000-{:012x}",
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

fn write_fake(path: &Path, name: &str, log: &Path, env_log: &Path, rules: &[(String, String)]) {
    let mut script = format!(
        "#!/bin/sh\nprintf '%s' '{name}' >> '{log}'\nfor a in \"$@\"; do printf '\\037%s' \"$a\" >> '{log}'; done\nprintf '\\n' >> '{log}'\n{{ echo '--- {name}'; env; }} >> '{env_log}'\ncase \"$*\" in\n",
        log = log.display(),
        env_log = env_log.display(),
    );
    for (pattern, action) in rules {
        script.push_str(&format!("'{pattern}'*) {action} ;;\n"));
    }
    script.push_str("esac\nexit 0\n");
    std::fs::write(path, script).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// A loopback server answering every request with the status in `code`.
fn serve_health(code: Arc<AtomicU16>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/api/health/ready", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut buf = [0_u8; 512];
            let _ = stream.read(&mut buf);
            let status = code.load(Ordering::Relaxed);
            let _ = stream.write_all(
                format!("HTTP/1.1 {status} X\r\ncontent-length: 0\r\nconnection: close\r\n\r\n")
                    .as_bytes(),
            );
        }
    });
    url
}

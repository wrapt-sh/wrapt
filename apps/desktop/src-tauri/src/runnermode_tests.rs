use std::collections::VecDeque;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use super::*;
use crate::localserver::BoxFuture;
use crate::start::Platform;

const IMAGE: &str = "registry.example/wrapt-thread@sha256:0123456789012345678901234567890123456789012345678901234567890123";
const LIMA: &str = "/opt/homebrew/bin/limactl";
const PKEXEC: &str = "/usr/bin/pkexec";
const UBUNTU: &str = "NAME=\"Ubuntu\"\nVERSION_ID=\"24.04\"\nID=ubuntu\nID_LIKE=debian\n";

fn facts<'a>(platform: Platform) -> Facts<'a> {
    Facts {
        platform,
        arch: "aarch64",
        thread_image: Some(IMAGE),
        resources: true,
        limactl: true,
        pkexec: true,
        os_release: Some(UBUNTU),
    }
}

// --- gating ---

#[test]
fn a_ready_mac_and_a_ready_linux_computer_may_start_a_runner() {
    assert_eq!(gate(&facts(Platform::Mac)), Availability::Ready);
    assert_eq!(gate(&facts(Platform::Linux)), Availability::Ready);
}

#[test]
fn windows_never_runs_a_runner() {
    assert_eq!(gate(&facts(Platform::Windows)), Availability::Windows);
}

#[test]
fn no_stamped_image_means_not_available_and_nothing_starts() {
    for platform in [Platform::Mac, Platform::Linux] {
        let mut f = facts(platform);
        f.thread_image = None;
        assert_eq!(gate(&f), Availability::Unavailable);
        // A malformed reference is no digest either.
        for bad in [
            "",
            "image:latest",
            "image@sha256:abc",
            "image@sha256:XYZ",
            "a b@sha256:0123456789012345678901234567890123456789012345678901234567890123",
        ] {
            f.thread_image = Some(bad);
            assert_eq!(gate(&f), Availability::Unavailable, "{bad}");
        }
        // No bundled runner files: the same card.
        let mut f = facts(platform);
        f.resources = false;
        assert_eq!(gate(&f), Availability::Unavailable);
    }
    assert!(valid_thread_image(IMAGE));
}

#[test]
fn a_mac_needs_limactl_and_an_image_for_its_architecture() {
    let mut f = facts(Platform::Mac);
    f.limactl = false;
    assert_eq!(gate(&f), Availability::NoLima);
    let mut f = facts(Platform::Mac);
    f.arch = "x86_64";
    assert_eq!(gate(&f), Availability::Unavailable);
    // The missing image comes before the missing Lima: nothing could start anyway.
    f.limactl = false;
    assert_eq!(gate(&f), Availability::Unavailable);
}

#[test]
fn linux_needs_pkexec_and_ubuntu_2404() {
    let mut f = facts(Platform::Linux);
    f.pkexec = false;
    assert_eq!(gate(&f), Availability::NoPkexec);
    let mut f = facts(Platform::Linux);
    f.os_release = Some("ID=debian\nVERSION_ID=\"12\"\n");
    assert_eq!(gate(&f), Availability::NotUbuntu);
    f.os_release = Some("ID=ubuntu\nVERSION_ID=\"22.04\"\n");
    assert_eq!(gate(&f), Availability::NotUbuntu);
    f.os_release = None;
    assert_eq!(gate(&f), Availability::NotUbuntu);
    // Not Ubuntu is reported before the missing pkexec.
    f.pkexec = false;
    assert_eq!(gate(&f), Availability::NotUbuntu);
    // Linux does not need limactl.
    let mut f = facts(Platform::Linux);
    f.limactl = false;
    assert_eq!(gate(&f), Availability::Ready);
}

#[test]
fn os_release_is_read_with_or_without_quotes() {
    assert!(ubuntu_2404("ID=ubuntu\nVERSION_ID=24.04\n"));
    assert!(ubuntu_2404("ID=\"ubuntu\"\nVERSION_ID='24.04'\n"));
    assert!(!ubuntu_2404("ID=ubuntu\n"));
    assert!(!ubuntu_2404("ID=ubuntu\nVERSION_ID=\"24.10\"\n"));
    assert!(!ubuntu_2404(
        "ID=pop\nID_LIKE=ubuntu\nVERSION_ID=\"24.04\"\n"
    ));
}

// --- the status the runner agent reports ---

#[test]
fn the_status_is_read_in_every_state() {
    let s = parse_status(
        "{\"state\":\"unpaired\",\"fingerprint\":\"SHA256:abc\",\"code\":\"ABCDE-FGHIJ\",\"code_expires_at\":\"2026-12-04T10:10:00Z\"}",
    )
    .unwrap();
    assert_eq!(s.pairing, Pairing::Unpaired);
    assert_eq!(s.fingerprint.as_deref(), Some("SHA256:abc"));
    assert_eq!(s.code.as_deref(), Some("ABCDE-FGHIJ"));
    assert_eq!(s.expires_at.as_deref(), Some("2026-12-04T10:10:00Z"));
    let s = parse_status("{\"state\":\"unpaired\"}").unwrap();
    assert_eq!((s.code, s.fingerprint, s.expires_at), (None, None, None));
    let s = parse_status(
        "{\"state\":\"waiting for confirmation\",\"fingerprint\":\"SHA256:abc\",\"core_url\":\"https://work.example\"}",
    )
    .unwrap();
    assert_eq!(s.pairing, Pairing::WaitingConfirmation);
    assert_eq!(s.core_url.as_deref(), Some("https://work.example"));
    let s = parse_status(
        "{\"state\":\"paired\",\"fingerprint\":\"SHA256:abc\",\"core_url\":\"https://work.example\",\"profile\":\"docker\"}",
    )
    .unwrap();
    assert_eq!(s.pairing, Pairing::Paired);
    assert_eq!(s.profile.as_deref(), Some("docker"));
}

#[test]
fn a_status_with_a_warning_line_before_it_is_read_and_garbage_is_not() {
    let s = parse_status("WARN[0001] something\n{\"state\":\"paired\"}\n").unwrap();
    assert_eq!(s.pairing, Pairing::Paired);
    for bad in [
        "",
        "not json",
        "{}",
        "{\"state\":\"flying\"}",
        "{\"state\":3}",
        "[1]",
        "{\"state\":\"unpaired\",\"code\":5}",
        "{\"state\":\"unpaired\",\"fingerprint\":\"a\\nb\"}",
    ] {
        assert!(parse_status(bad).is_none(), "{bad}");
    }
    // A value that is far too long is not shown.
    let long = "x".repeat(500);
    assert!(parse_status(&format!("{{\"state\":\"unpaired\",\"code\":\"{long}\"}}")).is_none());
}

// --- the address of this computer ---

fn iface(name: &str, a: u8, b: u8, c: u8, d: u8) -> Iface {
    Iface {
        name: name.into(),
        addr: Ipv4Addr::new(a, b, c, d),
    }
}

#[test]
fn the_address_is_the_first_non_loopback_ipv4() {
    assert_eq!(
        pick_address(&[
            iface("lo0", 127, 0, 0, 1),
            iface("en0", 192, 168, 1, 24),
            iface("en1", 10, 0, 0, 5)
        ])
        .as_deref(),
        Some("192.168.1.24")
    );
    assert_eq!(pick_address(&[]), None);
    assert_eq!(pick_address(&[iface("lo", 127, 0, 0, 1)]), None);
    // Link-local, unspecified and virtual bridges are not an address Wrapt can dial.
    assert_eq!(
        pick_address(&[
            iface("en5", 169, 254, 3, 4),
            iface("bridge100", 192, 168, 64, 1),
            iface("docker0", 172, 17, 0, 1),
            iface("utun3", 100, 64, 0, 2),
            iface("en0", 10, 1, 2, 3),
        ])
        .as_deref(),
        Some("10.1.2.3")
    );
}

#[test]
fn the_interface_lists_of_ifconfig_and_ip_are_parsed() {
    let ifconfig = "lo0: flags=8049<UP,LOOPBACK,RUNNING,MULTICAST> mtu 16384\n\tinet 127.0.0.1 netmask 0xff000000\n\tinet6 ::1 prefixlen 128\nen0: flags=8863<UP,BROADCAST> mtu 1500\n\tether aa:bb:cc:dd:ee:ff\n\tinet6 fe80::1%en0 prefixlen 64\n\tinet 192.168.1.24 netmask 0xffffff00 broadcast 192.168.1.255\n";
    assert_eq!(
        parse_ifconfig(ifconfig),
        vec![iface("lo0", 127, 0, 0, 1), iface("en0", 192, 168, 1, 24)]
    );
    let ip = "1: lo    inet 127.0.0.1/8 scope host lo\\       valid_lft forever\n2: enp3s0    inet 192.168.1.50/24 brd 192.168.1.255 scope global enp3s0\\       valid_lft forever\n";
    assert_eq!(
        parse_ip_addr(ip),
        vec![iface("lo", 127, 0, 0, 1), iface("enp3s0", 192, 168, 1, 50)]
    );
    assert_eq!(parse_ifconfig("garbage"), vec![]);
    assert_eq!(parse_ip_addr("garbage"), vec![]);
}

// --- the fake machine ---

#[derive(Clone)]
struct Fake(std::sync::Arc<Shared>);

struct Shared {
    lines: Mutex<Vec<String>>,
    script: Mutex<VecDeque<(String, Output)>>,
    standing: Mutex<Vec<(String, Output)>>,
    lima: Mutex<Option<PathBuf>>,
    pkexec: Mutex<Option<PathBuf>>,
    os: Mutex<Option<String>>,
    installed: std::sync::atomic::AtomicBool,
    ifaces: Mutex<Vec<Iface>>,
    templates: Mutex<Vec<String>>,
}

impl Fake {
    fn new() -> Self {
        Self(std::sync::Arc::new(Shared {
            lines: Mutex::new(Vec::new()),
            script: Mutex::new(VecDeque::new()),
            standing: Mutex::new(Vec::new()),
            lima: Mutex::new(Some(PathBuf::from(LIMA))),
            pkexec: Mutex::new(Some(PathBuf::from(PKEXEC))),
            os: Mutex::new(Some(UBUNTU.to_owned())),
            installed: std::sync::atomic::AtomicBool::new(false),
            ifaces: Mutex::new(vec![
                iface("lo0", 127, 0, 0, 1),
                iface("en0", 192, 168, 1, 24),
            ]),
            templates: Mutex::new(Vec::new()),
        }))
    }
    /// The next command whose line contains `key` answers with `out`, once.
    fn once(&self, key: &str, out: Output) {
        self.0
            .script
            .lock()
            .unwrap()
            .push_back((key.to_owned(), out));
    }
    /// Every command whose line contains `key` answers with `out` (unless a `once` is first).
    fn always(&self, key: &str, out: Output) {
        let mut standing = self.0.standing.lock().unwrap();
        standing.retain(|(k, _)| k != key);
        standing.push((key.to_owned(), out));
    }
    fn lines(&self) -> Vec<String> {
        self.0.lines.lock().unwrap().clone()
    }
    fn clear(&self) {
        self.0.lines.lock().unwrap().clear();
    }
}

impl Commands for Fake {
    fn limactl(&self) -> Option<PathBuf> {
        self.0.lima.lock().unwrap().clone()
    }
    fn pkexec(&self) -> Option<PathBuf> {
        self.0.pkexec.lock().unwrap().clone()
    }
    fn os_release(&self) -> Option<String> {
        self.0.os.lock().unwrap().clone()
    }
    fn runner_installed(&self) -> bool {
        self.0.installed.load(std::sync::atomic::Ordering::SeqCst)
    }
    fn run<'a>(&'a self, cmd: &'a Cmd, _timeout: Duration) -> BoxFuture<'a, Output> {
        let mut parts = vec![cmd.program.to_string_lossy().into_owned()];
        parts.extend(cmd.args.iter().cloned());
        let line = parts.join(" ");
        self.0.lines.lock().unwrap().push(line.clone());
        let scripted = {
            let mut script = self.0.script.lock().unwrap();
            script
                .iter()
                .position(|(k, _)| line.contains(k.as_str()))
                .and_then(|i| script.remove(i))
                .map(|(_, o)| o)
        };
        let out = scripted
            .or_else(|| {
                self.0
                    .standing
                    .lock()
                    .unwrap()
                    .iter()
                    .find(|(k, _)| line.contains(k.as_str()))
                    .map(|(_, o)| o.clone())
            })
            .unwrap_or_else(|| Output::ok(""));
        Box::pin(async move { out })
    }
    fn write_template(&self, text: &str) -> std::io::Result<PathBuf> {
        self.0.templates.lock().unwrap().push(text.to_owned());
        Ok(PathBuf::from("/data/runner/wrapt-runner.yaml"))
    }
    fn interfaces(&self) -> BoxFuture<'_, Vec<Iface>> {
        let list = self.0.ifaces.lock().unwrap().clone();
        Box::pin(async move { list })
    }
    fn pause(&self, _d: Duration) -> BoxFuture<'_, ()> {
        Box::pin(async {})
    }
}

fn config(platform: Platform) -> Config {
    Config {
        platform,
        arch: "aarch64".into(),
        thread_image: Some(IMAGE.into()),
        resources: Some(PathBuf::from("/res/runner")),
    }
}

fn runner(platform: Platform) -> (Runner<Fake>, Fake) {
    let fake = Fake::new();
    (Runner::new(fake.clone(), config(platform)), fake)
}

const UNPAIRED: &str = "{\"state\":\"unpaired\",\"fingerprint\":\"SHA256:abc\"}";
const WITH_CODE: &str = "{\"state\":\"unpaired\",\"fingerprint\":\"SHA256:abc\",\"code\":\"ABCDE-FGHIJ\",\"code_expires_at\":\"2026-12-04T10:10:00Z\"}";
const PAIRED: &str = "{\"state\":\"paired\",\"fingerprint\":\"SHA256:abc\",\"core_url\":\"https://work.example\",\"profile\":\"docker\"}";
const PENDING: &str = "{\"state\":\"waiting for confirmation\",\"fingerprint\":\"SHA256:abc\",\"core_url\":\"https://work.example\"}";
const VM_STOPPED: &str = "{\"name\":\"wrapt-runner\",\"status\":\"Stopped\"}";
const VM_RUNNING: &str = "{\"name\":\"wrapt-runner\",\"status\":\"Running\"}";

fn status_line() -> String {
    format!(
        "{LIMA} shell --workdir / wrapt-runner sudo /usr/local/bin/wrapt-sandbox runner status --json"
    )
}

async fn prepare(r: &Runner<Fake>) {
    assert!(r.begin());
    r.run().await;
}

// --- the Mac: the steps ---

#[tokio::test]
async fn a_new_mac_runner_runs_the_three_steps_with_these_exact_commands() {
    let (r, fake) = runner(Platform::Mac);
    fake.once("runner status", Output::ok(WITH_CODE));
    prepare(&r).await;
    assert_eq!(
        fake.lines(),
        [
            format!("{LIMA} list --json"),
            format!("{LIMA} start --name wrapt-runner --tty=false /data/runner/wrapt-runner.yaml"),
            format!("{LIMA} copy /res/runner/wrapt-sandbox wrapt-runner:/tmp/wrapt-sandbox"),
            format!("{LIMA} copy /res/runner/wrapt-install.sh wrapt-runner:/tmp/wrapt-install.sh"),
            format!(
                "{LIMA} shell --workdir / wrapt-runner sudo bash /tmp/wrapt-install.sh --runner --kind docker --sandbox-binary /tmp/wrapt-sandbox --thread-image {IMAGE}"
            ),
            status_line(),
        ]
    );
    // The generated template is the one of the lima module, with the pinned image.
    let templates = fake.0.templates.lock().unwrap().clone();
    assert_eq!(templates.len(), 1);
    assert_eq!(
        templates[0],
        crate::lima::template(&crate::lima::image_for("aarch64").unwrap())
    );
    // Done: the page shows the ready note, then the pair screen.
    fake.clear();
    fake.always(" list ", Output::ok(VM_RUNNING));
    fake.always("runner status", Output::ok(WITH_CODE));
    let v = r.view(false).await;
    assert_eq!(v.state, "pair");
    assert!(v.prepared);
    assert_eq!(v.code.as_deref(), Some("ABCDE-FGHIJ"));
    assert_eq!(v.fingerprint.as_deref(), Some("SHA256:abc"));
    assert_eq!(v.expires_at.as_deref(), Some("2026-12-04T10:10:00Z"));
    assert_eq!(v.address.as_deref(), Some("192.168.1.24"));
    assert_eq!(v.port, 8097);
    assert!(v.can_stop && v.can_remove && v.auto_refresh);
    assert_eq!(v.availability, Availability::Ready);
}

#[tokio::test]
async fn a_stopped_vm_is_started_and_not_installed_again_when_the_runner_answers() {
    let (r, fake) = runner(Platform::Mac);
    fake.once(" list ", Output::ok(VM_STOPPED));
    fake.always("runner status", Output::ok(WITH_CODE));
    prepare(&r).await;
    assert_eq!(
        fake.lines(),
        [
            format!("{LIMA} list --json"),
            format!("{LIMA} start --tty=false wrapt-runner"),
            status_line(),
            status_line(),
        ]
    );
    assert!(
        fake.0.templates.lock().unwrap().is_empty(),
        "no template for an existing VM"
    );
}

#[tokio::test]
async fn an_existing_vm_whose_runner_does_not_answer_is_installed() {
    let (r, fake) = runner(Platform::Mac);
    fake.once(" list ", Output::ok(VM_RUNNING));
    fake.once("runner status", Output::fail(1, "no such file"));
    fake.always("runner status", Output::ok(WITH_CODE));
    prepare(&r).await;
    let lines = fake.lines();
    assert_eq!(lines.len(), 6, "{lines:?}");
    assert!(lines[2].contains("copy /res/runner/wrapt-sandbox"));
    assert!(lines[4].contains("wrapt-install.sh --runner --kind docker"));
}

#[tokio::test]
async fn the_third_step_reads_the_status_until_it_has_a_code() {
    let (r, fake) = runner(Platform::Mac);
    fake.once("runner status", Output::ok(UNPAIRED));
    fake.once("runner status", Output::ok(UNPAIRED));
    fake.once("runner status", Output::ok(WITH_CODE));
    prepare(&r).await;
    let statuses = fake
        .lines()
        .iter()
        .filter(|l| l.contains("runner status"))
        .count();
    assert_eq!(statuses, 3);
    let v = r.view(false).await;
    assert!(v.prepared);
    assert!(!v.failed);
}

#[tokio::test]
async fn a_paired_runner_ends_the_third_step_at_once() {
    let (r, fake) = runner(Platform::Mac);
    fake.once("runner status", Output::ok(PAIRED));
    prepare(&r).await;
    assert_eq!(
        fake.lines()
            .iter()
            .filter(|l| l.contains("runner status"))
            .count(),
        1
    );
}

#[tokio::test]
async fn the_status_poll_is_bounded_and_ends_without_a_code_but_without_an_error() {
    let (r, fake) = runner(Platform::Mac);
    fake.always("runner status", Output::ok(UNPAIRED));
    prepare(&r).await;
    let n = fake
        .lines()
        .iter()
        .filter(|l| l.contains("runner status"))
        .count();
    assert!((2..=60).contains(&n), "{n}");
    fake.clear();
    fake.always(" list ", Output::ok(VM_RUNNING));
    let v = r.view(false).await;
    assert_eq!(v.state, "pair");
    assert_eq!(v.code, None);
}

#[tokio::test]
async fn a_failed_step_stops_and_shows_its_error_and_nothing_after_it_runs() {
    let (r, fake) = runner(Platform::Mac);
    fake.once(
        "start --name",
        Output::fail(1, "boom\nvz: could not start the machine\n"),
    );
    prepare(&r).await;
    assert_eq!(fake.lines().len(), 2, "{:?}", fake.lines());
    let v = r.view(false).await;
    assert_eq!(v.state, "preparing");
    assert!(v.failed);
    assert_eq!(v.step, 1);
    assert_eq!(
        v.error.as_deref(),
        Some("The virtual machine could not be created.")
    );
    assert_eq!(v.detail.as_deref(), Some("vz: could not start the machine"));
    assert_eq!(
        v.steps,
        [
            "Creating the virtual machine",
            "Installing the runner",
            "Starting the runner"
        ]
    );
    // Reading the view while it is failed runs nothing.
    assert_eq!(fake.lines().len(), 2);

    // Failing at the install: the status step never runs.
    let (r, fake) = runner(Platform::Mac);
    fake.once(
        "--runner --kind docker",
        Output::fail(1, "the installer failed"),
    );
    prepare(&r).await;
    let lines = fake.lines();
    assert_eq!(lines.len(), 5, "{lines:?}");
    assert!(!lines.iter().any(|l| l.contains("runner status")));
    let v = r.view(false).await;
    assert_eq!((v.step, v.failed), (2, true));
    assert_eq!(
        v.error.as_deref(),
        Some("The runner could not be installed.")
    );

    // And a failed copy stops before the install.
    let (r, fake) = runner(Platform::Mac);
    fake.once(
        "copy /res/runner/wrapt-sandbox",
        Output::fail(1, "no space"),
    );
    prepare(&r).await;
    assert!(!fake.lines().iter().any(|l| l.contains("--kind")));
    assert_eq!(r.view(false).await.step, 2);
}

#[tokio::test]
async fn a_status_that_cannot_be_read_fails_the_third_step() {
    let (r, fake) = runner(Platform::Mac);
    fake.always("runner status", Output::ok("not json at all"));
    prepare(&r).await;
    let v = r.view(false).await;
    assert_eq!((v.step, v.failed), (3, true));
    assert_eq!(v.error.as_deref(), Some("Cannot read the runner's state"));
}

#[tokio::test]
async fn trying_again_after_a_failure_runs_the_steps_again() {
    let (r, fake) = runner(Platform::Mac);
    fake.once("start --name", Output::fail(1, "x"));
    prepare(&r).await;
    assert!(r.view(false).await.failed);
    fake.clear();
    fake.once("runner status", Output::ok(WITH_CODE));
    assert!(r.begin(), "a failed preparation can be tried again");
    r.run().await;
    assert!(fake.lines().len() >= 6);
    assert!(!r.view(false).await.failed);
}

#[tokio::test]
async fn only_one_preparation_runs_at_a_time() {
    let (r, _fake) = runner(Platform::Mac);
    assert!(r.begin());
    assert!(!r.begin());
    let v = r.view(false).await;
    assert_eq!((v.state, v.step, v.failed), ("preparing", 1, false));
}

// --- the Mac: what is read, stopped, started and removed ---

#[tokio::test]
async fn the_mac_view_reads_the_vm_and_the_runner() {
    let (r, fake) = runner(Platform::Mac);
    // No VM.
    let v = r.view(false).await;
    assert_eq!(v.state, "none");
    assert_eq!(fake.lines(), [format!("{LIMA} list --json")]);
    // A stopped VM reads nothing more.
    fake.clear();
    fake.always(" list ", Output::ok(VM_STOPPED));
    let v = r.view(false).await;
    assert_eq!(v.state, "stopped");
    assert!(v.can_remove && !v.can_stop);
    assert_eq!(fake.lines().len(), 1);
    // A running VM: each state of the runner.
    fake.always(" list ", Output::ok(VM_RUNNING));
    for (answer, state) in [
        (UNPAIRED, "pair"),
        (WITH_CODE, "pair"),
        (PENDING, "pending"),
        (PAIRED, "paired"),
    ] {
        fake.always("runner status", Output::ok(answer));
        let v = r.view(false).await;
        assert_eq!(v.state, state, "{answer}");
        assert_eq!(v.fingerprint.as_deref(), Some("SHA256:abc"));
        assert!(!v.prepared);
    }
    let v = r.view(false).await;
    assert_eq!(v.core_url.as_deref(), Some("https://work.example"));
    assert_eq!(v.profile.as_deref(), Some("docker"));
    // A malformed answer.
    fake.always("runner status", Output::ok("???"));
    let v = r.view(false).await;
    assert_eq!(v.state, "unreadable");
    assert_eq!(v.error.as_deref(), Some("Cannot read the runner's state"));
    // A failed answer is no state either.
    fake.always("runner status", Output::fail(1, "ssh: connection refused"));
    assert_eq!(r.view(false).await.state, "unreadable");
}

#[tokio::test]
async fn the_address_falls_back_to_none_when_no_interface_has_one() {
    let (r, fake) = runner(Platform::Mac);
    fake.0.ifaces.lock().unwrap().clear();
    fake.always(" list ", Output::ok(VM_RUNNING));
    fake.always("runner status", Output::ok(WITH_CODE));
    let v = r.view(false).await;
    assert_eq!(v.address, None);
    assert_eq!(v.state, "pair");
}

#[tokio::test]
async fn stop_start_and_remove_use_these_commands() {
    let (r, fake) = runner(Platform::Mac);
    r.stop().await.unwrap();
    assert_eq!(fake.lines(), [format!("{LIMA} stop wrapt-runner")]);
    fake.clear();
    fake.always(" list ", Output::ok(VM_STOPPED));
    prepare(&r).await; // "Start runner" is a preparation of the existing VM
    assert_eq!(
        fake.lines()[..2],
        [
            format!("{LIMA} list --json"),
            format!("{LIMA} start --tty=false wrapt-runner")
        ]
    );
    fake.clear();
    r.remove().await.unwrap();
    assert_eq!(
        fake.lines(),
        [format!("{LIMA} delete --force wrapt-runner")]
    );
    // A failing stop is an error, and the runner is not reported as stopped.
    fake.clear();
    fake.once("stop", Output::fail(1, "x"));
    assert!(r.stop().await.is_err());
    fake.once("delete", Output::fail(1, "x"));
    assert!(r.remove().await.is_err());
}

#[tokio::test]
async fn the_start_card_follows_the_runner_that_exists() {
    let (r, fake) = runner(Platform::Mac);
    r.refresh_exists().await;
    assert_eq!(
        r.cached(),
        Cache {
            exists: false,
            state: None
        }
    );
    fake.always(" list ", Output::ok(VM_STOPPED));
    r.refresh_exists().await;
    assert_eq!(
        r.cached(),
        Cache {
            exists: true,
            state: Some("stopped")
        }
    );
    fake.always(" list ", Output::ok(VM_RUNNING));
    fake.always("runner status", Output::ok(PAIRED));
    r.refresh_exists().await;
    assert_eq!(
        r.cached(),
        Cache {
            exists: true,
            state: Some("paired")
        }
    );
    fake.always("runner status", Output::ok(PENDING));
    r.refresh_exists().await;
    assert_eq!(r.cached().state, Some("pending"));
    // Preparing shows as such.
    assert!(r.begin());
    r.refresh_exists().await;
    assert_eq!(r.cached().state, Some("preparing"));
    // An unavailable runner has no card state.
    let fake = Fake::new();
    let mut c = config(Platform::Mac);
    c.thread_image = None;
    let r = Runner::new(fake.clone(), c);
    r.refresh_exists().await;
    assert!(
        fake.lines().is_empty(),
        "nothing is read when it is not available"
    );
    assert_eq!(
        r.cached(),
        Cache {
            exists: false,
            state: None
        }
    );
}

// --- Linux ---

#[tokio::test]
async fn linux_runs_the_installer_through_pkexec_and_reads_the_status_through_it() {
    let (r, fake) = runner(Platform::Linux);
    fake.once("runner status", Output::ok(WITH_CODE));
    prepare(&r).await;
    assert_eq!(
        fake.lines(),
        [
            format!(
                "{PKEXEC} /res/runner/wrapt-install.sh --runner --kind docker --sandbox-binary /res/runner/wrapt-sandbox --thread-image {IMAGE}"
            ),
            format!("{PKEXEC} /usr/local/bin/wrapt-sandbox runner status --json"),
        ]
    );
    // No Lima anywhere on Linux.
    assert!(!fake.lines().iter().any(|l| l.contains("limactl")));
    // The view shows what the install reported; no further prompt.
    fake.clear();
    let v = r.view(false).await;
    assert!(fake.lines().is_empty());
    assert_eq!(v.state, "pair");
    assert!(v.prepared);
    assert_eq!(v.code.as_deref(), Some("ABCDE-FGHIJ"));
    assert!(!v.auto_refresh && !v.can_stop && !v.can_remove);
    assert_eq!(v.steps, ["Installing the runner", "Starting the runner"]);
    // "Refresh" asks the runner again.
    fake.once("runner status", Output::ok(PENDING));
    let v = r.view(true).await;
    assert_eq!(fake.lines().len(), 1);
    assert_eq!(v.state, "pending");
}

#[tokio::test]
async fn a_dismissed_administrator_prompt_is_said_so() {
    for code in [126, 127] {
        let (r, fake) = runner(Platform::Linux);
        fake.once("--kind docker", Output::fail(code, ""));
        prepare(&r).await;
        let v = r.view(false).await;
        assert!(v.failed, "{code}");
        assert_eq!(v.step, 1);
        assert_eq!(
            v.error.as_deref(),
            Some("The administrator prompt was closed or refused. Try again.")
        );
        assert_eq!(fake.lines().len(), 1);
    }
    // A failing install on Linux is the install error.
    let (r, fake) = runner(Platform::Linux);
    fake.once("--kind docker", Output::fail(1, "error: nothing"));
    prepare(&r).await;
    assert_eq!(
        r.view(false).await.error.as_deref(),
        Some("The runner could not be installed.")
    );
}

#[tokio::test]
async fn linux_knows_an_installed_runner_and_shows_only_its_state() {
    let (r, fake) = runner(Platform::Linux);
    assert_eq!(r.view(false).await.state, "none");
    r.refresh_exists().await;
    assert_eq!(
        r.cached(),
        Cache {
            exists: false,
            state: None
        }
    );
    fake.0
        .installed
        .store(true, std::sync::atomic::Ordering::SeqCst);
    r.refresh_exists().await;
    assert!(r.cached().exists);
    assert!(
        fake.lines().is_empty(),
        "no administrator prompt to find out that it exists"
    );
    // Opened later (no status yet): its state is not known until "Refresh".
    let v = r.view(false).await;
    assert_eq!(v.state, "unknown");
    assert!(fake.lines().is_empty());
    fake.once("runner status", Output::ok(PAIRED));
    let v = r.view(true).await;
    assert_eq!(v.state, "paired");
    assert!(!v.can_stop && !v.can_remove);
    // Stop and remove are not offered on Linux: nothing is run.
    fake.clear();
    assert_eq!(r.stop().await, Err(RunnerError::Unsupported));
    assert_eq!(r.remove().await, Err(RunnerError::Unsupported));
    assert!(fake.lines().is_empty());
}

// --- nothing starts when it is not available ---

#[tokio::test]
async fn nothing_runs_when_the_runner_is_not_available() {
    let cases = [
        (Platform::Mac, Availability::Unavailable),
        (Platform::Linux, Availability::Unavailable),
        (Platform::Windows, Availability::Windows),
    ];
    for (platform, expected) in cases {
        let fake = Fake::new();
        let mut c = config(platform);
        if platform != Platform::Windows {
            c.thread_image = None;
        }
        let r = Runner::new(fake.clone(), c);
        assert!(!r.begin());
        let v = r.view(true).await;
        assert_eq!(v.availability, expected);
        assert_eq!(v.state, "none");
        assert_eq!(r.stop().await, Err(RunnerError::NotAvailable));
        assert_eq!(r.remove().await, Err(RunnerError::NotAvailable));
        assert!(fake.lines().is_empty(), "{platform:?}");
    }
}

#[tokio::test]
async fn no_lima_is_looked_up_again_on_every_read() {
    let (r, fake) = runner(Platform::Mac);
    *fake.0.lima.lock().unwrap() = None;
    let v = r.view(false).await;
    assert_eq!(v.availability, Availability::NoLima);
    assert_eq!(v.state, "none");
    assert!(!r.begin());
    // "Try again" after installing Lima.
    *fake.0.lima.lock().unwrap() = Some(PathBuf::from(LIMA));
    fake.always(" list ", Output::ok(""));
    assert_eq!(r.view(false).await.availability, Availability::Ready);
    // Linux without pkexec or on another distribution.
    let (r, fake) = runner(Platform::Linux);
    *fake.0.pkexec.lock().unwrap() = None;
    assert_eq!(r.view(false).await.availability, Availability::NoPkexec);
    *fake.0.pkexec.lock().unwrap() = Some(PathBuf::from(PKEXEC));
    *fake.0.os.lock().unwrap() = Some("ID=fedora\n".into());
    assert_eq!(r.view(false).await.availability, Availability::NotUbuntu);
    assert!(!r.begin());
}

#[tokio::test]
async fn a_host_kind_is_never_produced() {
    for platform in [Platform::Mac, Platform::Linux] {
        let (r, fake) = runner(platform);
        fake.always("runner status", Output::ok(WITH_CODE));
        prepare(&r).await;
        let _ = r.stop().await;
        let _ = r.remove().await;
        let mut seen = 0;
        for line in fake.lines() {
            let words: Vec<&str> = line.split(' ').collect();
            if let Some(at) = words.iter().position(|w| *w == "--kind") {
                seen += 1;
                assert_eq!(words[at + 1], "docker", "{line}");
            }
            assert!(!words.contains(&"host"), "{line}");
            assert!(
                !words.contains(&"lima") || words.iter().any(|w| w.ends_with("limactl")),
                "{line}"
            );
        }
        assert_eq!(seen, 1, "{platform:?}: the installer ran once");
    }
    assert_eq!(crate::lima::RUNNER_KIND, "docker");
}

#[test]
fn the_stamped_image_is_validated_and_a_development_build_has_none() {
    // `option_env!` of the build: unset here (and in every build until a release stamps one).
    assert_eq!(stamped_image(None), None);
    assert_eq!(stamped_image(Some("")), None);
    assert_eq!(stamped_image(Some("junk")), None);
    assert_eq!(stamped_image(Some(IMAGE)), Some(IMAGE.to_owned()));
}

#[test]
fn the_runner_resources_are_found_where_the_bundle_puts_them() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(runner_dir(Some(dir.path())), None, "no files");
    assert_eq!(runner_dir(None), None);
    let runner = dir.path().join("runner");
    std::fs::create_dir_all(&runner).unwrap();
    std::fs::write(runner.join("wrapt-sandbox"), "x").unwrap();
    assert_eq!(
        runner_dir(Some(dir.path())),
        None,
        "the installer is missing"
    );
    std::fs::write(runner.join("wrapt-install.sh"), "x").unwrap();
    assert_eq!(runner_dir(Some(dir.path())), Some(runner));
    let _ = Path::new("");
}

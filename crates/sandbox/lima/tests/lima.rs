//! `wrapt-lima` against fakes: a `limactl` shell script (with the `shell <vm> -- docker ...`
//! verbs the setup uses), a fake source tree with `build.sh` and `promote.sh`, and a fake
//! `docker` path. No VM is created and no Docker is needed (plan OV4i D10).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio_util::sync::CancellationToken;
use wrapt_lima::{
    BUILD_MIN_FREE_GIB, CANARY_TAG, Existing, GUARD, LimaError, MIRROR_CONTAINER, MIRROR_IMAGE,
    MIRROR_VOLUME, PLANE_BRIDGE, PLANE_NETWORK, PlaneOutcome, STABLE_TAG, Sizes, TEMPLATE,
    THREAD_IMAGE_REPOSITORY, THREADS_VM_LABEL, TemplateWrite, Tools, VmOutcome, apply_guard,
    build_image, check_mounts, check_version, ensure_plane, ensure_vm, image_present, pull_image,
    require_sysbox, socket, start_vm, sysbox_available, valid_ports, valid_vm_name, version_ok,
    vm_free_kib, write_template,
};

const SIZES: Sizes = Sizes {
    cpus: 4,
    memory_gib: 8,
    disk_gib: 60,
};
const DIGEST: &str = "registry.example/wrapt-thread@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

// ---- the assets and the constants ----

#[test]
fn the_embedded_template_equals_the_dev_template() {
    assert_eq!(
        include_str!("../assets/harness-threads.yaml"),
        include_str!("../../../../dev/threads-vm/harness-threads.yaml")
    );
    assert_eq!(TEMPLATE, include_str!("../assets/harness-threads.yaml"));
}

#[test]
fn the_embedded_host_guard_equals_the_dev_script() {
    assert_eq!(
        include_str!("../assets/vm-host-guard.sh"),
        include_str!("../../../../dev/threads-vm/host-guard.sh")
    );
    assert_eq!(GUARD, include_str!("../assets/vm-host-guard.sh"));
}

#[test]
fn the_mirror_digest_equals_the_dev_script() {
    let script = include_str!("../../../../dev/threads-vm.sh");
    let line = script
        .lines()
        .find(|l| l.starts_with("MIRROR_IMAGE="))
        .expect("MIRROR_IMAGE in dev/threads-vm.sh");
    let value = line
        .trim_start_matches("MIRROR_IMAGE=")
        .trim_matches('\'')
        .to_owned();
    assert_eq!(MIRROR_IMAGE, value);
}

#[test]
fn the_template_daemon_json_carries_the_threads_vm_label() {
    assert_eq!(THREADS_VM_LABEL, "harness.threads-vm=true");
    assert!(
        TEMPLATE.contains(&format!("\"labels\": [\"{THREADS_VM_LABEL}\"]")),
        "daemon.json label missing"
    );
}

#[test]
fn the_names_other_crates_use_are_fixed() {
    assert_eq!(THREAD_IMAGE_REPOSITORY, "wrapt-thread");
    assert_eq!(STABLE_TAG, "stable");
    assert_eq!(CANARY_TAG, "canary");
    assert_eq!(MIRROR_CONTAINER, "workplace-mirror");
    assert_eq!(MIRROR_VOLUME, "workplace-mirror-data");
    assert_eq!(PLANE_NETWORK, "harness-plane-out");
    assert_eq!(PLANE_BRIDGE, "harness-plane0");
    assert_eq!(BUILD_MIN_FREE_GIB, 13);
}

#[test]
fn versions_names_and_ports_are_checked() {
    assert!(version_ok("limactl version 2.2.1"));
    assert!(version_ok("limactl version 2.9.0-rc.1"));
    assert!(!version_ok("limactl version 2.1.9"));
    assert!(!version_ok("limactl version 3.0.0"));
    assert!(!version_ok("nonsense"));
    assert!(valid_vm_name("wrapt-lima"));
    assert!(valid_vm_name("a.b_c-1"));
    assert!(!valid_vm_name(""));
    assert!(!valid_vm_name("-a"));
    assert!(!valid_vm_name("a b"));
    assert!(!valid_vm_name(&"a".repeat(64)));
    assert!(valid_ports(""));
    assert!(valid_ports("8081,8091"));
    assert!(!valid_ports("0"));
    assert!(!valid_ports("65536"));
    assert!(!valid_ports("80,,81"));
    assert!(!valid_ports("80;rm"));
}

// ---- the fakes ----

struct Fake {
    dir: tempfile::TempDir,
}

impl Fake {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let script = format!(
            r#"#!/bin/sh
D='{}'
echo "$*" >> "$D/log"
case "$1" in
--version) echo "limactl version $(cat "$D/version")" ;;
list)
  if [ "$2" = "--format" ]; then cat "$D/vms"; exit 0; fi
  case "$4" in
    *Status*) cat "$D/status" ;;
    *Mounts*) cat "$D/mounts" ;;
    *Dir*) echo "$D/vmdir" ;;
  esac ;;
create) echo "${{2#--name=}}" >> "$D/vms"; echo Stopped > "$D/status" ;;
start) echo Running > "$D/status" ;;
shell)
  case "$4" in
  sudo)
    echo "$*" > "$D/guard.args"
    cat > "$D/guard.stdin"
    if [ -f "$D/guard_fail" ]; then echo 'nft failed' >&2; exit 1; fi
    echo guard ran ;;
  df) cat "$D/df" ;;
  docker)
    case "$5" in
    info) cat "$D/runtimes" ;;
    network)
      case "$6" in
      inspect) [ -f "$D/net" ] && cat "$D/net" || exit 1 ;;
      create) echo harness-plane0 > "$D/net" ;;
      rm) echo "$*" >> "$D/destructive" ;;
      esac ;;
    volume)
      case "$6" in
      inspect) [ -f "$D/vol" ] || exit 1 ;;
      create) touch "$D/vol" ;;
      rm) echo "$*" >> "$D/destructive" ;;
      esac ;;
    container)
      case "$6" in
      inspect) [ -f "$D/ctr" ] && cat "$D/ctr" || exit 1 ;;
      esac ;;
    run) echo true > "$D/ctr" ;;
    start) echo true > "$D/ctr" ;;
    image)
      case "$6" in
      inspect) [ -f "$D/image" ] || exit 1 ;;
      esac ;;
    pull) if [ -f "$D/pull_fail" ]; then echo 'pull denied' >&2; exit 1; fi ;;
    tag) echo "$*" >> "$D/tags" ;;
    rm|rmi) echo "$*" >> "$D/destructive" ;;
    *) echo "unexpected docker: $*" >&2; exit 9 ;;
    esac ;;
  *) echo "unexpected shell: $*" >&2; exit 9 ;;
  esac ;;
delete|stop|remove) echo "$*" >> "$D/destructive" ;;
*) echo "unexpected: $*" >&2; exit 9 ;;
esac
"#,
            root.display()
        );
        let bin = root.join("limactl");
        std::fs::write(&bin, script).unwrap();
        make_executable(&bin);
        std::fs::create_dir(root.join("bin")).unwrap();
        let docker = root.join("bin").join("docker");
        std::fs::write(&docker, "#!/bin/sh\nexit 0\n").unwrap();
        make_executable(&docker);
        let fake = Self { dir };
        fake.set("version", "2.2.1\n");
        fake.set("vms", "");
        fake.set("status", "Running\n");
        fake.set("mounts", "[]\n");
        fake.set("runtimes", "{\"runc\":{}}\n");
        fake.set(
            "df",
            "Filesystem 1024-blocks Used Available Capacity Mounted on\n/dev/vda1 62000000 10000000 52000000 17% /var/lib/docker\n",
        );
        fake.make_source();
        fake
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn set(&self, name: &str, text: &str) {
        std::fs::write(self.path(name), text).unwrap();
    }

    fn tools(&self) -> Tools {
        Tools::new(self.path("limactl")).with_docker(self.path("bin/docker"))
    }

    fn log(&self) -> Vec<String> {
        std::fs::read_to_string(self.path("log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn count(&self, prefix: &str) -> usize {
        self.log().iter().filter(|l| l.starts_with(prefix)).count()
    }

    fn vm_socket(&self) -> String {
        format!(
            "unix://{}/vmdir/sock/docker.sock",
            self.dir.path().display()
        )
    }

    fn source(&self) -> PathBuf {
        self.path("src")
    }

    fn rec(&self, name: &str) -> String {
        std::fs::read_to_string(self.path("rec").join(name)).unwrap_or_default()
    }

    /// A fake source tree: `images/thread/build.sh` and `promote.sh` record their environment and
    /// arguments into `rec/` and are steered by files there (`build_fail`, `build_block`).
    fn make_source(&self) {
        let rec = self.path("rec");
        std::fs::create_dir_all(&rec).unwrap();
        let thread = self.source().join("images/thread");
        std::fs::create_dir_all(&thread).unwrap();
        let build = format!(
            r#"#!/usr/bin/env bash
R='{rec}'
env | sort > "$R/build.env"
echo "$@" > "$R/build.args"
pwd > "$R/build.cwd"
command -v docker > "$R/build.docker"
echo "build.sh: starting"
echo "build.sh: step one"
if [ -f "$R/build_block" ]; then
  echo "$$" > "$R/build.pid"
  sleep 300 &
  echo "$!" > "$R/sleep.pid"
  wait
fi
if [ -f "$R/build_fail" ]; then
  echo "noise" >&2
  echo "build.sh: boom: the disk is   full" >&2
  exit 3
fi
if [ -f "$R/build_noversion" ]; then exit 0; fi
printf 'build.sh: built wrapt-thread:%s and wrapt-thread:canary, image size 123 bytes (1 MB)\n' "$(cat "$R/version")"
"#,
            rec = rec.display()
        );
        let promote = format!(
            r#"#!/usr/bin/env bash
R='{rec}'
env | sort > "$R/promote.env"
echo "$@" > "$R/promote.args"
pwd > "$R/promote.cwd"
if [ -f "$R/promote_fail" ]; then echo "promote.sh: no such image" >&2; exit 1; fi
echo "promote.sh: wrapt-thread:stable -> wrapt-thread:$1"
"#,
            rec = rec.display()
        );
        std::fs::write(thread.join("build.sh"), build).unwrap();
        std::fs::write(thread.join("promote.sh"), promote).unwrap();
        self.set_rec("version", "2026.12.02");
    }

    fn set_rec(&self, name: &str, text: &str) {
        std::fs::write(self.path("rec").join(name), text).unwrap();
    }
}

fn make_executable(path: &Path) {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn template_in(fake: &Fake) -> PathBuf {
    fake.path("tpl.yaml")
}

fn env_names(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|l| l.split('=').next())
        .map(str::to_owned)
        .collect()
}

// ---- version and template ----

#[tokio::test]
async fn the_version_is_read_and_checked() {
    let fake = Fake::new();
    assert!(
        check_version(&fake.tools())
            .await
            .unwrap()
            .contains("2.2.1")
    );
    fake.set("version", "2.1.0\n");
    assert!(matches!(
        check_version(&fake.tools()).await,
        Err(LimaError::Version(_))
    ));
    let missing = Tools::new("/nonexistent/limactl");
    assert!(matches!(
        check_version(&missing).await,
        Err(LimaError::Start { .. })
    ));
}

#[test]
fn the_template_is_private_and_reported_written_unchanged_updated() {
    use std::os::unix::fs::PermissionsExt as _;
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join("lima");
    let (file, first) = write_template(&dir, "wrapt-lima").unwrap();
    assert_eq!(first, TemplateWrite::Written);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), TEMPLATE);
    assert_eq!(
        std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(
        std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        write_template(&dir, "wrapt-lima").unwrap().1,
        TemplateWrite::Unchanged
    );
    std::fs::write(&file, "old").unwrap();
    assert_eq!(
        write_template(&dir, "wrapt-lima").unwrap().1,
        TemplateWrite::Updated
    );
    assert!(write_template(&dir, "../evil").is_err());
}

// ---- the VM ----

#[tokio::test]
async fn an_empty_list_creates_then_starts() {
    let fake = Fake::new();
    let out = ensure_vm(
        &fake.tools(),
        "wrapt-lima",
        SIZES,
        &template_in(&fake),
        Existing::Reuse,
    )
    .await
    .unwrap();
    assert_eq!(out, VmOutcome::Created);
    assert_eq!(out.as_str(), "created");
    let log = fake.log();
    let create = log.iter().position(|l| l.starts_with("create ")).unwrap();
    let start = log.iter().position(|l| l.starts_with("start ")).unwrap();
    assert!(create < start, "{log:?}");
    let line = &log[create];
    assert!(line.contains("--name=wrapt-lima"), "{line}");
    assert!(line.contains("--cpus=4") && line.contains("--memory=8") && line.contains("--disk=60"));
    assert!(line.contains("tpl.yaml"));
}

#[tokio::test]
async fn a_stopped_vm_is_started_not_created() {
    let fake = Fake::new();
    fake.set("vms", "wrapt-lima\n");
    fake.set("status", "Stopped\n");
    let out = ensure_vm(
        &fake.tools(),
        "wrapt-lima",
        SIZES,
        &template_in(&fake),
        Existing::Reuse,
    )
    .await
    .unwrap();
    assert_eq!(out, VmOutcome::Started);
    assert_eq!(fake.count("create "), 0);
    assert_eq!(fake.count("start wrapt-lima"), 1);
}

#[tokio::test]
async fn start_vm_starts_a_stopped_vm_and_reuses_a_running_one() {
    let fake = Fake::new();
    fake.set("vms", "wrapt-lima\n");
    fake.set("status", "Stopped\n");
    assert_eq!(
        start_vm(&fake.tools(), "wrapt-lima").await.unwrap(),
        VmOutcome::Started
    );
    assert_eq!(fake.count("start wrapt-lima"), 1);
    assert_eq!(
        start_vm(&fake.tools(), "wrapt-lima").await.unwrap(),
        VmOutcome::Reused
    );
    assert_eq!(fake.count("start "), 1);
    assert_eq!(fake.count("create "), 0);
}

#[tokio::test]
async fn start_vm_never_creates_a_missing_vm() {
    let fake = Fake::new();
    fake.set("vms", "another-vm\n");
    let err = start_vm(&fake.tools(), "wrapt-lima").await.unwrap_err();
    assert_eq!(err, LimaError::VmMissing("wrapt-lima".to_owned()));
    assert_eq!(fake.count("create "), 0);
    assert_eq!(fake.count("start "), 0);
    // A bad name never reaches limactl.
    let fake = Fake::new();
    assert!(start_vm(&fake.tools(), "bad name").await.is_err());
    assert!(fake.log().is_empty());
}

#[tokio::test]
async fn a_running_vm_is_reused_and_its_sizes_kept() {
    let fake = Fake::new();
    fake.set("vms", "wrapt-lima\n");
    let big = Sizes {
        cpus: 64,
        memory_gib: 256,
        disk_gib: 2048,
    };
    let out = ensure_vm(
        &fake.tools(),
        "wrapt-lima",
        big,
        &template_in(&fake),
        Existing::Reuse,
    )
    .await
    .unwrap();
    assert_eq!(out, VmOutcome::Reused);
    assert_eq!(fake.count("create "), 0);
    assert_eq!(fake.count("start "), 0);
}

#[tokio::test]
async fn a_foreign_vm_is_refused_before_any_start_or_shell() {
    let fake = Fake::new();
    fake.set("vms", "wrapt-lima\n");
    fake.set("status", "Stopped\n");
    let err = ensure_vm(
        &fake.tools(),
        "wrapt-lima",
        SIZES,
        &template_in(&fake),
        Existing::RefuseUnlessOwned(false),
    )
    .await
    .unwrap_err();
    assert_eq!(err, LimaError::VmNameTaken("wrapt-lima".to_owned()));
    for line in fake.log() {
        assert!(
            !line.starts_with("start ")
                && !line.starts_with("shell ")
                && !line.starts_with("create "),
            "{line}"
        );
    }
}

#[tokio::test]
async fn an_owned_vm_is_accepted_and_a_missing_one_is_created_even_when_not_owned() {
    let fake = Fake::new();
    fake.set("vms", "wrapt-lima\n");
    fake.set("status", "Stopped\n");
    let out = ensure_vm(
        &fake.tools(),
        "wrapt-lima",
        SIZES,
        &template_in(&fake),
        Existing::RefuseUnlessOwned(true),
    )
    .await
    .unwrap();
    assert_eq!(out, VmOutcome::Started);

    let fresh = Fake::new();
    let out = ensure_vm(
        &fresh.tools(),
        "wrapt-lima",
        SIZES,
        &template_in(&fresh),
        Existing::RefuseUnlessOwned(false),
    )
    .await
    .unwrap();
    assert_eq!(out, VmOutcome::Created);
}

#[tokio::test]
async fn a_bad_vm_name_never_reaches_limactl() {
    let fake = Fake::new();
    let err = ensure_vm(
        &fake.tools(),
        "-bad name",
        SIZES,
        &template_in(&fake),
        Existing::Reuse,
    )
    .await
    .unwrap_err();
    assert!(matches!(err, LimaError::BadArgument(_)));
    assert!(fake.log().is_empty());
}

#[tokio::test]
async fn mounts_are_refused_and_null_or_empty_are_accepted() {
    let fake = Fake::new();
    check_mounts(&fake.tools(), "wrapt-lima").await.unwrap();
    fake.set("mounts", "null\n");
    check_mounts(&fake.tools(), "wrapt-lima").await.unwrap();
    fake.set("mounts", "[{\"location\":\"/Users/someone\"}]\n");
    let err = check_mounts(&fake.tools(), "wrapt-lima").await.unwrap_err();
    assert!(matches!(err, LimaError::Mounts { .. }), "{err:?}");
    assert!(err.to_string().contains("host mounts"));
    fake.set("mounts", "garbage\n");
    assert_eq!(
        check_mounts(&fake.tools(), "wrapt-lima").await.unwrap_err(),
        LimaError::MountsUnreadable
    );
}

#[tokio::test]
async fn the_socket_is_in_the_lima_directory() {
    let fake = Fake::new();
    assert_eq!(
        socket(&fake.tools(), "wrapt-lima").await.unwrap(),
        fake.vm_socket()
    );
}

#[tokio::test]
async fn the_guard_gets_the_ports_and_the_script_on_stdin() {
    let fake = Fake::new();
    apply_guard(&fake.tools(), "wrapt-lima", "8081,8091")
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(fake.path("guard.stdin")).unwrap(),
        GUARD
    );
    assert_eq!(
        std::fs::read_to_string(fake.path("guard.args"))
            .unwrap()
            .trim(),
        "shell wrapt-lima -- sudo bash -s -- 8081,8091"
    );
    apply_guard(&fake.tools(), "wrapt-lima", "").await.unwrap();
    fake.set("guard_fail", "");
    let err = apply_guard(&fake.tools(), "wrapt-lima", "8081")
        .await
        .unwrap_err();
    assert!(matches!(err, LimaError::Guard(_)));
    assert!(err.to_string().contains("nft failed"), "{err}");
    let bad = apply_guard(&fake.tools(), "wrapt-lima", "80;x").await;
    assert!(matches!(bad, Err(LimaError::BadArgument(_))));
}

#[tokio::test]
async fn sysbox_needs_the_runtime() {
    let fake = Fake::new();
    assert!(!sysbox_available(&fake.tools(), "wrapt-lima").await.unwrap());
    assert!(matches!(
        require_sysbox(&fake.tools(), "wrapt-lima").await,
        Err(LimaError::NoSysbox(_))
    ));
    fake.set("runtimes", "{\"sysbox-runc\":{}}\n");
    assert!(sysbox_available(&fake.tools(), "wrapt-lima").await.unwrap());
    require_sysbox(&fake.tools(), "wrapt-lima").await.unwrap();
}

// ---- the plane ----

#[tokio::test]
async fn the_plane_is_created_once_exactly_as_plane_up_does() {
    let fake = Fake::new();
    let out = ensure_plane(&fake.tools(), "wrapt-lima").await.unwrap();
    assert_eq!(out, PlaneOutcome::Created);
    let log = fake.log();
    let find = |p: &str| {
        log.iter()
            .find(|l| l.contains(p))
            .cloned()
            .unwrap_or_default()
    };
    let network = find("network create");
    assert!(
        network.starts_with("shell wrapt-lima -- docker network create"),
        "{network}"
    );
    for part in [
        "--driver bridge",
        "--opt com.docker.network.bridge.name=harness-plane0",
        "--label harness.managed=true",
        "--label harness.kind=plane",
        "harness-plane-out",
    ] {
        assert!(network.contains(part), "{network}");
    }
    let volume = find("volume create");
    assert!(
        volume.contains("--label harness.managed=true")
            && volume.contains("--label harness.kind=plane")
    );
    assert!(volume.ends_with("workplace-mirror-data"), "{volume}");
    let run = find("docker run");
    for part in [
        "--detach",
        "--name workplace-mirror",
        "--restart unless-stopped",
        "--label harness.managed=true",
        "--label harness.kind=plane",
        "--env REGISTRY_PROXY_REMOTEURL=https://registry-1.docker.io",
        "--volume workplace-mirror-data:/var/lib/registry",
        "--network name=harness-plane-out,gw-priority=10",
    ] {
        assert!(run.contains(part), "{run}");
    }
    assert!(run.ends_with(MIRROR_IMAGE), "{run}");

    // A second run creates nothing.
    let before = fake.log().len();
    assert_eq!(
        ensure_plane(&fake.tools(), "wrapt-lima").await.unwrap(),
        PlaneOutcome::Reused
    );
    let after = fake.log();
    for line in &after[before..] {
        assert!(
            !line.contains(" create")
                && !line.contains("docker run")
                && !line.contains("docker start"),
            "{line}"
        );
    }
}

#[tokio::test]
async fn a_stopped_mirror_is_started() {
    let fake = Fake::new();
    fake.set("net", "harness-plane0\n");
    fake.set("vol", "");
    fake.set("ctr", "false\n");
    let out = ensure_plane(&fake.tools(), "wrapt-lima").await.unwrap();
    assert_eq!(out, PlaneOutcome::Started);
    assert!(
        fake.log()
            .iter()
            .any(|l| l.ends_with("docker start workplace-mirror"))
    );
    assert_eq!(fake.count("shell wrapt-lima -- docker run"), 0);
    assert_eq!(fake.count("shell wrapt-lima -- docker network create"), 0);
}

#[tokio::test]
async fn a_network_on_another_bridge_is_refused_before_anything_is_created() {
    let fake = Fake::new();
    fake.set("net", "br-other\n");
    let err = ensure_plane(&fake.tools(), "wrapt-lima").await.unwrap_err();
    assert_eq!(err, LimaError::PlaneBridge);
    let log = fake.log().join("\n");
    assert!(
        !log.contains(" create") && !log.contains("docker run"),
        "{log}"
    );
}

// ---- the thread image ----

#[tokio::test]
async fn the_image_is_present_or_not() {
    let fake = Fake::new();
    assert!(!image_present(&fake.tools(), "wrapt-lima").await.unwrap());
    fake.set("image", "");
    assert!(image_present(&fake.tools(), "wrapt-lima").await.unwrap());
    assert!(
        fake.log()
            .iter()
            .any(|l| l.ends_with("docker image inspect wrapt-thread:stable"))
    );
}

#[tokio::test]
async fn a_pinned_image_is_pulled_and_tagged_for_both_channels() {
    let fake = Fake::new();
    pull_image(&fake.tools(), "wrapt-lima", DIGEST)
        .await
        .unwrap();
    let log = fake.log();
    let pull = log
        .iter()
        .position(|l| l.ends_with(&format!("docker pull {DIGEST}")))
        .unwrap();
    let stable = log
        .iter()
        .position(|l| l.ends_with(&format!("docker tag {DIGEST} wrapt-thread:stable")))
        .unwrap();
    let canary = log
        .iter()
        .position(|l| l.ends_with(&format!("docker tag {DIGEST} wrapt-thread:canary")))
        .unwrap();
    assert!(pull < stable && stable < canary, "{log:?}");
}

#[tokio::test]
async fn an_unpinned_reference_is_refused_before_any_call() {
    let fake = Fake::new();
    for bad in [
        "registry.example/wrapt-thread:latest",
        "registry.example/wrapt-thread@sha256:abc",
        "registry.example/wrapt-thread@sha256:0123456789ABCDEF0123456789abcdef0123456789abcdef0123456789abcdef",
        "-flag@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        "a b@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        "@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        "",
    ] {
        let err = pull_image(&fake.tools(), "wrapt-lima", bad)
            .await
            .unwrap_err();
        assert_eq!(err, LimaError::NotPinned, "{bad}");
    }
    assert!(fake.log().is_empty());
}

#[tokio::test]
async fn a_failed_pull_is_an_error_and_nothing_is_tagged() {
    let fake = Fake::new();
    fake.set("pull_fail", "");
    let err = pull_image(&fake.tools(), "wrapt-lima", DIGEST)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("pull denied"), "{err}");
    assert!(!fake.path("tags").exists());
}

#[tokio::test]
async fn the_free_space_is_read_from_df() {
    let fake = Fake::new();
    assert_eq!(
        vm_free_kib(&fake.tools(), "wrapt-lima").await.unwrap(),
        52_000_000
    );
    assert!(
        fake.log()
            .iter()
            .any(|l| l.ends_with("df -Pk /var/lib/docker"))
    );
    fake.set("df", "nonsense\n");
    assert!(vm_free_kib(&fake.tools(), "wrapt-lima").await.is_err());
}

fn free(fake: &Fake, kib: u64) {
    fake.set(
        "df",
        &format!("Filesystem 1024-blocks Used Available Capacity Mounted on\n/dev/vda1 99999999 1 {kib} 1% /var/lib/docker\n"),
    );
}

#[tokio::test]
async fn a_build_below_13_gib_free_is_refused_before_any_script() {
    let fake = Fake::new();
    free(&fake, 13 * 1024 * 1024 - 1);
    let mut lines = Vec::new();
    let err = build_image(
        &fake.tools(),
        "wrapt-lima",
        &fake.source(),
        &fake.vm_socket(),
        &mut |l| lines.push(l.to_owned()),
    )
    .await
    .unwrap_err();
    assert!(
        matches!(
            err,
            LimaError::NoSpace {
                free_gib: 12,
                need_gib: 13
            }
        ),
        "{err:?}"
    );
    assert!(!fake.path("rec/build.env").exists());

    free(&fake, 13 * 1024 * 1024);
    build_image(
        &fake.tools(),
        "wrapt-lima",
        &fake.source(),
        &fake.vm_socket(),
        &mut |_| {},
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn the_build_runs_with_the_vm_socket_and_a_clean_docker_environment_then_promotes() {
    let fake = Fake::new();
    let mut lines = Vec::new();
    let version = build_image(
        &fake.tools(),
        "wrapt-lima",
        &fake.source(),
        &fake.vm_socket(),
        &mut |l| {
            lines.push(l.to_owned());
        },
    )
    .await
    .unwrap();
    assert_eq!(version, "2026.12.02");
    let env = fake.rec("build.env");
    assert!(
        env.lines()
            .any(|l| l == format!("DOCKER_HOST={}", fake.vm_socket())),
        "{env}"
    );
    assert!(
        env.lines().any(|l| l == "WRAPT_THREAD_MIN_FREE_GB=0"),
        "{env}"
    );
    let names = env_names(&env);
    for absent in [
        "DOCKER_CONTEXT",
        "DOCKER_TLS",
        "DOCKER_TLS_VERIFY",
        "DOCKER_CERT_PATH",
    ] {
        assert!(!names.iter().any(|n| n == absent), "{absent} leaked: {env}");
    }
    let allowed = [
        "PATH",
        "HOME",
        "USER",
        "LANG",
        "LC_ALL",
        "TMPDIR",
        "LIMA_HOME",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_CACHE_HOME",
        "DOCKER_HOST",
        "WRAPT_THREAD_MIN_FREE_GB",
        "PWD",
        "SHLVL",
        "_",
        "OLDPWD",
    ];
    for name in &names {
        assert!(
            allowed.contains(&name.as_str()),
            "{name} is not on the allow-list: {env}"
        );
    }
    let path = env.lines().find_map(|l| l.strip_prefix("PATH=")).unwrap();
    assert!(
        path.starts_with(&format!("{}:", fake.path("bin").display())),
        "{path}"
    );
    assert_eq!(
        fake.rec("build.docker").trim(),
        fake.path("bin/docker").display().to_string()
    );
    let cwd = fake.rec("build.cwd");
    assert_eq!(
        std::fs::canonicalize(cwd.trim()).unwrap(),
        std::fs::canonicalize(fake.source()).unwrap()
    );
    assert_eq!(fake.rec("build.args").trim(), "");
    // promote.sh: same environment, the version as its only argument.
    assert_eq!(fake.rec("promote.args").trim(), "2026.12.02");
    let penv = fake.rec("promote.env");
    assert!(
        penv.lines()
            .any(|l| l == format!("DOCKER_HOST={}", fake.vm_socket()))
    );
    assert!(!env_names(&penv).iter().any(|n| n == "DOCKER_CONTEXT"));
    // Output lines go to the callback.
    assert!(lines.iter().any(|l| l == "build.sh: step one"), "{lines:?}");
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with("build.sh: built wrapt-thread:")),
        "{lines:?}"
    );
}

#[tokio::test]
async fn a_failing_build_carries_its_last_stderr_line_only() {
    let fake = Fake::new();
    fake.set_rec("build_fail", "");
    let mut lines = Vec::new();
    let err = build_image(
        &fake.tools(),
        "wrapt-lima",
        &fake.source(),
        &fake.vm_socket(),
        &mut |l| lines.push(l.to_owned()),
    )
    .await
    .unwrap_err();
    let text = err.to_string();
    assert!(text.contains("build.sh: boom: the disk is full"), "{text}");
    assert!(!text.contains("noise") && !text.contains('\n'), "{text}");
    assert!(text.chars().count() <= 300 + 40, "{text}");
    assert!(
        lines.iter().any(|l| l == "noise"),
        "stderr lines also stream: {lines:?}"
    );
    assert!(!fake.path("rec/promote.args").exists());
}

#[tokio::test]
async fn a_build_without_a_version_line_or_a_failing_promote_is_an_error() {
    let fake = Fake::new();
    fake.set_rec("build_noversion", "");
    let err = build_image(
        &fake.tools(),
        "wrapt-lima",
        &fake.source(),
        &fake.vm_socket(),
        &mut |_| {},
    )
    .await
    .unwrap_err();
    assert_eq!(err, LimaError::NoVersion);
    assert!(!fake.path("rec/promote.args").exists());

    let fake = Fake::new();
    fake.set_rec("promote_fail", "");
    let err = build_image(
        &fake.tools(),
        "wrapt-lima",
        &fake.source(),
        &fake.vm_socket(),
        &mut |_| {},
    )
    .await
    .unwrap_err();
    assert!(
        err.to_string().contains("promote.sh: no such image"),
        "{err}"
    );
}

#[tokio::test]
async fn a_missing_source_tree_is_refused() {
    let fake = Fake::new();
    let err = build_image(
        &fake.tools(),
        "wrapt-lima",
        &fake.path("nowhere"),
        &fake.vm_socket(),
        &mut |_| {},
    )
    .await
    .unwrap_err();
    assert!(matches!(err, LimaError::MissingScript(_)), "{err:?}");
}

// ---- cancellation (Review M5) ----

fn alive(pid: &str) -> bool {
    std::process::Command::new("kill")
        .args(["-0", pid.trim()])
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

#[tokio::test]
async fn cancelling_a_blocked_build_kills_its_whole_process_group() {
    let fake = Fake::new();
    fake.set_rec("build_block", "");
    let token = CancellationToken::new();
    let tools = fake.tools().with_cancel(token.clone());
    let source = fake.source();
    let socket = fake.vm_socket();
    let task = tokio::spawn(async move {
        build_image(&tools, "wrapt-lima", &source, &socket, &mut |_| {}).await
    });
    let mut waited = 0;
    while !(fake.path("rec/build.pid").exists() && fake.path("rec/sleep.pid").exists()) {
        tokio::time::sleep(Duration::from_millis(50)).await;
        waited += 1;
        assert!(waited < 200, "the fake build never started");
    }
    let (build_pid, sleep_pid) = (fake.rec("build.pid"), fake.rec("sleep.pid"));
    assert!(alive(&build_pid) && alive(&sleep_pid));
    token.cancel();
    let result = tokio::time::timeout(Duration::from_secs(20), task)
        .await
        .expect("the call returns after a cancel")
        .unwrap();
    assert_eq!(result.unwrap_err(), LimaError::Cancelled);
    for _ in 0..40 {
        if !alive(&build_pid) && !alive(&sleep_pid) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(!alive(&build_pid), "the build script is still running");
    assert!(
        !alive(&sleep_pid),
        "a descendant of the build is still running"
    );
    assert!(!fake.path("rec/promote.args").exists());
}

#[tokio::test]
async fn a_cancelled_token_stops_before_any_command() {
    let fake = Fake::new();
    let token = CancellationToken::new();
    token.cancel();
    let tools = fake.tools().with_cancel(token);
    assert_eq!(
        check_version(&tools).await.unwrap_err(),
        LimaError::Cancelled
    );
    assert!(fake.log().is_empty());
}

// ---- nothing destructive ----

#[tokio::test]
async fn nothing_destructive_is_ever_called() {
    let fake = Fake::new();
    let tools = fake.tools();
    for _ in 0..2 {
        check_version(&tools).await.unwrap();
        ensure_vm(
            &tools,
            "wrapt-lima",
            SIZES,
            &template_in(&fake),
            Existing::Reuse,
        )
        .await
        .unwrap();
        check_mounts(&tools, "wrapt-lima").await.unwrap();
        socket(&tools, "wrapt-lima").await.unwrap();
        apply_guard(&tools, "wrapt-lima", "8081").await.unwrap();
        sysbox_available(&tools, "wrapt-lima").await.unwrap();
        ensure_plane(&tools, "wrapt-lima").await.unwrap();
        image_present(&tools, "wrapt-lima").await.unwrap();
        pull_image(&tools, "wrapt-lima", DIGEST).await.unwrap();
        vm_free_kib(&tools, "wrapt-lima").await.unwrap();
        build_image(
            &tools,
            "wrapt-lima",
            &fake.source(),
            &fake.vm_socket(),
            &mut |_| {},
        )
        .await
        .unwrap();
    }
    assert!(!fake.path("destructive").exists());
    for line in fake.log() {
        let words: Vec<&str> = line.split(' ').collect();
        assert!(!matches!(words[0], "delete" | "stop" | "remove"), "{line}");
        if words[0] == "shell" {
            let tail = &words[4..];
            assert!(
                !matches!(
                    tail,
                    ["docker", "rm" | "rmi", ..] | ["docker", "volume" | "network", "rm", ..]
                ),
                "{line}"
            );
        }
    }
}

use std::path::Path;

use super::*;

const DEV_TEMPLATE: &str = "../../../dev/threads-vm/harness-threads.yaml";

fn dev_template() -> String {
    std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(DEV_TEMPLATE)).unwrap()
}

fn image() -> Image {
    image_for("aarch64").unwrap()
}

#[test]
fn the_image_pins_are_the_ones_of_the_projects_own_lima_template() {
    let dev = dev_template();
    let image = image();
    assert!(
        dev.contains(&format!("location: \"{}\"", image.location)),
        "the release the dev template pins"
    );
    assert!(
        dev.contains(&format!("digest: \"{}\"", image.digest)),
        "the content the dev template pins"
    );
    assert!(image.digest.starts_with("sha256:") && image.digest.len() == 7 + 64);
    assert!(image.location.contains("noble"), "Ubuntu 24.04");
    assert!(
        image
            .location
            .starts_with("https://cloud-images.ubuntu.com/releases/")
    );
    let text = template(&image);
    assert!(text.contains(&format!("location: \"{}\"", image.location)));
    assert!(text.contains(&format!("digest: \"{}\"", image.digest)));
}

#[test]
fn only_an_architecture_with_a_pinned_image_has_one() {
    assert!(image_for("aarch64").is_some());
    assert!(image_for("x86_64").is_none());
    assert!(image_for("riscv64").is_none());
}

#[test]
fn the_vm_has_no_host_mounts_and_one_forward_of_the_pairing_port() {
    let text = template(&image());
    let lines: Vec<&str> = text.lines().collect();
    // No mounts at all: the VM runs thread containers (the dev template's rule).
    assert!(lines.contains(&"mounts: []"));
    assert!(
        !lines
            .iter()
            .any(|l| l.trim_start().starts_with("- location: \"/"))
    );
    assert!(!text.contains("mountType"));
    assert!(!text.contains("writable"));
    assert!(!text.contains("~"), "no home directory anywhere");
    assert!(!text.contains("$HOME"));
    // Rosetta would add a share even with no mounts.
    assert!(text.contains("enabled: false"));
    // The one forward: guest 8097 to 0.0.0.0 on the Mac; every other one is ignored.
    assert_eq!(text.matches("hostIP:").count(), 1);
    assert!(text.contains("hostIP: \"0.0.0.0\""));
    assert!(text.contains("guestPort: 8097"));
    assert_eq!(PAIR_PORT, 8097);
    assert_eq!(text.matches("guestPort:").count(), 1);
    assert_eq!(text.matches("ignore: true").count(), 2);
    // No socket forward of the Docker daemon, no agent and no X11.
    assert!(!text.contains("hostSocket"));
    assert!(text.contains("forwardAgent: false"));
    assert!(text.contains("forwardX11: false"));
    assert!(text.contains("loadDotSSHPubKeys: false"));
    // The release's installer provides Docker; the template carries no docker provision.
    assert!(!text.contains("provision:"));
}

#[test]
fn the_template_is_a_vz_vm_of_the_images_architecture() {
    let text = template(&image());
    assert!(text.contains("vmType: vz"));
    assert!(text.contains("arch: aarch64"));
    assert!(text.contains("minimumLimaVersion:"));
}

#[test]
fn the_lima_command_lines() {
    let lima = Path::new("/opt/homebrew/bin/limactl");
    let line = |c: Cmd| {
        let mut parts = vec![c.program.to_string_lossy().into_owned()];
        parts.extend(c.args);
        parts.join(" ")
    };
    let digest = "registry.example/wrapt-thread@sha256:0123456789012345678901234567890123456789012345678901234567890123";
    assert_eq!(
        line(start_new(lima, Path::new("/data/runner/wrapt-runner.yaml"))),
        "/opt/homebrew/bin/limactl start --name wrapt-runner --tty=false /data/runner/wrapt-runner.yaml"
    );
    assert_eq!(
        line(start_existing(lima)),
        "/opt/homebrew/bin/limactl start --tty=false wrapt-runner"
    );
    assert_eq!(
        line(copy_in(
            lima,
            Path::new("/res/runner/wrapt-sandbox"),
            GUEST_BINARY
        )),
        "/opt/homebrew/bin/limactl copy /res/runner/wrapt-sandbox wrapt-runner:/tmp/wrapt-sandbox"
    );
    assert_eq!(
        line(copy_in(
            lima,
            Path::new("/res/runner/wrapt-install.sh"),
            GUEST_INSTALLER
        )),
        "/opt/homebrew/bin/limactl copy /res/runner/wrapt-install.sh wrapt-runner:/tmp/wrapt-install.sh"
    );
    assert_eq!(
        line(install(lima, digest)),
        format!(
            "/opt/homebrew/bin/limactl shell --workdir / wrapt-runner sudo bash /tmp/wrapt-install.sh --runner --kind docker --sandbox-binary /tmp/wrapt-sandbox --thread-image {digest}"
        )
    );
    assert_eq!(
        line(status(lima)),
        "/opt/homebrew/bin/limactl shell --workdir / wrapt-runner sudo /usr/local/bin/wrapt-sandbox runner status --json"
    );
    assert_eq!(
        line(stop(lima)),
        "/opt/homebrew/bin/limactl stop wrapt-runner"
    );
    assert_eq!(
        line(delete(lima)),
        "/opt/homebrew/bin/limactl delete --force wrapt-runner"
    );
    assert_eq!(line(list(lima)), "/opt/homebrew/bin/limactl list --json");
}

#[test]
fn the_runner_kind_is_always_docker() {
    assert_eq!(RUNNER_KIND, "docker");
    let c = install(Path::new("limactl"), "x@sha256:0");
    let at = c.args.iter().position(|a| a == "--kind").unwrap();
    assert_eq!(c.args[at + 1], "docker");
    assert!(!c.args.iter().any(|a| a == "host" || a == "lima"));
}

#[test]
fn the_list_answer_is_read_as_lines_or_an_array() {
    let lines = "{\"name\":\"other\",\"status\":\"Running\"}\n{\"name\":\"wrapt-runner\",\"status\":\"Stopped\"}\n";
    assert_eq!(
        parse_list(lines).unwrap(),
        vec![
            Vm {
                name: "other".into(),
                running: true
            },
            Vm {
                name: "wrapt-runner".into(),
                running: false
            }
        ]
    );
    let array = "[{\"name\":\"wrapt-runner\",\"status\":\"Running\"}]";
    assert_eq!(
        parse_list(array).unwrap(),
        vec![Vm {
            name: "wrapt-runner".into(),
            running: true
        }]
    );
    assert_eq!(parse_list("").unwrap(), vec![]);
    assert_eq!(parse_list("[]").unwrap(), vec![]);
    assert!(parse_list("not json").is_none());
    assert!(parse_list("{\"name\":1}").is_none());
}

//! OV4g F2 (plan D3, tasks 5 and 11): what Wrapt renders and serves to create a server that runs
//! Wrapt: the installer and its offline shell tests, the cloud-init block, the AWS quick-create
//! link and template, the Helm line, the chart tarball and the three public routes. Nothing here
//! touches a network or a database. The Kubernetes chart's runner-link route (OV4g-K) is pinned here
//! too: the Service, the Ingress path, the listener and the opt-in network policy, and that
//! `runnerLinks=false` renders exactly the chart as it was before the route.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::Path;
use std::process::Command;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use base64::Engine as _;
use serde_norway::Value;
use tower::ServiceExt as _;
use wrapt_relocation::servers::helm::{self, SETUP_FILE_NAME};
use wrapt_relocation::servers::install::{
    self, INSTALLER, ServerInstall, aws_quick_create_link, cloud_init, own_server_command,
};

/// A fictional setup code. Only its SHA-256 is ever given to the renderers.
const CODE: &str = "wsetup_ZmljdGlvbmFsLWNvZGUtZm9yLXRlc3RzLW9ubHktMTIzNDU";
const CLI_SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const INSTALLER_SHA: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn hash() -> String {
    use ring::digest::{SHA256, digest};
    digest(&SHA256, CODE.as_bytes())
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn install() -> ServerInstall {
    ServerInstall {
        name: "wrapt-home".to_owned(),
        domain: "wrapt.example.com".to_owned(),
        files_domain: "files.wrapt.example.com".to_owned(),
        setup_token_sha256: hash(),
        cli_url: "https://download.example/wrapt".to_owned(),
        cli_sha256: CLI_SHA.to_owned(),
        installer_url: Some("https://download.example/install-server.sh".to_owned()),
        installer_sha256: Some(INSTALLER_SHA.to_owned()),
        image: None,
        home_network: false,
        source_origin: "https://laptop.example:8080".to_owned(),
        region: "eu-central-1".to_owned(),
        instance_type: "t3.large".to_owned(),
    }
}

// --- the installer ---------------------------------------------------------------------------

#[test]
fn the_installer_offline_shell_tests_pass() {
    let script = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/assets/server/test-install-server.sh"
    );
    let Ok(output) = Command::new("sh").arg(script).output() else {
        return;
    };
    assert!(
        output.status.success(),
        "test-install-server.sh failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn the_embedded_installer_is_the_asset_file() {
    let file = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/assets/server/install-server.sh"
    ))
    .unwrap();
    assert_eq!(INSTALLER, file);
    assert!(INSTALLER.starts_with("#!/bin/sh\n"));
}

// --- the cloud-init block ----------------------------------------------------------------------

fn files_of(doc: &Value) -> BTreeMap<String, Value> {
    doc["write_files"]
        .as_sequence()
        .unwrap()
        .iter()
        .map(|f| (f["path"].as_str().unwrap().to_owned(), f.clone()))
        .collect()
}

#[test]
fn the_cloud_init_parses_and_holds_the_hash_only_in_the_hash_file() {
    let text = cloud_init(&install());
    assert!(text.starts_with("#cloud-config\n"));
    let doc: Value = serde_norway::from_str(&text).expect("the block is YAML");
    let files = files_of(&doc);
    assert_eq!(files.len(), 2);
    let installer = &files["/root/install-server.sh"];
    assert_eq!(installer["permissions"], "0700");
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(installer["content"].as_str().unwrap())
        .unwrap();
    assert_eq!(decoded, INSTALLER.as_bytes());
    let hash_file = &files["/etc/wrapt/setup-token.sha256"];
    assert_eq!(hash_file["permissions"], "0600");
    assert_eq!(hash_file["content"], format!("{}\n", hash()));
    // The hash is in that one place, the setup code nowhere, and the command line holds neither.
    assert_eq!(text.matches(&hash()).count(), 1, "{text}");
    assert!(!text.contains(CODE));
    let run: Vec<String> = doc["runcmd"][0]
        .as_sequence()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        run,
        [
            "sh",
            "/root/install-server.sh",
            "--domain",
            "wrapt.example.com",
            "--files-domain",
            "files.wrapt.example.com",
            "--setup-token-sha256-file",
            "/etc/wrapt/setup-token.sha256",
            "--cli-url",
            "https://download.example/wrapt",
            "--cli-sha256",
            CLI_SHA,
        ]
    );
}

#[test]
fn the_cloud_init_adds_the_image_and_the_home_network_option_when_asked() {
    let mut i = install();
    i.image = Some("registry.example/wrapt:1.2.3".to_owned());
    i.home_network = true;
    let doc: Value = serde_norway::from_str(&cloud_init(&i)).unwrap();
    let run: Vec<&str> = doc["runcmd"][0]
        .as_sequence()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(
        &run[run.len() - 3..],
        ["--image", "registry.example/wrapt:1.2.3", "--home-network"]
    );
}

#[test]
fn a_value_with_yaml_syntax_cannot_break_out_of_its_scalar() {
    let mut i = install();
    i.cli_url = "https://download.example/w\"rapt\n- evil: true".to_owned();
    let doc: Value = serde_norway::from_str(&cloud_init(&i)).expect("still YAML");
    assert_eq!(doc["write_files"].as_sequence().unwrap().len(), 2);
    assert_eq!(doc["runcmd"].as_sequence().unwrap().len(), 1);
}

// --- AWS -----------------------------------------------------------------------------------------

#[test]
fn the_aws_link_carries_the_hash_and_every_parameter_and_no_aws_key() {
    let link = aws_quick_create_link(
        &install(),
        "https://wrapt-move.s3.eu-central-1.amazonaws.com/aws-wrapt.yaml",
    )
    .unwrap();
    assert_eq!(link.host_str(), Some("eu-central-1.console.aws.amazon.com"));
    let text = link.as_str();
    let fragment = link.fragment().unwrap();
    assert!(
        fragment.starts_with("/stacks/create/review?templateURL="),
        "{text}"
    );
    let query = fragment.split_once('?').unwrap().1;
    let params: BTreeMap<String, String> = url::form_urlencoded::parse(query.as_bytes())
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    let setup_hash = hash();
    let want = [
        ("param_Domain", "wrapt.example.com"),
        ("param_FilesDomain", "files.wrapt.example.com"),
        ("param_SetupTokenSha256", setup_hash.as_str()),
        (
            "param_InstallerUrl",
            "https://download.example/install-server.sh",
        ),
        ("param_InstallerSha256", INSTALLER_SHA),
        ("param_CliUrl", "https://download.example/wrapt"),
        ("param_CliSha256", CLI_SHA),
        ("param_InstanceType", "t3.large"),
        ("param_ServerName", "wrapt-home"),
        ("stackName", "wrapt-server-wrapt-home"),
        (
            "templateURL",
            "https://wrapt-move.s3.eu-central-1.amazonaws.com/aws-wrapt.yaml",
        ),
    ];
    for (k, v) in want {
        assert_eq!(params.get(k).map(String::as_str), Some(v), "{k} in {text}");
    }
    assert!(
        !params.contains_key("param_Image"),
        "no image, no parameter"
    );
    assert!(!text.contains(CODE));
    let lower = text.to_ascii_lowercase();
    for word in ["secret", "akia", "access_key", "accesskey", "token="] {
        assert!(!lower.contains(word), "{word} in {text}");
    }
}

#[test]
fn the_aws_link_adds_the_image_and_needs_an_https_installer_address() {
    let mut i = install();
    i.image = Some("registry.example/wrapt:1".to_owned());
    let link = aws_quick_create_link(&i, "https://t.s3.amazonaws.com/a.yaml").unwrap();
    let query = link.fragment().unwrap().split_once('?').unwrap().1;
    let params: BTreeMap<String, String> = url::form_urlencoded::parse(query.as_bytes())
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    assert_eq!(params["param_Image"], "registry.example/wrapt:1");
    assert!(aws_quick_create_link(&i, "not a url").is_err());
    assert!(aws_quick_create_link(&i, "http://t.s3.amazonaws.com/a.yaml").is_err());
    // A server cannot reach this computer: the link never falls back to the source origin.
    i.installer_url = None;
    assert_eq!(
        aws_quick_create_link(&i, "https://t.s3.amazonaws.com/a.yaml"),
        Err(install::InstallError::InstallerUrl)
    );
    i.installer_url = Some("http://download.example/install-server.sh".to_owned());
    assert_eq!(
        aws_quick_create_link(&i, "https://t.s3.amazonaws.com/a.yaml"),
        Err(install::InstallError::InstallerUrl)
    );
}

#[test]
fn the_aws_template_shows_the_hash_plainly_and_the_address_and_checks_the_installer() {
    let doc: Value = serde_norway::from_str(install::AWS_TEMPLATE).unwrap();
    let params = doc["Parameters"].as_mapping().unwrap();
    for (name, def) in params {
        assert!(
            def.get("NoEcho").is_none(),
            "{name:?}: a quick-create link does not fill NoEcho parameters"
        );
    }
    for name in [
        "Domain",
        "FilesDomain",
        "SetupTokenSha256",
        "InstallerUrl",
        "InstallerSha256",
        "CliUrl",
        "CliSha256",
        "Image",
        "InstanceType",
        "VolumeSize",
        "ServerName",
    ] {
        assert!(params.contains_key(name), "{name}");
    }
    assert!(doc["Outputs"].get("PublicIp").is_some());
    assert!(doc["Outputs"].get("InstanceId").is_some());
    assert_eq!(doc["Resources"]["ServerAddress"]["Type"], "AWS::EC2::EIP");
    assert!(install::AWS_TEMPLATE.contains("sha256sum -c"));
    assert!(install::AWS_TEMPLATE.contains("${InstallerSha256}"));
}

// --- Helm and the own server ----------------------------------------------------------------------

#[test]
fn the_helm_line_never_holds_the_hash() {
    let i = install();
    let line = helm::helm_command(&i);
    assert_eq!(
        line,
        format!(
            "helm install wrapt https://laptop.example:8080/move/wrapt-chart.tgz -n wrapt \
             --create-namespace --set address=https://wrapt.example.com \
             --set-file setupTokenSha256={SETUP_FILE_NAME}"
        )
    );
    assert!(!line.contains(&hash()) && !line.contains(CODE));
    assert_eq!(helm::setup_file(&i), format!("{}\n", hash()));
}

#[test]
fn the_own_server_command_pipes_the_installer_and_passes_the_hash() {
    let mut i = install();
    let line = own_server_command(&i);
    assert_eq!(
        line,
        format!(
            "curl -fsSL https://download.example/install-server.sh | sudo sh -s -- \
             --domain wrapt.example.com --setup-token-sha256 {} \
             --cli-url https://download.example/wrapt --cli-sha256 {CLI_SHA}",
            hash()
        )
    );
    assert!(!line.contains(CODE));
    i.home_network = true;
    i.image = Some("registry.example/wrapt:1".to_owned());
    i.files_domain = "assets.example.com".to_owned();
    let line = own_server_command(&i);
    assert!(line.contains("--files-domain assets.example.com"), "{line}");
    assert!(
        line.ends_with("--image registry.example/wrapt:1 --home-network"),
        "{line}"
    );
}

#[test]
fn without_an_installer_address_the_command_embeds_the_script() {
    let mut i = install();
    i.installer_url = None;
    let line = own_server_command(&i);
    assert!(
        line.starts_with("sudo sh -s -- --domain wrapt.example.com "),
        "{line}"
    );
    assert!(line.contains("<<'WRAPT_INSTALLER'\n"), "{line}");
    assert!(line.ends_with("\nWRAPT_INSTALLER"), "{line}");
    assert!(line.contains(INSTALLER));
    assert!(!INSTALLER.lines().any(|l| l == "WRAPT_INSTALLER"));
}

// --- the chart -----------------------------------------------------------------------------------

struct Entry {
    name: String,
    mode: u64,
    mtime: u64,
    uid: u64,
    gid: u64,
    body: String,
}

fn untar(gz: &[u8]) -> Vec<Entry> {
    let mut tar = Vec::new();
    flate2::read::GzDecoder::new(gz)
        .read_to_end(&mut tar)
        .expect("a gzip stream");
    let octal = |field: &[u8]| {
        let text: String = field
            .iter()
            .take_while(|b| **b != 0 && **b != b' ')
            .map(|b| *b as char)
            .collect();
        u64::from_str_radix(text.trim(), 8).unwrap_or(0)
    };
    let mut out = Vec::new();
    let mut at = 0;
    while at + 512 <= tar.len() {
        let header = &tar[at..at + 512];
        if header.iter().all(|b| *b == 0) {
            break;
        }
        assert_eq!(&header[257..262], b"ustar");
        let name = String::from_utf8(
            header[..100]
                .iter()
                .copied()
                .take_while(|b| *b != 0)
                .collect(),
        )
        .unwrap();
        let size = usize::try_from(octal(&header[124..136])).unwrap();
        let sum: u64 = header
            .iter()
            .enumerate()
            .map(|(i, b)| {
                if (148..156).contains(&i) {
                    32
                } else {
                    u64::from(*b)
                }
            })
            .sum();
        assert_eq!(octal(&header[148..156]), sum, "checksum of {name}");
        out.push(Entry {
            name,
            mode: octal(&header[100..108]),
            mtime: octal(&header[136..148]),
            uid: octal(&header[108..116]),
            gid: octal(&header[116..124]),
            body: String::from_utf8(tar[at + 512..at + 512 + size].to_vec()).unwrap(),
        });
        at += 512 + size.div_ceil(512) * 512;
    }
    out
}

#[test]
fn the_chart_tarball_is_deterministic_and_carries_the_version() {
    let first = helm::chart_tgz();
    assert_eq!(&first[..2], &[0x1f, 0x8b], "gzip");
    assert_eq!(first, helm::build(env!("CARGO_PKG_VERSION")).as_slice());
    assert_eq!(helm::build("1.2.3"), helm::build("1.2.3"));
    assert_ne!(helm::build("1.2.3"), helm::build("1.2.4"));
    let entries = untar(first);
    let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
    for want in [
        "wrapt/Chart.yaml",
        "wrapt/values.yaml",
        "wrapt/templates/_helpers.tpl",
        "wrapt/templates/deployment.yaml",
        "wrapt/templates/ingress.yaml",
        "wrapt/templates/networkpolicy.yaml",
        "wrapt/templates/postgres.yaml",
        "wrapt/templates/pvc.yaml",
        "wrapt/templates/secret-database.yaml",
        "wrapt/templates/secret-keys.yaml",
        "wrapt/templates/secret-setup.yaml",
        "wrapt/templates/service.yaml",
    ] {
        assert!(names.contains(&want), "{want} in {names:?}");
    }
    let mut sorted = names.clone();
    sorted.sort_unstable();
    assert_eq!(names, sorted, "a fixed order");
    for e in &entries {
        assert_eq!(
            (e.mtime, e.uid, e.gid, e.mode),
            (0, 0, 0, 0o644),
            "{}",
            e.name
        );
    }
    let chart: Value = serde_norway::from_str(
        &entries
            .iter()
            .find(|e| e.name == "wrapt/Chart.yaml")
            .unwrap()
            .body,
    )
    .unwrap();
    assert_eq!(chart["name"], "wrapt");
    assert_eq!(chart["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(chart["appVersion"], env!("CARGO_PKG_VERSION"));
    let all: String = entries.iter().map(|e| e.body.as_str()).collect();
    assert!(!all.contains("@VERSION@") && !all.contains(CODE));
}

/// The chart's file named `name` (below `wrapt/`).
fn chart_file(name: &str) -> String {
    untar(helm::chart_tgz())
        .into_iter()
        .find(|e| e.name == format!("wrapt/{name}"))
        .unwrap_or_else(|| panic!("no {name}"))
        .body
}

#[test]
fn the_chart_sets_the_environment_of_target_env_and_keeps_secrets_off_the_command_line() {
    let deployment = chart_file("templates/deployment.yaml");
    // The runner-link settings sit under one switch, with the values of `target_env`.
    let block = deployment
        .split("{{- if .Values.runnerLinks }}")
        .nth(1)
        .and_then(|rest| rest.split("{{- end }}").next())
        .expect("the runnerLinks block");
    let lines: Vec<&str> = block.lines().map(str::trim).collect();
    for (name, value) in wrapt_relocation_api::chart_target_env("https://ADDRESS") {
        let at = lines
            .iter()
            .position(|l| *l == format!("- name: {name}"))
            .unwrap_or_else(|| panic!("{name} missing: {block}"));
        let line = lines[at + 1];
        if value == "https://ADDRESS" {
            assert_eq!(line, "value: {{ include \"wrapt.address\" . | quote }}");
        } else {
            assert_eq!(line, format!("value: {value}"));
        }
    }
    assert_eq!(
        block.matches("- name:").count(),
        2,
        "exactly target_env: {block}"
    );
    // The keys Secret is made once and kept, and the hash is never in a command or argument list.
    let keys = chart_file("templates/secret-keys.yaml");
    assert!(keys.contains("lookup \"v1\" \"Secret\""), "{keys}");
    assert!(keys.contains("helm.sh/resource-policy: keep"));
    for file in ["templates/deployment.yaml", "templates/postgres.yaml"] {
        let text = chart_file(file);
        assert!(
            !text.contains("setupTokenSha256 }}\"")
                && !text.to_lowercase().contains("--setup-token"),
            "{file}"
        );
    }
}

/// Runs `helm template wrapt <chart> <args>`: `Ok(stdout)` on success, `Err(stderr)` on a failed
/// run, and `None` (a skipped test) when `helm` cannot be started. In CI that is a failure.
#[allow(clippy::print_stderr)]
fn run_helm(chart: &Path, args: &[&str]) -> Option<Result<String, String>> {
    let Ok(output) = Command::new("helm")
        .arg("template")
        .arg("wrapt")
        .arg(chart)
        .args(args)
        .output()
    else {
        assert!(
            std::env::var_os("CI").is_none(),
            "helm is not on PATH but CI is set: the chart tests must run in CI"
        );
        eprintln!("skipping: helm is not on PATH");
        return None;
    };
    Some(if output.status.success() {
        Ok(String::from_utf8(output.stdout).unwrap())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).into_owned())
    })
}

/// The served chart, written to a temporary directory (the chart itself is `<dir>/wrapt`).
fn served_chart() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for entry in untar(helm::chart_tgz()) {
        let path = dir.path().join(&entry.name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, entry.body).unwrap();
    }
    dir
}

/// Today's chart: the served chart with the three templates the runner-link route changes put back
/// as they were before it, and the network policy removed.
fn todays_chart() -> tempfile::TempDir {
    let dir = served_chart();
    let templates = dir.path().join("wrapt/templates");
    for (name, body) in [
        (
            "deployment.yaml",
            include_str!("fixtures/chart-before-runner-link/deployment.yaml"),
        ),
        (
            "ingress.yaml",
            include_str!("fixtures/chart-before-runner-link/ingress.yaml"),
        ),
        (
            "service.yaml",
            include_str!("fixtures/chart-before-runner-link/service.yaml"),
        ),
    ] {
        std::fs::write(templates.join(name), body).unwrap();
    }
    let _ = std::fs::remove_file(templates.join("networkpolicy.yaml"));
    dir
}

fn parse_docs(text: &str) -> Vec<Value> {
    serde_norway::Deserializer::from_str(text)
        .map(|d| serde::Deserialize::deserialize(d).unwrap())
        .filter(|v: &Value| !v.is_null())
        .collect()
}

/// The served chart rendered with the address and the setup hash, plus `extra` arguments.
fn helm_template(extra: &[&str]) -> Option<Vec<Value>> {
    let dir = served_chart();
    let hash_file = dir.path().join("hash");
    std::fs::write(&hash_file, hash()).unwrap();
    let set_file = format!("setupTokenSha256={}", hash_file.display());
    let mut args = vec![
        "--set",
        "address=https://wrapt.example.com",
        "--set-file",
        set_file.as_str(),
    ];
    args.extend_from_slice(extra);
    let text = run_helm(&dir.path().join("wrapt"), &args)?
        .unwrap_or_else(|stderr| panic!("helm template failed: {stderr}"));
    Some(parse_docs(&text))
}

fn of_kind<'a>(docs: &'a [Value], kind: &str) -> Vec<&'a Value> {
    docs.iter().filter(|d| d["kind"] == kind).collect()
}

#[test]
fn rendered_by_helm_the_chart_matches_target_env_the_address_and_the_database_choice() {
    // Helm is not installed in every CI image: the structural test above always runs.
    let Some(docs) = helm_template(&[]) else {
        return;
    };
    let deployment = of_kind(&docs, "Deployment")[0];
    let server = deployment["spec"]["template"]["spec"]["containers"]
        .as_sequence()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "server")
        .unwrap();
    let env: BTreeMap<String, String> = server["env"]
        .as_sequence()
        .unwrap()
        .iter()
        .filter_map(|e| {
            Some((
                e["name"].as_str()?.to_owned(),
                e["value"].as_str()?.to_owned(),
            ))
        })
        .collect();
    for (name, value) in wrapt_relocation_api::chart_target_env("https://wrapt.example.com") {
        assert_eq!(env.get(name), Some(&value), "{name}");
    }
    // Both hosts are in the Ingress, the app on 8080 and the files on 8090.
    let ingress = of_kind(&docs, "Ingress")[0];
    let rules = ingress["spec"]["rules"].as_sequence().unwrap();
    assert_eq!(rules[0]["host"], "wrapt.example.com");
    assert_eq!(rules[1]["host"], "files.wrapt.example.com");
    assert_eq!(
        rules[0]["http"]["paths"][0]["backend"]["service"]["port"]["number"],
        8080
    );
    assert_eq!(
        rules[1]["http"]["paths"][0]["backend"]["service"]["port"]["number"],
        8090
    );
    // The hash is in the setup Secret and in no argument list.
    let secrets = of_kind(&docs, "Secret");
    let setup = secrets
        .iter()
        .find(|s| {
            s["metadata"]["name"]
                .as_str()
                .is_some_and(|n| n.ends_with("-setup"))
        })
        .expect("the setup Secret");
    assert_eq!(
        setup["stringData"]["WRAPT__IDENTITY__SETUP_TOKEN_SHA256"],
        hash().as_str()
    );
    for doc in of_kind(&docs, "Deployment")
        .into_iter()
        .chain(of_kind(&docs, "StatefulSet"))
    {
        assert!(!serde_norway::to_string(doc).unwrap().contains(&hash()));
    }
    // PostgreSQL runs in the cluster by default, and not when the database is the admin's own.
    assert_eq!(of_kind(&docs, "StatefulSet").len(), 1);
    let external = helm_template(&[
        "--set",
        "database.mode=external",
        "--set",
        "database.existingSecret=my-database",
    ])
    .unwrap();
    assert!(of_kind(&external, "StatefulSet").is_empty());
    let text = serde_norway::to_string(&external).unwrap();
    assert!(text.contains("my-database"), "{text}");
}

#[test]
fn rendered_by_helm_an_external_database_needs_only_the_named_secret() {
    // The secret the generated command names, with no database.url: the chart reads the keys
    // `url` and `migrator-url` from it and makes no secret of its own.
    let Some(docs) = helm_template(&[
        "--set",
        "database.mode=external",
        "--set",
        "database.existingSecret=wrapt-database",
    ]) else {
        return;
    };
    assert!(of_kind(&docs, "StatefulSet").is_empty());
    assert!(
        of_kind(&docs, "Secret")
            .iter()
            .all(|d| d["metadata"]["name"] != "wrapt-database"),
        "the chart must not make the admin's secret"
    );
    let text = serde_norway::to_string(&docs).unwrap();
    assert!(text.contains("name: wrapt-database"), "{text}");
    assert!(text.contains("key: url"), "{text}");
    assert!(text.contains("key: migrator-url"), "{text}");
}

#[test]
fn without_a_hash_no_setup_secret_is_made() {
    let Some(docs) = helm_template_without_hash() else {
        return;
    };
    assert!(!of_kind(&docs, "Secret").iter().any(|s| {
        s["metadata"]["name"]
            .as_str()
            .is_some_and(|n| n.ends_with("-setup"))
    }));
}

fn helm_template_without_hash() -> Option<Vec<Value>> {
    let dir = served_chart();
    let text = run_helm(
        &dir.path().join("wrapt"),
        &["--set", "address=https://wrapt.example.com"],
    )?
    .unwrap_or_else(|stderr| panic!("helm template failed: {stderr}"));
    Some(parse_docs(&text))
}

/// What Go's text/template leaves of `text` when `.Values.runnerLinks` is false: every block that
/// opens with `if .Values.runnerLinks` or `if and .Values.runnerLinks ...` is dropped, with the
/// whitespace a `{{-` before it and a `-}}` after its `end` trim. Everything else is kept as is.
fn strip_runner_links(text: &str) -> String {
    /// The action starting at `at` (`{{ ... }}`): its end, its trimmed content, and the two trim marks.
    fn action(text: &str, at: usize) -> Option<(usize, &str, bool, bool)> {
        let rest = &text[at..];
        if !rest.starts_with("{{") {
            return None;
        }
        let close = rest.find("}}")? + 2;
        let inner = &rest[2..close - 2];
        let left = inner.starts_with('-') && inner[1..].starts_with(char::is_whitespace);
        let right = inner.ends_with('-') && inner[..inner.len() - 1].ends_with(char::is_whitespace);
        let inner = if left { &inner[1..] } else { inner };
        let inner = if right {
            &inner[..inner.len() - 1]
        } else {
            inner
        };
        Some((at + close, inner.trim(), left, right))
    }
    let opens = |content: &str| {
        matches!(
            content.split_whitespace().next(),
            Some("if" | "with" | "range" | "define" | "block")
        )
    };
    let is_runner_links = |content: &str| {
        content == "if .Values.runnerLinks" || content.starts_with("if and .Values.runnerLinks ")
    };
    let ws = |c: char| matches!(c, ' ' | '\t' | '\r' | '\n');
    let mut out = String::new();
    let mut at = 0;
    while at < text.len() {
        let Some(start) = text[at..].find("{{").map(|i| at + i) else {
            out.push_str(&text[at..]);
            break;
        };
        out.push_str(&text[at..start]);
        let (end, content, left, _) = action(text, start).expect("an unclosed action");
        if !is_runner_links(content) {
            out.push_str(&text[start..end]);
            at = end;
            continue;
        }
        if left {
            out.truncate(out.trim_end_matches(ws).len());
        }
        let mut depth = 1;
        let mut cursor = end;
        loop {
            let next = text[cursor..]
                .find("{{")
                .map(|i| cursor + i)
                .expect("a runnerLinks block without its end");
            let (after, content, _, right) = action(text, next).expect("an unclosed action");
            cursor = after;
            let word = content.split_whitespace().next();
            if opens(content) {
                depth += 1;
            } else if word == Some("else") && depth == 1 {
                panic!("an else at the stripped block's own depth is not supported");
            } else if word == Some("end") {
                depth -= 1;
                if depth == 0 {
                    if right {
                        cursor +=
                            text[cursor..].len() - text[cursor..].trim_start_matches(ws).len();
                    }
                    break;
                }
            }
        }
        at = cursor;
    }
    out
}

#[test]
fn strip_runner_links_removes_false_blocks_like_go() {
    assert_eq!(
        strip_runner_links("a:\n  {{- if .Values.runnerLinks }}\n  b: 1\n  {{- end }}\nc: 2\n"),
        "a:\nc: 2\n"
    );
    assert_eq!(
        strip_runner_links(
            "a:\n  {{- if .Values.runnerLinks }}\n  {{- if .Values.y }}y{{- end }}\n  b: 1\n  {{- end }}\nc: 2\n"
        ),
        "a:\nc: 2\n"
    );
    let outside = "a:\n  {{- if .Values.other }}o{{- end }}\nc: 2\n";
    assert_eq!(strip_runner_links(outside), outside);
    assert_eq!(
        strip_runner_links(
            "a:\n  {{- if and .Values.runnerLinks .Values.p }}\n  b: 1\n  {{- end }}\nc: 2\n"
        ),
        "a:\nc: 2\n"
    );
    assert_eq!(
        strip_runner_links("a:\n{{ if .Values.runnerLinks }}x{{ end -}}\n  c: 2\n"),
        "a:\nc: 2\n"
    );
    assert_eq!(strip_runner_links("no blocks\n"), "no blocks\n");
}

/// The `server` container of the first Deployment.
fn server_container(docs: &[Value]) -> &Value {
    of_kind(docs, "Deployment")[0]["spec"]["template"]["spec"]["containers"]
        .as_sequence()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "server")
        .unwrap()
}

fn env_of(container: &Value) -> BTreeMap<String, String> {
    container["env"]
        .as_sequence()
        .unwrap()
        .iter()
        .filter_map(|e| {
            Some((
                e["name"].as_str()?.to_owned(),
                e["value"].as_str()?.to_owned(),
            ))
        })
        .collect()
}

fn ingress_paths(docs: &[Value]) -> Vec<(String, Value)> {
    let mut out = Vec::new();
    for ingress in of_kind(docs, "Ingress") {
        for rule in ingress["spec"]["rules"].as_sequence().unwrap() {
            let host = rule["host"].as_str().unwrap_or_default().to_owned();
            for path in rule["http"]["paths"].as_sequence().unwrap() {
                out.push((host.clone(), path.clone()));
            }
        }
    }
    out
}

fn service<'a>(docs: &'a [Value], name: &str) -> Option<&'a Value> {
    of_kind(docs, "Service")
        .into_iter()
        .find(|s| s["metadata"]["name"] == name)
}

#[test]
fn with_runner_links_the_ingress_routes_exactly_the_link_path_to_its_own_service() {
    let Some(docs) = helm_template(&[]) else {
        return;
    };
    let paths = ingress_paths(&docs);
    let others: Vec<&(String, Value)> = paths.iter().filter(|(_, p)| p["path"] != "/").collect();
    // Exactly the three runner paths (spelled out here as the oracle), all Exact, all to the
    // sandbox listener's own Service on the app host.
    let want: BTreeSet<&str> = [
        "/api/internal/runner-link/v1",
        "/api/internal/runner-pairing/v1/claim",
        "/api/internal/runner-pairing/v1/status",
    ]
    .into_iter()
    .collect();
    assert_eq!(
        others.len(),
        3,
        "exactly three paths that are not /: {paths:?}"
    );
    let got: BTreeSet<&str> = others
        .iter()
        .map(|(_, p)| p["path"].as_str().unwrap())
        .collect();
    assert_eq!(got, want, "{paths:?}");
    for (host, path) in &others {
        assert_eq!(host, "wrapt.example.com");
        assert_eq!(path["pathType"], "Exact");
        assert_eq!(path["backend"]["service"]["name"], "wrapt-runner-link");
        assert_eq!(path["backend"]["service"]["port"]["number"], 8081);
    }

    let ports = |name: &str| {
        service(&docs, name).unwrap_or_else(|| panic!("no Service {name}"))["spec"]["ports"]
            .as_sequence()
            .unwrap()
            .clone()
    };
    assert_eq!(ports("wrapt").len(), 1);
    assert_eq!(ports("wrapt")[0]["port"], 8080);
    assert_eq!(ports("wrapt-files").len(), 1);
    assert_eq!(ports("wrapt-files")[0]["port"], 8090);
    let link = ports("wrapt-runner-link");
    assert_eq!(link.len(), 1);
    assert_eq!(link[0]["name"], "link");
    assert_eq!(link[0]["port"], 8081);
    assert_eq!(link[0]["targetPort"], "link");
    let link_service = service(&docs, "wrapt-runner-link").unwrap();
    let kind = &link_service["spec"]["type"];
    assert!(kind.is_null() || kind == "ClusterIP", "{kind:?}");
    assert_eq!(
        link_service["spec"]["selector"],
        service(&docs, "wrapt").unwrap()["spec"]["selector"]
    );

    let Some(docs) = helm_template(&["--set", "runnerLinks=false"]) else {
        return;
    };
    let paths = ingress_paths(&docs);
    assert_eq!(paths.len(), 2, "{paths:?}");
    assert!(paths.iter().all(|(_, p)| p["path"] == "/"), "{paths:?}");
    assert!(service(&docs, "wrapt-runner-link").is_none());
}

#[test]
fn the_proxy_peers_reach_the_server_only_with_runner_links_and_a_named_list() {
    let name = wrapt_relocation_api::PROXY_PEERS;
    let peers = |extra: &[&str]| -> Option<Option<String>> {
        let docs = helm_template(extra)?;
        Some(env_of(server_container(&docs)).get(name).cloned())
    };
    let Some(named) = peers(&[
        "--set-json",
        r#"runnerLinkProxyPeers=["10.0.0.0/24","192.0.2.10/32"]"#,
    ]) else {
        return;
    };
    assert_eq!(named.as_deref(), Some("10.0.0.0/24,192.0.2.10/32"));
    // Not by default.
    assert_eq!(peers(&[]), Some(None));
    // The NetworkPolicy alone proves nothing about the proxy: no trust follows from it.
    let from_json = r#"runnerLinkNetworkPolicy.from=[{"namespaceSelector":{"matchLabels":{"kubernetes.io/metadata.name":"ingress-nginx"}}}]"#;
    assert_eq!(
        peers(&[
            "--set",
            "runnerLinkNetworkPolicy.enabled=true",
            "--set-json",
            from_json,
        ]),
        Some(None)
    );
    // Without runner links the list is not rendered either.
    assert_eq!(
        peers(&[
            "--set",
            "runnerLinks=false",
            "--set-json",
            r#"runnerLinkProxyPeers=["10.0.0.0/24"]"#,
        ]),
        Some(None)
    );
}

#[test]
fn the_sandbox_listener_binds_all_addresses_only_with_runner_links() {
    let Some(docs) = helm_template(&[]) else {
        return;
    };
    let server = server_container(&docs);
    let env = env_of(server);
    for (name, value) in wrapt_relocation_api::chart_target_env("https://wrapt.example.com") {
        assert_eq!(env.get(name), Some(&value), "{name}");
    }
    assert_eq!(
        env.get("WRAPT__SERVER__SANDBOX_LISTEN").map(String::as_str),
        Some("0.0.0.0:8081")
    );
    let has_link = server["ports"]
        .as_sequence()
        .unwrap()
        .iter()
        .any(|p| p["name"] == "link" && p["containerPort"] == 8081);
    assert!(has_link, "{:?}", server["ports"]);
    for doc in &docs {
        let text = serde_norway::to_string(doc).unwrap();
        assert!(!text.contains("hostPort"), "{text}");
    }

    let dir = served_chart();
    let Some(Ok(text)) = run_helm(
        &dir.path().join("wrapt"),
        &[
            "--set",
            "address=https://wrapt.example.com",
            "--set",
            "runnerLinks=false",
        ],
    ) else {
        return;
    };
    let docs = parse_docs(&text);
    let server = server_container(&docs);
    let env = env_of(server);
    assert!(!env.contains_key("WRAPT__SERVER__SANDBOX_LISTEN"));
    assert!(!env.contains_key("WRAPT__THREADS__PAIRING__CORE_URL"));
    let ports: Vec<(String, i64)> = server["ports"]
        .as_sequence()
        .unwrap()
        .iter()
        .map(|p| {
            (
                p["name"].as_str().unwrap().to_owned(),
                p["containerPort"].as_i64().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        ports,
        [("app".to_owned(), 8080), ("files".to_owned(), 8090)]
    );
    assert!(
        !text.contains("8081"),
        "8081 in the output without runner links"
    );
}

/// `text` without the keys Secret, whose values are random on every render.
fn without_random_keys(text: &str) -> String {
    text.split("\n---\n")
        .filter(|doc| !doc.contains("# Source: wrapt/templates/secret-keys.yaml"))
        .collect::<Vec<_>>()
        .join("\n---\n")
}

#[test]
fn without_runner_links_the_chart_renders_todays_bytes() {
    // (1) The template text: with the runnerLinks blocks removed, each file is today's file.
    let before = |name: &str| match name {
        "deployment.yaml" => include_str!("fixtures/chart-before-runner-link/deployment.yaml"),
        "ingress.yaml" => include_str!("fixtures/chart-before-runner-link/ingress.yaml"),
        _ => include_str!("fixtures/chart-before-runner-link/service.yaml"),
    };
    for name in ["deployment.yaml", "ingress.yaml", "service.yaml"] {
        assert_eq!(
            strip_runner_links(&chart_file(&format!("templates/{name}"))),
            strip_runner_links(before(name)),
            "{name}"
        );
    }
    assert!(
        strip_runner_links(&chart_file("templates/networkpolicy.yaml"))
            .trim_matches(|c: char| matches!(c, ' ' | '\t' | '\r' | '\n'))
            .is_empty()
    );

    // (2) The rendered output, byte for byte, under three sets of values.
    let served = served_chart();
    let today = todays_chart();
    let hash_file = served.path().join("hash");
    std::fs::write(&hash_file, hash()).unwrap();
    let set_file = format!("setupTokenSha256={}", hash_file.display());
    let base = [
        "--set",
        "address=https://wrapt.example.com",
        "--set",
        "runnerLinks=false",
    ];
    let with_hash: Vec<&str> = base
        .iter()
        .copied()
        .chain(["--set-file", &set_file])
        .collect();
    let external: Vec<&str> = with_hash
        .iter()
        .copied()
        .chain([
            "--set",
            "database.mode=external",
            "--set",
            "database.existingSecret=wrapt-database",
        ])
        .collect();
    for (label, args) in [
        ("with a hash", with_hash),
        ("with an external database", external),
        ("without a hash", base.to_vec()),
    ] {
        let Some(a) = run_helm(&served.path().join("wrapt"), &args) else {
            return;
        };
        let b = run_helm(&today.path().join("wrapt"), &args).unwrap();
        let (a, b) = (
            without_random_keys(&a.unwrap()),
            without_random_keys(&b.unwrap()),
        );
        if a != b {
            let line = a.lines().zip(b.lines()).position(|(x, y)| x != y);
            panic!(
                "{label}: the rendered chart differs from today's; first different line {line:?}\nserved: {:?}\ntoday: {:?}",
                line.and_then(|n| a.lines().nth(n)),
                line.and_then(|n| b.lines().nth(n)),
            );
        }
    }
}

#[test]
fn the_network_policy_is_opt_in_and_admits_only_the_named_peers_to_the_link_port() {
    let Some(docs) = helm_template(&[]) else {
        return;
    };
    assert!(of_kind(&docs, "NetworkPolicy").is_empty());

    let from_json = r#"runnerLinkNetworkPolicy.from=[{"namespaceSelector":{"matchLabels":{"kubernetes.io/metadata.name":"ingress-nginx"}}}]"#;
    let from: Value = serde_norway::from_str(
        r#"[{"namespaceSelector":{"matchLabels":{"kubernetes.io/metadata.name":"ingress-nginx"}}}]"#,
    )
    .unwrap();
    let enabled = [
        "--set",
        "runnerLinkNetworkPolicy.enabled=true",
        "--set-json",
        from_json,
    ];
    let docs = helm_template(&enabled).unwrap();
    let policies = of_kind(&docs, "NetworkPolicy");
    assert_eq!(policies.len(), 1);
    let policy = policies[0];
    assert_eq!(policy["metadata"]["name"], "wrapt-runner-link");
    assert_eq!(
        policy["spec"]["podSelector"]["matchLabels"],
        of_kind(&docs, "Deployment")[0]["spec"]["selector"]["matchLabels"]
    );
    assert_eq!(
        policy["spec"]["policyTypes"],
        serde_norway::from_str::<Value>("[Ingress]").unwrap()
    );
    let rules = policy["spec"]["ingress"].as_sequence().unwrap();
    assert_eq!(rules.len(), 2, "{rules:?}");
    assert!(rules[0].get("from").is_none(), "{:?}", rules[0]);
    assert_eq!(
        rules[0]["ports"],
        serde_norway::from_str::<Value>("[{port: app}, {port: files}]").unwrap()
    );
    assert_eq!(rules[1]["from"], from);
    assert_eq!(
        rules[1]["ports"],
        serde_norway::from_str::<Value>("[{port: link}]").unwrap()
    );

    let mut off: Vec<&str> = enabled.to_vec();
    off.extend(["--set", "runnerLinks=false"]);
    let docs = helm_template(&off).unwrap();
    assert!(of_kind(&docs, "NetworkPolicy").is_empty());

    let dir = served_chart();
    let Some(result) = run_helm(
        &dir.path().join("wrapt"),
        &[
            "--set",
            "address=https://wrapt.example.com",
            "--set",
            "runnerLinkNetworkPolicy.enabled=true",
        ],
    ) else {
        return;
    };
    let stderr = result.expect_err("enabled with no `from` must fail");
    assert!(
        stderr.contains("runnerLinkNetworkPolicy.from must name the ingress controller's pods"),
        "{stderr}"
    );
}

// --- the routes ----------------------------------------------------------------------------------

async fn get(path: &str) -> (StatusCode, header::HeaderMap, Vec<u8>) {
    let response = wrapt_relocation::servers::assets_router()
        .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let body = http_body_util::BodyExt::collect(response.into_body())
        .await
        .unwrap()
        .to_bytes()
        .to_vec();
    (status, headers, body)
}

#[tokio::test]
async fn the_three_routes_answer_publicly_with_the_right_content_types() {
    let (status, headers, body) = get("/move/install-server.sh").await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        headers[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("text/x-shellscript")
    );
    assert_eq!(body, INSTALLER.as_bytes());

    let (status, headers, body) = get("/move/aws-wrapt.yaml").await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        headers[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("application/yaml")
    );
    assert_eq!(body, install::AWS_TEMPLATE.as_bytes());

    let (status, headers, body) = get("/move/wrapt-chart.tgz").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[header::CONTENT_TYPE], "application/gzip");
    assert_eq!(body, helm::chart_tgz());
    for path in [
        "/move/install-server.sh",
        "/move/aws-wrapt.yaml",
        "/move/wrapt-chart.tgz",
    ] {
        let (_, headers, _) = get(path).await;
        assert!(
            !headers[header::CACHE_CONTROL]
                .to_str()
                .unwrap()
                .contains("no-store"),
            "{path}"
        );
    }
    assert_eq!(get("/move/nothing").await.0, StatusCode::NOT_FOUND);
}

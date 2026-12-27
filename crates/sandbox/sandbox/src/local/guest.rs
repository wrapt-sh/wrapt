//! Typed commands; untrusted paths and all file contents stay out of shell code.

use crate::provider::RuntimeOwner;

pub const PUT_FILE_SCRIPT: &str = r#"set -eu
dir=$(dirname "$1")
mkdir -p "$dir"
if [ "$(findmnt -n -o FSTYPE --target "$dir")" != tmpfs ]; then
  echo 'runtime path is not on tmpfs' >&2
  exit 3
fi
umask 077
tmp=$(mktemp "$dir/.wrapt-put.XXXXXX")
cat > "$tmp"
chown "$2:$2" "$tmp"
chmod "$3" "$tmp"
mv -f "$tmp" "$1""#;

pub const COPY_SCRIPT: &str = r#"set -eu
if [ -f /snap/snapshot.json ] && jq -e --arg token "$2" '.token == $token' /snap/snapshot.json >/dev/null 2>&1; then
  exit 0
fi
find /snap -mindepth 1 -maxdepth 1 -exec rm -rf -- {} +
mkdir /snap/data
find /ws -mindepth 1 -maxdepth 1 ! -name .harness-workspace.json -exec cp -a -t /snap/data -- {} +
printf '%s\n' "$1" > /snap/snapshot.json.tmp
mv -f /snap/snapshot.json.tmp /snap/snapshot.json"#;

pub const RESTORE_SCRIPT: &str = r#"set -eu
if [ -f /ws/.harness-workspace.json ] && jq -e --arg token "$2" '.token == $token' /ws/.harness-workspace.json >/dev/null 2>&1; then
  exit 0
fi
find /ws -mindepth 1 -maxdepth 1 -exec rm -rf -- {} +
cp -a /snap/data/. /ws/
rm -f /ws/.harness-workspace.json
printf '%s\n' "$1" > /ws/.harness-workspace.json.tmp
mv -f /ws/.harness-workspace.json.tmp /ws/.harness-workspace.json"#;

pub const READ_SNAPSHOT_SCRIPT: &str =
    "set -eu\nif [ -f /snap/snapshot.json ]; then cat /snap/snapshot.json; fi";
pub const READ_WORKSPACE_SCRIPT: &str =
    "set -eu\nif [ -f /ws/.harness-workspace.json ]; then cat /ws/.harness-workspace.json; fi";
pub const LIST_FILES_SCRIPT: &str = r#"set -eu
cd "$1"
find . -type f -exec sh -c 'for file do printf "%s\0" "${file#./}"; od -An -v -tx1 < "$file" | tr -d " \n"; printf "\0"; done' sh {} +"#;
const MARK_ATTACHED_SCRIPT: &str = "set -eu\nmkdir -p /run/wrapt\n[ \"$(findmnt -n -o FSTYPE --target /run/wrapt)\" = tmpfs ]\n: > /run/wrapt/.sandbox-attached";
#[cfg(any(test, feature = "testing"))]
const WRITE_DATA_SCRIPT: &str = "set -eu\nmkdir -p \"$(dirname \"$1\")\"\ncat > \"$1\"";

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum GuestOp {
    WaitReady {
        timeout_secs: u32,
    },
    FailedUnits,
    ApplyEnvironment,
    RestartDocker,
    PutFile {
        path: String,
        owner: RuntimeOwner,
        mode: u32,
    },
    RemoveFiles {
        paths: Vec<String>,
    },
    MarkAttached,
    IsAttached,
    /// Long-lived control-plane relay only; never used by the lifecycle.
    Relay,
    /// Contract probe only; never used by the lifecycle.
    #[cfg(any(test, feature = "testing"))]
    ReadFile {
        path: String,
    },
    /// Contract probe only. rel must be normalized under /data.
    #[cfg(any(test, feature = "testing"))]
    WriteDataFile {
        rel: String,
    },
}

fn words(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|s| (*s).into()).collect()
}
/// The guest command by its new name, else by the names an image built before the renames has
/// (ADR-0113, ADR-0124, removed in WR3). `exec` keeps stdin and stdout attached.
const APPLY_ENVIRONMENT_SCRIPT: &str = "if command -v wrapt-apply-environment >/dev/null 2>&1; \
    then exec wrapt-apply-environment; \
    elif command -v workplace-apply-environment >/dev/null 2>&1; \
    then sed -e 's/\"wrapt_url\"/\"workplace_url\"/' -e 's/\"wrapt_mcp_url\"/\"workplace_mcp_url\"/' | workplace-apply-environment; \
    else sed -e 's/\"wrapt_url\"/\"harness_url\"/' -e 's/\"wrapt_mcp_url\"/\"harness_mcp_url\"/' | harness-apply-environment; fi"; // legacy (ADR-0124): removed in WR3 (an old guest validator rejects the new field names)
const IS_ATTACHED_SCRIPT: &str = "test -e /run/wrapt/.sandbox-attached \
    || test -e /run/workplace/.sandbox-attached"; // legacy (ADR-0124): removed in WR3
const RELAY_SCRIPT: &str = "if [ -x /usr/local/bin/wrapt-threadd ]; \
    then exec /usr/local/bin/wrapt-threadd relay; \
    elif [ -x /usr/local/bin/workplace-threadd ]; \
    then exec /usr/local/bin/workplace-threadd relay; \
    else exec /usr/local/bin/harness-threadd relay; fi"; // legacy (ADR-0124): removed in WR3

fn shell(script: &str, args: Vec<String>) -> Vec<String> {
    let mut argv = words(&["sh", "-c", script, "sh"]);
    argv.extend(args);
    argv
}

impl GuestOp {
    pub fn argv(&self) -> Vec<String> {
        match self {
            Self::WaitReady { timeout_secs } => vec![
                "timeout".into(),
                timeout_secs.to_string(),
                "systemctl".into(),
                "is-system-running".into(),
                "--wait".into(),
            ],
            Self::FailedUnits => words(&["systemctl", "--failed", "--no-legend", "--plain"]),
            Self::ApplyEnvironment => words(&["sh", "-c", APPLY_ENVIRONMENT_SCRIPT]),
            Self::RestartDocker => words(&["systemctl", "restart", "docker"]),
            Self::PutFile { path, owner, mode } => shell(
                PUT_FILE_SCRIPT,
                vec![path.clone(), owner.to_string(), format!("{mode:04o}")],
            ),
            Self::RemoveFiles { paths } => {
                let mut argv = words(&["rm", "-f", "--"]);
                argv.extend(paths.clone());
                argv
            }
            Self::MarkAttached => words(&["sh", "-c", MARK_ATTACHED_SCRIPT]),
            // The marker of a container started before the rename lives under /run/workplace.
            Self::IsAttached => words(&["sh", "-c", IS_ATTACHED_SCRIPT]),
            Self::Relay => words(&["sh", "-c", RELAY_SCRIPT]),
            #[cfg(any(test, feature = "testing"))]
            Self::ReadFile { path } => vec!["cat".into(), "--".into(), path.clone()],
            #[cfg(any(test, feature = "testing"))]
            Self::WriteDataFile { rel } => shell(WRITE_DATA_SCRIPT, vec![format!("/data/{rel}")]),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum HelperOp {
    CopyWorkspaceToSnapshot {
        token: String,
        source: String,
        created_at: String,
    },
    RestoreSnapshotToWorkspace {
        token: String,
        from: String,
    },
    ReadSnapshotMarker,
    ReadWorkspaceMarker,
    /// Contract probe; output is NUL-delimited relative path, hex bytes, repeated.
    #[cfg(any(test, feature = "testing"))]
    ListFiles {
        root: String,
    },
}

impl HelperOp {
    pub fn argv(&self) -> Vec<String> {
        match self {
            Self::CopyWorkspaceToSnapshot {
                token,
                source,
                created_at,
            } => shell(
                COPY_SCRIPT,
                vec![
                    serde_json::json!({"token":token,"source":source,"created_at":created_at})
                        .to_string(),
                    token.clone(),
                ],
            ),
            Self::RestoreSnapshotToWorkspace { token, from } => shell(
                RESTORE_SCRIPT,
                vec![
                    serde_json::json!({"token":token,"from":from}).to_string(),
                    token.clone(),
                ],
            ),
            Self::ReadSnapshotMarker => shell(READ_SNAPSHOT_SCRIPT, vec![]),
            Self::ReadWorkspaceMarker => shell(READ_WORKSPACE_SCRIPT, vec![]),
            #[cfg(any(test, feature = "testing"))]
            Self::ListFiles { root } => shell(LIST_FILES_SCRIPT, vec![root.clone()]),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn guest_argv_exact() {
        assert_eq!(
            GuestOp::WaitReady { timeout_secs: 120 }.argv(),
            ["timeout", "120", "systemctl", "is-system-running", "--wait"]
        );
        assert_eq!(
            GuestOp::FailedUnits.argv(),
            ["systemctl", "--failed", "--no-legend", "--plain"]
        );
        let apply = GuestOp::ApplyEnvironment.argv();
        assert_eq!(&apply[..3], ["sh", "-c", apply[2].as_str()]);
        // The new command first, then the names of earlier generations for an old image
        // (ADR-0113, ADR-0124, removed in WR3).
        let at = |needle: &str| apply[2].find(needle).unwrap_or_else(|| panic!("{needle}"));
        assert!(apply[2].contains("exec wrapt-apply-environment"));
        assert!(apply[2].contains("| workplace-apply-environment"));
        assert!(apply[2].contains("| harness-apply-environment"));
        assert!(at("exec wrapt-apply") < at("| workplace-apply"));
        assert!(at("| workplace-apply") < at("| harness-apply"));
        assert_eq!(
            GuestOp::RestartDocker.argv(),
            ["systemctl", "restart", "docker"]
        );
        let attached = GuestOp::IsAttached.argv();
        assert_eq!(&attached[..2], ["sh", "-c"]);
        assert!(attached[2].contains("/run/wrapt/.sandbox-attached"));
        assert!(attached[2].contains("/run/workplace/.sandbox-attached"));
        assert_eq!(
            GuestOp::MarkAttached.argv(),
            [
                "sh",
                "-c",
                "set -eu\nmkdir -p /run/wrapt\n[ \"$(findmnt -n -o FSTYPE --target /run/wrapt)\" = tmpfs ]\n: > /run/wrapt/.sandbox-attached"
            ]
        );
        assert_eq!(
            GuestOp::ReadFile {
                path: "/data/a b".into()
            }
            .argv(),
            ["cat", "--", "/data/a b"]
        );
        assert_eq!(
            GuestOp::RemoveFiles {
                paths: vec!["/run/wrapt/a".into(), "/run/wrapt/b".into()]
            }
            .argv(),
            ["rm", "-f", "--", "/run/wrapt/a", "/run/wrapt/b"]
        );
        assert_eq!(
            GuestOp::PutFile {
                path: "/run/wrapt/auth.json".into(),
                owner: RuntimeOwner::Dev,
                mode: 0o600
            }
            .argv(),
            [
                "sh",
                "-c",
                "set -eu\ndir=$(dirname \"$1\")\nmkdir -p \"$dir\"\nif [ \"$(findmnt -n -o FSTYPE --target \"$dir\")\" != tmpfs ]; then\n  echo 'runtime path is not on tmpfs' >&2\n  exit 3\nfi\numask 077\ntmp=$(mktemp \"$dir/.wrapt-put.XXXXXX\")\ncat > \"$tmp\"\nchown \"$2:$2\" \"$tmp\"\nchmod \"$3\" \"$tmp\"\nmv -f \"$tmp\" \"$1\"",
                "sh",
                "/run/wrapt/auth.json",
                "dev",
                "0600"
            ]
        );
        assert_eq!(
            GuestOp::WriteDataFile {
                rel: "workspace/a b".into()
            }
            .argv(),
            [
                "sh",
                "-c",
                "set -eu\nmkdir -p \"$(dirname \"$1\")\"\ncat > \"$1\"",
                "sh",
                "/data/workspace/a b"
            ]
        );
    }
    #[test]
    fn helper_argv_exact() {
        assert_eq!(
            HelperOp::CopyWorkspaceToSnapshot {
                token: "snap".into(),
                source: "harness-ws-source".into(),
                created_at: "2026-10-25T00:00:00Z".into()
            }
            .argv(),
            [
                "sh",
                "-c",
                "set -eu\nif [ -f /snap/snapshot.json ] && jq -e --arg token \"$2\" '.token == $token' /snap/snapshot.json >/dev/null 2>&1; then\n  exit 0\nfi\nfind /snap -mindepth 1 -maxdepth 1 -exec rm -rf -- {} +\nmkdir /snap/data\nfind /ws -mindepth 1 -maxdepth 1 ! -name .harness-workspace.json -exec cp -a -t /snap/data -- {} +\nprintf '%s\\n' \"$1\" > /snap/snapshot.json.tmp\nmv -f /snap/snapshot.json.tmp /snap/snapshot.json",
                "sh",
                r#"{"created_at":"2026-10-25T00:00:00Z","source":"harness-ws-source","token":"snap"}"#,
                "snap"
            ]
        );
        assert_eq!(
            HelperOp::RestoreSnapshotToWorkspace {
                token: "restore".into(),
                from: "harness-snap-snap".into()
            }
            .argv(),
            [
                "sh",
                "-c",
                "set -eu\nif [ -f /ws/.harness-workspace.json ] && jq -e --arg token \"$2\" '.token == $token' /ws/.harness-workspace.json >/dev/null 2>&1; then\n  exit 0\nfi\nfind /ws -mindepth 1 -maxdepth 1 -exec rm -rf -- {} +\ncp -a /snap/data/. /ws/\nrm -f /ws/.harness-workspace.json\nprintf '%s\\n' \"$1\" > /ws/.harness-workspace.json.tmp\nmv -f /ws/.harness-workspace.json.tmp /ws/.harness-workspace.json",
                "sh",
                r#"{"from":"harness-snap-snap","token":"restore"}"#,
                "restore"
            ]
        );
        assert_eq!(
            HelperOp::ReadSnapshotMarker.argv(),
            [
                "sh",
                "-c",
                "set -eu\nif [ -f /snap/snapshot.json ]; then cat /snap/snapshot.json; fi",
                "sh"
            ]
        );
        assert_eq!(
            HelperOp::ReadWorkspaceMarker.argv(),
            [
                "sh",
                "-c",
                "set -eu\nif [ -f /ws/.harness-workspace.json ]; then cat /ws/.harness-workspace.json; fi",
                "sh"
            ]
        );
        assert_eq!(
            HelperOp::ListFiles { root: "/ws".into() }.argv(),
            [
                "sh",
                "-c",
                "set -eu\ncd \"$1\"\nfind . -type f -exec sh -c 'for file do printf \"%s\\0\" \"${file#./}\"; od -An -v -tx1 < \"$file\" | tr -d \" \\n\"; printf \"\\0\"; done' sh {} +",
                "sh",
                "/ws"
            ]
        );
    }

    /// Runs the apply-environment script with fake guest commands on PATH; returns what the
    /// command that ran received on stdin.
    fn run_apply(commands: &[&str], stdin: &str) -> String {
        use std::io::Write;
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        for name in commands {
            let path = dir.path().join(name);
            std::fs::write(&path, "#!/bin/sh\ncat\n").unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let argv = GuestOp::ApplyEnvironment.argv();
        let mut child = std::process::Command::new(&argv[0])
            .args(&argv[1..])
            .env("PATH", format!("{}:/usr/bin:/bin", dir.path().display()))
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(stdin.as_bytes())
            .unwrap();
        String::from_utf8(child.wait_with_output().unwrap().stdout).unwrap()
    }

    const NEW_DOC: &str =
        r#"{"version":1,"endpoints":{"wrapt_url":"http://h:1","wrapt_mcp_url":"http://h:1/mcp"}}"#;

    #[test]
    fn an_old_guest_validator_gets_the_field_names_it_knows() {
        // A container started before the rename only has workplace-apply-environment, whose
        // validator rejects unknown fields.
        let got = run_apply(&["workplace-apply-environment"], NEW_DOC);
        assert!(
            got.contains("\"workplace_url\"") && got.contains("\"workplace_mcp_url\""),
            "{got}"
        );
        assert!(!got.contains("wrapt_"), "{got}");
        let got = run_apply(&["harness-apply-environment"], NEW_DOC);
        assert!(
            got.contains("\"harness_url\"") && got.contains("\"harness_mcp_url\""),
            "{got}"
        );
    }

    #[test]
    fn a_new_guest_validator_gets_the_document_unchanged() {
        let got = run_apply(
            &["wrapt-apply-environment", "workplace-apply-environment"],
            NEW_DOC,
        );
        assert_eq!(got, NEW_DOC);
    }
}

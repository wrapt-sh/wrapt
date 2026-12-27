//! Linux procfs listener discovery and change suppression.
#![allow(clippy::unwrap_used)]

use std::path::Path;
use wrapt_threadd::ports::Detector;

fn socket(root: &Path, pid: u32, process: &str, inode: u64) {
    let path = root.join(pid.to_string());
    std::fs::create_dir_all(path.join("fd")).unwrap();
    std::fs::write(path.join("comm"), format!("{process}\n")).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(format!("socket:[{inode}]"), path.join("fd/3")).unwrap();
}

fn table(rows: &[(u16, u64, &str)]) -> String {
    let mut text = "sl local_address rem_address st tx_queue rx_queue tr tm->when retrnsmt uid timeout inode\n".to_owned();
    for (index, (port, inode, state)) in rows.iter().enumerate() {
        use std::fmt::Write;
        writeln!(text, "{index}: 0100007F:{port:04X} 00000000:0000 {state} 00000000:00000000 00:00000000 00000000 1000 0 {inode} 1").unwrap();
    }
    text
}

#[test]
fn proc_fixtures_filter_system_processes_include_docker_proxy_and_report_only_changes() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir(root.join("net")).unwrap();
    let processes = [
        "node",
        "docker-proxy",
        "sshd",
        "systemd-resolved",
        "dockerd",
        "containerd-shim",
        "chronyd",
        "wrapt-threadd",
        "threadd",
        "python",
    ];
    let mut rows = vec![(1024, 90, "0A"), (9000, 91, "01")];
    socket(root, 90, "node", 90);
    socket(root, 91, "node", 91);
    for (i, process) in processes.iter().enumerate() {
        let inode = 100 + i as u64;
        socket(root, 100 + u32::try_from(i).unwrap(), process, inode);
        rows.push((3000 + u16::try_from(i).unwrap(), inode, "0A"));
    }
    // Duplicate IPv4/IPv6 ownership must not cause duplicate preview cards.
    std::fs::write(root.join("net/tcp"), table(&rows)).unwrap();
    std::fs::write(
        root.join("net/tcp6"),
        table(&[(3000, 100, "0A"), (4100, 109, "0A")]),
    )
    .unwrap();
    let mut detector = Detector::new(root);
    let ports = detector.poll().unwrap().unwrap();
    let pairs: Vec<_> = ports
        .ports
        .iter()
        .map(|p| (p.port, p.process.as_str()))
        .collect();
    assert_eq!(
        pairs,
        [
            (3000, "node"),
            (3001, "docker-proxy"),
            (3009, "python"),
            (4100, "python")
        ]
    );
    assert!(detector.poll().unwrap().is_none());
    rows.reverse();
    std::fs::write(root.join("net/tcp"), table(&rows)).unwrap();
    assert!(
        detector.poll().unwrap().is_none(),
        "proc order is not a set change"
    );
    std::fs::write(root.join("net/tcp"), table(&[])).unwrap();
    std::fs::write(root.join("net/tcp6"), table(&[])).unwrap();
    assert!(detector.poll().unwrap().unwrap().ports.is_empty());
    assert!(detector.poll().unwrap().is_none());
}

#[cfg(target_os = "linux")]
#[test]
fn live_linux_listener_is_detected() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = u32::from(listener.local_addr().unwrap().port());
    let mut detector = Detector::new("/proc");
    let ports = detector.poll().unwrap().unwrap();
    assert!(
        ports
            .ports
            .iter()
            .any(|p| p.port == port && !p.process.is_empty())
    );
}

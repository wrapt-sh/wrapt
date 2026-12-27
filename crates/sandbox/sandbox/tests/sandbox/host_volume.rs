//! The runtime volume is always the one this runner created (2026-12-19, OS4d amendment B1).
//!
//! Seen once: a RAM volume `wp-th-1` left by another Wrapt was still mounted. macOS
//! mounted the new thread's volume at `/Volumes/wp-th-1 1`, but the runner used
//! `/Volumes/wp-th-1`: it wrote the thread's credentials onto the other Wrapt's volume and
//! started threadd there, where that Wrapt's command journal swallowed the first message.
//!
//! And it is private to the person (2026-12-20): `diskutil erasevolume` mounts a RAM volume with
//! `noowners`, where macOS ignores who owns a file, and the disk itself can be read by the group
//! of every normal account.
//!
//! The macOS tests run against [`FakeMac`], a small model of the disk tools that mounts a second
//! volume of a taken name at `<name> 1`, as macOS does. Nothing real is attached. The Linux
//! tests use a real temporary directory.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

#[cfg(target_os = "macos")]
use std::os::unix::fs::PermissionsExt;
#[cfg(target_os = "macos")]
use wrapt_sandbox::host::asuser::AsUser;
use wrapt_sandbox::host::asuser::{DirectUser, Invocation, Output, RecordingUser};
use wrapt_sandbox::host::policy::FsTypeProbe;
use wrapt_sandbox::host::volume::{DirVolume, RamVolume, RuntimeVolume, VolumeError};

fn short_tmp() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("wp")
        .tempdir_in("/tmp")
        .unwrap()
}

/// An attached RAM disk of the fake Mac.
#[derive(Clone, Default)]
pub(crate) struct Disk {
    /// The mode of `/dev/diskN` and `/dev/rdiskN` was set to 600.
    private: bool,
    /// The label its file system was made with, for a top folder that only the person opens.
    label: Option<String>,
    /// Where it is mounted.
    point: Option<String>,
    /// Mounted with ownership (no `noowners`).
    owners: bool,
    /// A program uses the volume.
    pub(crate) in_use: bool,
}

/// The state of the fake Mac: attached RAM disks and where each is mounted.
#[derive(Default)]
pub(crate) struct Mac {
    next_disk: u32,
    pub(crate) disks: BTreeMap<String, Disk>,
    /// Devices that are not RAM disks of anyone's runner (the system's own volumes).
    others: Vec<(String, String)>,
    attaches: u32,
    detached: Vec<String>,
    /// Mount every new volume at `<label> 1`, as if a volume of its name were already there.
    collide: bool,
    /// Mount with `noowners` whatever was asked for.
    ignores_owners: bool,
    /// Another program has every new disk open.
    watched: bool,
    /// The mount table cannot be read this many more times.
    pub(crate) unreadable: u32,
}

impl Mac {
    /// Mounts `device` as `label`, at the next free name.
    fn mount(&mut self, device: &str, label: &str, owners: bool) {
        let base = format!("/Volumes/{label}");
        let mut point = base.clone();
        let mut n = 0;
        while self
            .disks
            .values()
            .any(|d| d.point.as_deref() == Some(&point))
            || self.others.iter().any(|(_, p)| *p == point)
            || (self.collide && n == 0)
        {
            n += 1;
            point = format!("{base} {n}");
        }
        let disk = self.disks.get_mut(device).unwrap();
        disk.point = Some(point);
        disk.owners = owners;
    }
    fn table(&self) -> String {
        let mut out = String::from(
            "/dev/disk3s1s1 on / (apfs, sealed, local, read-only, journaled)\n\
             devfs on /dev (devfs, local, nobrowse)\n",
        );
        for (device, point) in &self.others {
            out.push_str(&format!("{device} on {point} (apfs, local, journaled)\n"));
        }
        for (device, disk) in &self.disks {
            if let Some(point) = &disk.point {
                let owners = if disk.owners { "" } else { " noowners," };
                out.push_str(&format!(
                    "{device} on {point} (hfs, local, nodev, nosuid,{owners} mounted by tester)\n"
                ));
            }
        }
        out
    }
}

/// A fake Mac shared with the executor that answers the runner's commands.
#[derive(Clone)]
pub(crate) struct FakeMac(Arc<Mutex<Mac>>);

impl FakeMac {
    pub(crate) fn new() -> Self {
        Self(Arc::new(Mutex::new(Mac {
            next_disk: 30,
            ..Mac::default()
        })))
    }

    pub(crate) fn set(&self, change: impl FnOnce(&mut Mac)) {
        change(&mut self.0.lock().unwrap());
    }

    /// The volume of `state` on this Mac.
    pub(crate) fn volume(&self, state: &Path) -> RamVolume {
        let mac = self.clone();
        RamVolume::new(self.runner(), state, 64).with_device_probe(move |device| {
            let mac = mac.0.lock().unwrap();
            let disk = &mac.disks[device.to_str().unwrap()];
            assert!(disk.private, "asked while others could still open it");
            assert!(disk.label.is_none(), "asked before anything is written");
            if mac.watched {
                return Err(std::io::Error::other("Resource busy"));
            }
            Ok(())
        })
    }

    /// A RAM volume someone else (another Wrapt, or an older runner) attached and mounted at
    /// `point`, the way `diskutil erasevolume` does: without ownership.
    pub(crate) fn foreign(&self, device: &str, point: &str) {
        self.set(|mac| {
            mac.disks.insert(
                device.to_owned(),
                Disk {
                    point: Some(point.to_owned()),
                    ..Disk::default()
                },
            );
        });
    }

    fn system_volume(&self, device: &str, point: &str) {
        self.set(|mac| mac.others.push((device.to_owned(), point.to_owned())));
    }

    pub(crate) fn disk(&self, device: &str) -> Option<Disk> {
        self.0.lock().unwrap().disks.get(device).cloned()
    }

    fn point_of(&self, device: &str) -> Option<String> {
        self.disk(device)?.point
    }

    fn attaches(&self) -> u32 {
        self.0.lock().unwrap().attaches
    }

    pub(crate) fn detached(&self) -> Vec<String> {
        self.0.lock().unwrap().detached.clone()
    }

    fn answer(&self, inv: &Invocation) -> Output {
        let mut mac = self.0.lock().unwrap();
        let args: Vec<&str> = inv.args.iter().map(String::as_str).collect();
        let ok = |stdout: String| Output {
            stdout,
            ..Output::default()
        };
        let failed = |why: &str| Output {
            status: 16,
            stderr: why.into(),
            ..Output::default()
        };
        match (inv.program.as_str(), args.as_slice()) {
            ("/usr/bin/id", ["-u"]) => ok("501\n".into()),
            ("/usr/bin/id", ["-g"]) => ok("20\n".into()),
            ("/usr/bin/hdiutil", ["attach", "-nomount", _]) => {
                let device = format!("/dev/disk{}", mac.next_disk);
                mac.next_disk += 1;
                mac.attaches += 1;
                mac.disks.insert(device.clone(), Disk::default());
                ok(format!("{device}          \t\n"))
            }
            ("/bin/chmod", ["600", device, raw]) if device.starts_with("/dev/") => {
                assert_eq!(*raw, device.replace("/dev/disk", "/dev/rdisk"));
                mac.disks.get_mut(*device).unwrap().private = true;
                ok(String::new())
            }
            ("/sbin/newfs_hfs", ["-U", "501", "-G", "20", "-M", "700", "-v", label, device]) => {
                mac.disks.get_mut(*device).unwrap().label = Some((*label).to_owned());
                ok(String::new())
            }
            ("/usr/sbin/diskutil", ["mount", "-mountOptions", "owners", device]) => {
                let label = mac.disks[*device].label.clone().unwrap();
                let owners = !mac.ignores_owners;
                mac.mount(device, &label, owners);
                ok(String::new())
            }
            ("/usr/sbin/diskutil", ["erasevolume", "HFS+", label, device]) => {
                mac.mount(device, label, false);
                ok(String::new())
            }
            ("/usr/bin/hdiutil", ["detach", device]) if mac.disks[*device].in_use => {
                failed("hdiutil: couldn't eject: Resource busy")
            }
            ("/usr/bin/hdiutil", ["detach", device] | ["detach", device, "-force"]) => {
                mac.disks.remove(*device);
                mac.detached.push((*device).to_owned());
                ok(String::new())
            }
            ("/sbin/mount", []) if mac.unreadable > 0 => {
                mac.unreadable -= 1;
                failed("mount: Resource temporarily unavailable")
            }
            ("/sbin/mount", []) => ok(mac.table()),
            _ => ok(String::new()),
        }
    }

    fn runner(&self) -> Arc<RecordingUser> {
        let mac = self.clone();
        Arc::new(RecordingUser::with_responder(None, move |inv| {
            mac.answer(inv)
        }))
    }
}

/// Whether other accounts can read the volume of `sandbox`, which exists.
fn exposed(volume: &RamVolume, sandbox: &str) -> bool {
    volume.look(sandbox).unwrap().unwrap().exposed
}

/// The device record the runner keeps for a sandbox.
fn record(state: &Path, sandbox: &str) -> PathBuf {
    state.join("ram").join(format!("{sandbox}.dev"))
}

fn recorded_device(state: &Path, sandbox: &str) -> String {
    std::fs::read_to_string(record(state, sandbox))
        .unwrap()
        .lines()
        .next()
        .unwrap()
        .to_owned()
}

/// The incident: another Wrapt's `wp-th-77` is mounted. The runner never uses it; it uses the
/// volume it attached, wherever that is mounted, and detaches only its own.
#[test]
fn a_volume_of_the_same_name_that_another_wrapt_mounted_is_never_used() {
    let state = short_tmp();
    let mac = FakeMac::new();
    mac.foreign("/dev/disk15", "/Volumes/wp-th-77");
    let vol = mac.volume(state.path());

    let point = vol.mount("th-77").unwrap();
    let ours = recorded_device(state.path(), "th-77");
    assert_ne!(ours, "/dev/disk15", "the other Wrapt's device is not ours");
    assert_ne!(point, PathBuf::from("/Volumes/wp-th-77"));
    assert_eq!(
        mac.point_of(&ours).map(PathBuf::from),
        Some(point.clone()),
        "the runner uses the mount point of the device it attached"
    );
    assert_eq!(vol.existing("th-77"), Some(point.clone()));

    vol.unmount("th-77").unwrap();
    assert_eq!(mac.detached(), [ours]);
    assert_eq!(
        mac.point_of("/dev/disk15").as_deref(),
        Some("/Volumes/wp-th-77"),
        "the other Wrapt's volume is left alone"
    );
    assert!(vol.existing("th-77").is_none());
}

/// A new volume that macOS mounted anywhere but at its own name is detached again and refused:
/// the runner writes nothing onto a volume it cannot prove it created.
#[test]
fn a_new_volume_mounted_at_another_name_is_detached_and_refused() {
    let state = short_tmp();
    let mac = FakeMac::new();
    mac.set(|mac| mac.collide = true);
    let vol = mac.volume(state.path());

    match vol.mount("th-77") {
        Err(VolumeError::Failed(reason)) => {
            assert!(reason.contains("mounted"), "{reason}");
        }
        other => panic!("expected a refusal, got {other:?}"),
    }
    assert_eq!(mac.attaches(), 1);
    assert_eq!(mac.detached().len(), 1, "the new device is detached again");
    assert!(!record(state.path(), "th-77").exists());
    assert!(vol.existing("th-77").is_none());
}

/// A record whose device is now something else (a reboot reused the number) is not this
/// runner's volume: it is neither used nor detached.
#[test]
fn a_record_whose_device_is_now_another_volume_is_neither_used_nor_detached() {
    let state = short_tmp();
    let mac = FakeMac::new();
    mac.system_volume("/dev/disk15", "/Volumes/Backup");
    std::fs::create_dir_all(state.path().join("ram")).unwrap();
    std::fs::write(record(state.path(), "th-77"), "/dev/disk15").unwrap();
    let vol = mac.volume(state.path());

    assert!(vol.existing("th-77").is_none());
    vol.unmount("th-77").unwrap();
    assert!(mac.detached().is_empty(), "{:?}", mac.detached());
    assert!(!record(state.path(), "th-77").exists());

    std::fs::write(record(state.path(), "th-77"), "/dev/disk15").unwrap();
    let point = vol.mount("th-77").unwrap();
    assert_eq!(mac.attaches(), 1, "a fresh volume is attached");
    assert!(mac.detached().is_empty());
    let ours = recorded_device(state.path(), "th-77");
    assert_ne!(ours, "/dev/disk15");
    assert_eq!(mac.point_of(&ours).map(PathBuf::from), Some(point));
}

/// A record written before 2026-12-19 (the device only, mounted at `/Volumes/wp-<sandbox>`)
/// still finds its volume, so a thread that runs across an upgrade keeps it.
#[test]
fn a_record_from_before_the_change_still_finds_its_own_volume() {
    let state = short_tmp();
    let mac = FakeMac::new();
    mac.foreign("/dev/disk9", "/Volumes/wp-th-77");
    std::fs::create_dir_all(state.path().join("ram")).unwrap();
    std::fs::write(record(state.path(), "th-77"), "/dev/disk9").unwrap();
    let vol = mac.volume(state.path());

    assert_eq!(
        vol.existing("th-77"),
        Some(PathBuf::from("/Volumes/wp-th-77"))
    );
    vol.unmount("th-77").unwrap();
    assert_eq!(mac.detached(), ["/dev/disk9"]);
}

// ---- private to the person (2026-12-20) ----

/// Only the person can read the disk and the volume on it: before anything is written, the two
/// device nodes are theirs alone (the probe of [`FakeMac::volume`] checks the order), the top
/// folder is made for them, and the volume is mounted with ownership.
#[test]
fn a_new_volume_is_private_to_the_person() {
    let state = short_tmp();
    let mac = FakeMac::new();
    let vol = mac.volume(state.path());

    let point = vol.mount("th-77").unwrap();
    let disk = mac.disk(&recorded_device(state.path(), "th-77")).unwrap();
    assert!(disk.private, "the disk itself can be read by every account");
    assert!(
        disk.label.is_some(),
        "the top folder is not the person's own"
    );
    assert!(disk.owners, "the volume ignores who owns a file");
    assert_eq!(disk.point.map(PathBuf::from), Some(point));
    assert!(!exposed(&vol, "th-77"));
}

fn refusal(vol: &RamVolume, mac: &FakeMac, state: &Path) -> String {
    let Err(VolumeError::Failed(reason)) = vol.mount("th-77") else {
        panic!("the volume was not refused");
    };
    assert_eq!(mac.attaches(), 1);
    assert_eq!(mac.detached().len(), 1, "the new disk is detached again");
    assert!(!record(state, "th-77").exists());
    reason
}

/// A program that opened the disk before the runner closed it to others would read everything
/// that is written later: the disk is given up.
#[test]
fn a_new_disk_that_another_program_has_open_is_detached_and_refused() {
    let state = short_tmp();
    let mac = FakeMac::new();
    mac.set(|mac| mac.watched = true);
    let reason = refusal(&mac.volume(state.path()), &mac, state.path());
    assert!(reason.contains("another program"), "{reason}");
}

/// macOS may ignore the option; the mount table tells.
#[test]
fn a_volume_that_ignores_who_owns_a_file_is_detached_and_refused() {
    let state = short_tmp();
    let mac = FakeMac::new();
    mac.set(|mac| mac.ignores_owners = true);
    let reason = refusal(&mac.volume(state.path()), &mac, state.path());
    assert!(reason.contains("other accounts"), "{reason}");
}

/// A volume from before the change stays with the thread that runs on it, says that others can
/// read it, and is replaced when the thread starts again.
#[test]
fn a_volume_that_others_can_read_is_replaced_at_the_next_start() {
    let state = short_tmp();
    let mac = FakeMac::new();
    let old = PathBuf::from("/Volumes/wp-th-77-0a1b2c3d4e");
    mac.foreign("/dev/disk9", old.to_str().unwrap());
    std::fs::create_dir_all(state.path().join("ram")).unwrap();
    std::fs::write(
        record(state.path(), "th-77"),
        format!("/dev/disk9\n{}\n", old.display()),
    )
    .unwrap();
    let vol = mac.volume(state.path());
    assert_eq!(vol.existing("th-77"), Some(old.clone()));
    assert!(exposed(&vol, "th-77"));

    let point = vol.mount("th-77").unwrap();
    assert_ne!(point, old);
    assert_eq!(mac.detached(), ["/dev/disk9"]);
    assert!(!exposed(&vol, "th-77"));
    assert_eq!(vol.mount("th-77").unwrap(), point, "a private one is kept");
    assert_eq!(mac.attaches(), 1);
}

/// The record is there before the volume is mounted, so a runner that dies in between leaves a
/// volume that the next start knows.
#[test]
fn a_volume_is_recorded_before_it_is_mounted() {
    let state = short_tmp();
    let mac = FakeMac::new();
    let file = record(state.path(), "th-77");
    let (answers, seen) = (mac.clone(), Arc::new(Mutex::new(None)));
    let (read, at_mount) = (file.clone(), seen.clone());
    let exec = RecordingUser::with_responder(None, move |inv| {
        if inv
            .args
            .first()
            .is_some_and(|a| a == "mount" || a == "erasevolume")
        {
            *at_mount.lock().unwrap() = std::fs::read_to_string(&read).ok();
        }
        answers.answer(inv)
    });
    let vol = RamVolume::new(Arc::new(exec), state.path(), 64).with_device_probe(|_| Ok(()));
    vol.mount("th-77").unwrap();
    let at_mount = seen.lock().unwrap().clone();
    assert_eq!(at_mount, std::fs::read_to_string(&file).ok());
    assert!(at_mount.is_some());

    // A runner that died before the mount left an attached disk that is mounted nowhere.
    // Nothing proves whose it is: it is left alone and the thread gets a new volume.
    let device = recorded_device(state.path(), "th-77");
    mac.set(|mac| mac.disks.get_mut(&device).unwrap().point = None);
    assert!(vol.existing("th-77").is_none());
    vol.mount("th-77").unwrap();
    assert!(mac.detached().is_empty());
    assert_eq!(mac.attaches(), 2);
}

/// `release` ejects only what nobody uses: macOS refuses to detach a volume in use, and the
/// record stays, so a later try still finds it.
#[test]
fn a_volume_in_use_is_not_released() {
    let state = short_tmp();
    let mac = FakeMac::new();
    let vol = mac.volume(state.path());
    let point = vol.mount("codex.logins").unwrap();
    let device = recorded_device(state.path(), "codex.logins");

    mac.set(|mac| mac.disks.get_mut(&device).unwrap().in_use = true);
    assert!(!vol.release("codex.logins").unwrap());
    assert_eq!(vol.existing("codex.logins"), Some(point));

    mac.set(|mac| mac.disks.get_mut(&device).unwrap().in_use = false);
    assert!(vol.release("codex.logins").unwrap());
    assert_eq!(mac.detached(), [device]);
    assert!(!record(state.path(), "codex.logins").exists());
    assert!(vol.release("codex.logins").unwrap(), "nothing is left");
}

/// A record that no longer names this runner's volume lets go of it without touching the disk.
#[test]
fn a_disk_that_is_no_longer_ours_is_never_released() {
    let state = short_tmp();
    let mac = FakeMac::new();
    mac.foreign("/dev/disk9", "/Volumes/wp-codex.logins-ffffffffff");
    std::fs::create_dir_all(state.path().join("ram")).unwrap();
    std::fs::write(
        record(state.path(), "codex.logins"),
        "/dev/disk9\n/Volumes/wp-codex.logins-0a1b2c3d4e\n",
    )
    .unwrap();
    assert!(mac.volume(state.path()).release("codex.logins").unwrap());
    assert!(mac.detached().is_empty());
}

/// The state seen on a Mac: an older runner recorded `/dev/disk19`, which macOS mounted
/// at `/Volumes/wp-th-77 1` because another Wrapt's `wp-th-77` was there. The runner never
/// names `/Volumes/wp-th-77` as this sandbox's directory, and on stop it detaches the device it
/// attached, not the other one.
#[test]
fn a_record_from_before_the_change_never_names_the_other_wrapts_volume() {
    let state = short_tmp();
    let mac = FakeMac::new();
    mac.foreign("/dev/disk15", "/Volumes/wp-th-77");
    mac.foreign("/dev/disk19", "/Volumes/wp-th-77 1");
    std::fs::create_dir_all(state.path().join("ram")).unwrap();
    std::fs::write(record(state.path(), "th-77"), "/dev/disk19").unwrap();
    let vol = mac.volume(state.path());

    assert_ne!(
        vol.existing("th-77"),
        Some(PathBuf::from("/Volumes/wp-th-77"))
    );
    vol.unmount("th-77").unwrap();
    assert_eq!(mac.detached(), ["/dev/disk19"]);
    assert_eq!(
        mac.point_of("/dev/disk15").as_deref(),
        Some("/Volumes/wp-th-77")
    );
}

/// Two sandboxes, and the shared Codex login volume, each get a volume of their own.
#[test]
fn every_sandbox_gets_its_own_device_and_mount_point() {
    let state = short_tmp();
    let mac = FakeMac::new();
    let vol = mac.volume(state.path());
    let a = vol.mount("th-1").unwrap();
    let b = vol.mount("th-2").unwrap();
    let c = vol.mount("codex.logins").unwrap();
    assert!(a != b && b != c && a != c);
    // Mounting again is idempotent: the recorded, verified volume is returned.
    assert_eq!(vol.mount("th-1").unwrap(), a);
    assert_eq!(mac.attaches(), 3);
}

// ---- Linux: a directory on tmpfs ----

struct Tmpfs;
impl FsTypeProbe for Tmpfs {
    fn fs_type(&self, _: &Path) -> Option<String> {
        Some("tmpfs".into())
    }
}

/// The same flaw on Linux: `<runtime dir>/wrapt-host/<sandbox>` left by another Wrapt (or an
/// earlier thread of the same key) was taken as this sandbox's directory, with whatever was in
/// it. The runner makes a fresh directory of its own, and removes only that one.
#[test]
fn a_runtime_directory_this_runner_did_not_create_is_never_used_or_removed() {
    let tmp = short_tmp();
    let mem = tmp.path().join("mem");
    let foreign = mem.join("wrapt-host").join("th-1");
    std::fs::create_dir_all(foreign.join("threadd")).unwrap();
    std::fs::write(
        foreign.join("threadd/state.json"),
        r#"{"last_seq":1,"outcomes":{"1":{"outcome":"ok"}}}"#,
    )
    .unwrap();
    let vol = DirVolume::new(
        Arc::new(DirectUser),
        vec![mem.clone()],
        Arc::new(Tmpfs),
        &tmp.path().join("state"),
    );

    let dir = vol.mount("th-1").unwrap();
    assert_ne!(dir, foreign);
    assert!(dir.starts_with(&mem));
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0, "it is new");
    assert_eq!(vol.existing("th-1"), Some(dir.clone()));
    assert_eq!(
        vol.mount("th-1").unwrap(),
        dir,
        "mounting again is idempotent"
    );

    vol.unmount("th-1").unwrap();
    assert!(!dir.exists());
    assert!(
        foreign.join("threadd/state.json").is_file(),
        "the other directory is left alone"
    );
    assert!(vol.existing("th-1").is_none());
}

/// A restarted control plane (same state directory) finds the directory it made.
#[test]
fn a_restarted_runner_finds_the_directory_it_made() {
    let tmp = short_tmp();
    let mem = tmp.path().join("mem");
    std::fs::create_dir_all(&mem).unwrap();
    let make = || {
        DirVolume::new(
            Arc::new(DirectUser),
            vec![mem.clone()],
            Arc::new(Tmpfs),
            &tmp.path().join("state"),
        )
    };
    let dir = make().mount("th-1").unwrap();
    assert_eq!(make().existing("th-1"), Some(dir.clone()));
    assert_eq!(make().mount("th-1").unwrap(), dir);
    make().unmount("th-1").unwrap();
    assert!(!dir.exists());
}

// ---- a real Mac ----

/// Detaches the listed devices when dropped, so a failing check leaves no RAM disk behind.
#[cfg(target_os = "macos")]
struct Detach(Vec<String>);

#[cfg(target_os = "macos")]
impl Drop for Detach {
    fn drop(&mut self) {
        for device in &self.0 {
            let _ = DirectUser.run(&RamVolume::detach_command(device));
        }
    }
}

#[cfg(target_os = "macos")]
fn mount_table() -> String {
    DirectUser
        .run(&RamVolume::mount_table_command())
        .unwrap()
        .stdout
}

/// The real tools on this Mac (run by hand: `cargo test -p wrapt-sandbox --test sandbox --
/// --ignored real_ram_volumes`). It attaches 4 MiB RAM disks labelled `wp-lanetest-…` and
/// detaches them again.
#[cfg(target_os = "macos")]
#[test]
#[ignore = "attaches real RAM disks; run by hand on a Mac"]
fn real_ram_volumes_are_this_runners_own_on_this_mac() {
    let state = short_tmp();
    let vol = RamVolume::new(Arc::new(DirectUser), state.path(), 4);
    let mut guard = Detach(Vec::new());

    // A volume of its own, found again, and gone after unmount.
    let point = vol.mount("lanetest-1").unwrap();
    let device = recorded_device(state.path(), "lanetest-1");
    guard.0.push(device.clone());
    let name = point.file_name().unwrap().to_str().unwrap().to_owned();
    assert!(name.starts_with("wp-lanetest-1-"), "{name}");
    assert!(point.is_dir());
    std::fs::write(point.join("probe"), "x").unwrap();
    assert_eq!(vol.existing("lanetest-1"), Some(point.clone()));
    assert_eq!(vol.mount("lanetest-1").unwrap(), point);

    // Private: the folder, both device nodes and the mount options.
    let mode = |path: &str| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(point.to_str().unwrap()), 0o700);
    assert_eq!(mode(&device), 0o600);
    assert_eq!(mode(&device.replace("/dev/disk", "/dev/rdisk")), 0o600);
    assert!(!exposed(&vol, "lanetest-1"), "{}", mount_table());

    // macOS itself says whether the volume is in use.
    let open = std::fs::File::open(point.join("probe")).unwrap();
    assert!(!vol.release("lanetest-1").unwrap(), "an open file");
    assert_eq!(vol.existing("lanetest-1"), Some(point.clone()));
    drop(open);
    assert!(vol.release("lanetest-1").unwrap());
    assert!(!mount_table().contains(&format!(" on {} (", point.display())));
    assert!(vol.existing("lanetest-1").is_none());

    // A program that has the new disk open, even the raw one, is noticed.
    let readers = Arc::new(Mutex::new(Vec::new()));
    let (opened, real) = (readers.clone(), DirectUser);
    let early = RecordingUser::with_responder(None, move |inv| {
        let out = real.run(inv).unwrap();
        if inv.args.first().is_some_and(|a| a == "attach") {
            let device = RamVolume::parse_device(&out.stdout).unwrap();
            let raw = device.replace("/dev/disk", "/dev/rdisk");
            opened
                .lock()
                .unwrap()
                .push((std::fs::File::open(raw).unwrap(), device));
        }
        out
    });
    let watched = RamVolume::new(Arc::new(early), state.path(), 4);
    let refused = watched.mount("lanetest-2").unwrap_err().to_string();
    let (reader, device) = readers.lock().unwrap().pop().unwrap();
    drop(reader);
    guard.0.push(device);
    assert!(refused.contains("another program"), "{refused}");

    // macOS mounts a second volume of a taken name at `<name> 1`, and the table says so.
    let raw = |label: &str| {
        let out = DirectUser.run(&RamVolume::attach_command(4)).unwrap();
        let device = RamVolume::parse_device(&out.stdout).unwrap();
        let erased = DirectUser
            .run(&Invocation::new(
                RamVolume::DISKUTIL,
                &["erasevolume", "HFS+", label, &device],
            ))
            .unwrap();
        assert!(erased.success(), "{}", erased.stderr);
        device
    };
    let first = raw("wp-lanetest-dup");
    guard.0.push(first.clone());
    let second = raw("wp-lanetest-dup");
    guard.0.push(second.clone());
    let table = mount_table();
    assert_eq!(
        RamVolume::parse_mount_point(&table, &first),
        Some(PathBuf::from("/Volumes/wp-lanetest-dup"))
    );
    assert_eq!(
        RamVolume::parse_mount_point(&table, &second),
        Some(PathBuf::from("/Volumes/wp-lanetest-dup 1"))
    );

    // The incident: an older runner recorded `second`, and `wp-lanetest-dup` is someone
    // else's. The runner never names the other volume, replaces its own, and leaves the other
    // one mounted.
    std::fs::write(record(state.path(), "lanetest-dup"), &second).unwrap();
    assert!(vol.existing("lanetest-dup").is_none());
    let fresh = vol.mount("lanetest-dup").unwrap();
    guard.0.push(recorded_device(state.path(), "lanetest-dup"));
    assert_ne!(fresh, PathBuf::from("/Volumes/wp-lanetest-dup"));
    let table = mount_table();
    // Its own old volume is detached (macOS may hand its device number straight to the new one,
    // which is why a device alone never proves a volume is ours).
    assert!(
        !table.contains(" on /Volumes/wp-lanetest-dup 1 ("),
        "ours, detached: {table}"
    );
    assert_eq!(
        RamVolume::parse_mount_point(&table, &first),
        Some(PathBuf::from("/Volumes/wp-lanetest-dup")),
        "the other volume is left alone"
    );
    vol.unmount("lanetest-dup").unwrap();
    assert!(!mount_table().contains(&format!(" on {} (", fresh.display())));
}

//! The memory-backed runtime directory (OS4d amendment B1).
//!
//! Credentials, the tunnel key and the thread's runtime files live only on verified memory:
//! Linux `$XDG_RUNTIME_DIR` or `/dev/shm`, verified by file system type; macOS a RAM volume
//! the runner creates (`hdiutil`, `newfs_hfs` and `diskutil`) and detaches on cleanup. If no verified
//! memory-backed directory exists the runner refuses to start: there is no fallback to the run
//! directory.
//!
//! **Always this runner's own (2026-12-19).** Each mount makes a new directory or volume with a
//! name no other runner, Wrapt or earlier thread of the same key can have chosen (`<sandbox>-`
//! and ten random hex digits), remembers it in the runner's state directory, and every later use
//! (`existing`, a repeated `mount`, `unmount`) acts only on what it remembers and can still
//! verify: on macOS, that the remembered device is mounted at the remembered mount point (the
//! mount table); on Linux, that the remembered directory exists. A directory or volume that
//! merely has the sandbox's name is never used, written to, removed or detached.
//!
//! **Private to the person (2026-12-20).** On macOS the RAM disk and the volume on it are closed
//! to every other account before anything is written: see [`RamVolume`].

use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::asuser::{AsUser, AsUserExt, Invocation};
use super::policy::{
    FsTypeProbe, ProcMountsProbe, Refusal, pick_runtime_dir, verify_memory_backed,
};

/// Why a runtime volume could not be provided.
#[derive(Debug, thiserror::Error)]
pub enum VolumeError {
    #[error("{0}")]
    Refused(Refusal),
    #[error("{0}")]
    Failed(String),
}

impl From<std::io::Error> for VolumeError {
    fn from(e: std::io::Error) -> Self {
        Self::Failed(e.to_string())
    }
}

/// A volume that exists ([`RuntimeVolume::look`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Seen {
    pub path: PathBuf,
    /// Other accounts of the computer can read it: a macOS volume from before 2026-12-20.
    /// [`RuntimeVolume::mount`] replaces such a volume.
    pub exposed: bool,
}

/// A per-sandbox memory-backed directory.
pub trait RuntimeVolume: Send + Sync {
    /// Whether a verified memory-backed volume can be provided at all (no side effects).
    ///
    /// # Errors
    /// The [`Refusal`] to report when it cannot.
    fn check(&self) -> Result<(), Refusal>;

    /// Create (or find) the directory of `sandbox`, mode 0700, and return its path.
    ///
    /// # Errors
    /// [`VolumeError::Refused`] without a verified memory-backed directory.
    fn mount(&self, sandbox: &str) -> Result<PathBuf, VolumeError>;

    /// Remove everything in the directory of `sandbox` and release the volume. Idempotent.
    ///
    /// # Errors
    /// A command failed.
    fn unmount(&self, sandbox: &str) -> Result<(), VolumeError>;

    /// The directory of `sandbox` when it exists (observational, creates nothing).
    fn existing(&self, sandbox: &str) -> Option<PathBuf>;

    /// The volume of `sandbox`, or `None` when there surely is none. Where [`Self::existing`]
    /// also says `None` because it could not look, this is an error: ask here before anything
    /// that a wrong `None` would lose.
    ///
    /// # Errors
    /// It cannot be told.
    fn look(&self, sandbox: &str) -> Result<Option<Seen>, VolumeError> {
        Ok(self.existing(sandbox).map(|path| Seen {
            path,
            exposed: false,
        }))
    }

    /// As [`Self::unmount`], but only when no program uses the volume; returns whether it is
    /// gone. Where the system does not say, the caller's own checks decide.
    ///
    /// # Errors
    /// A command failed.
    fn release(&self, sandbox: &str) -> Result<bool, VolumeError> {
        self.unmount(sandbox).map(|()| true)
    }
}

/// A name part no other runner, Wrapt or earlier thread can have chosen: ten random hex digits.
fn unique_suffix() -> String {
    uuid::Uuid::new_v4().simple().to_string()[..10].to_owned()
}

/// Whether `name` is `<sandbox>-<suffix>` with a suffix of [`unique_suffix`]'s shape.
fn is_unique_name(name: &str, sandbox: &str) -> bool {
    name.strip_prefix(sandbox)
        .and_then(|rest| rest.strip_prefix('-'))
        .is_some_and(|s| s.len() == 10 && s.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// Write `contents` to `file` (in the runner's own state directory), making its parent.
fn write_record(file: &Path, contents: &str) -> Result<(), VolumeError> {
    if let Some(parent) = file.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(file, contents)?;
    Ok(())
}

/// Map `/run/wrapt/<rest>` (a validated [`crate::provider::RuntimePath`]) under `mem`.
#[must_use]
pub fn map_runtime_path(mem: &Path, runtime_path: &str) -> Option<PathBuf> {
    let rest = runtime_path.strip_prefix("/run/wrapt/")?;
    Some(mem.join(rest))
}

/// A directory on tmpfs or ramfs, chosen from `candidates` and verified by file system type.
///
/// Each mount makes a new directory `<candidate>/wrapt-host/<sandbox>-<suffix>` (plain `mkdir`,
/// which fails when anything is already there) and remembers it in
/// `<state_dir>/runtime/<sandbox>.dir`. A directory of the sandbox's name that it did not make
/// (another Wrapt's, or one left by an earlier thread of the same key) is never used or removed.
pub struct DirVolume {
    exec: Arc<dyn AsUser>,
    candidates: Vec<PathBuf>,
    probe: Arc<dyn FsTypeProbe + Send + Sync>,
    state_dir: PathBuf,
}

impl DirVolume {
    /// `state_dir` is the runner's own state directory, where the directory of each sandbox is
    /// remembered.
    #[must_use]
    pub fn new(
        exec: Arc<dyn AsUser>,
        candidates: Vec<PathBuf>,
        probe: Arc<dyn FsTypeProbe + Send + Sync>,
        state_dir: &Path,
    ) -> Self {
        Self {
            exec,
            candidates,
            probe,
            state_dir: state_dir.to_path_buf(),
        }
    }

    /// The Linux candidates: `$XDG_RUNTIME_DIR`, then `/dev/shm`.
    #[must_use]
    pub fn linux_candidates(xdg_runtime_dir: Option<&Path>) -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = xdg_runtime_dir.map(Path::to_path_buf).into_iter().collect();
        v.push(PathBuf::from("/dev/shm"));
        v
    }

    /// The Linux candidates for an agent account: its own `/run/user/<uid>`, then `/dev/shm`.
    #[must_use]
    pub fn candidates_for(
        identity: Option<&super::identity::AgentIdentity>,
        xdg_runtime_dir: Option<&Path>,
    ) -> Vec<PathBuf> {
        match identity {
            Some(i) => Self::linux_candidates(Some(&i.runtime_dir())),
            None => Self::linux_candidates(xdg_runtime_dir),
        }
    }

    fn base(&self) -> Result<PathBuf, Refusal> {
        pick_runtime_dir(&self.candidates, self.probe.as_ref())
    }

    fn record_file(&self, sandbox: &str) -> PathBuf {
        self.state_dir
            .join("runtime")
            .join(format!("{sandbox}.dir"))
    }

    /// The directory this volume made for `sandbox` and its candidate, when the record names
    /// one of the shape it makes (`<candidate>/wrapt-host/<sandbox>-<suffix>`). Nothing is
    /// checked on disk here.
    fn recorded(&self, sandbox: &str) -> Option<(PathBuf, PathBuf)> {
        let text = std::fs::read_to_string(self.record_file(sandbox)).ok()?;
        let dir = PathBuf::from(text.trim_end_matches('\n'));
        let parent = dir.parent()?;
        let base = parent.parent()?.to_path_buf();
        let shaped = parent.file_name().is_some_and(|n| n == "wrapt-host")
            && dir
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| is_unique_name(n, sandbox));
        (shaped && self.candidates.contains(&base)).then_some((dir, base))
    }
}

impl RuntimeVolume for DirVolume {
    fn check(&self) -> Result<(), Refusal> {
        self.base().map(|_| ())
    }

    fn mount(&self, sandbox: &str) -> Result<PathBuf, VolumeError> {
        if let Some(dir) = self.existing(sandbox) {
            return Ok(dir);
        }
        let base = self.base().map_err(VolumeError::Refused)?;
        let parent = base.join("wrapt-host");
        self.exec.mkdir_p(&parent, "711")?;
        let dir = parent.join(format!("{sandbox}-{}", unique_suffix()));
        // No `-p`: `mkdir` fails when anything is already at the path, so the directory is new.
        let out = self.exec.run(&Invocation::new(
            "mkdir",
            &["-m", "700", &dir.to_string_lossy()],
        ))?;
        if !out.success() {
            return Err(VolumeError::Failed(format!(
                "mkdir failed: {}",
                out.stderr.trim()
            )));
        }
        if let Err(e) = write_record(&self.record_file(sandbox), &dir.to_string_lossy()) {
            let _ = self.exec.remove_all(&dir);
            return Err(e);
        }
        Ok(dir)
    }

    fn unmount(&self, sandbox: &str) -> Result<(), VolumeError> {
        if let Some((dir, _)) = self.recorded(sandbox)
            && self.exec.exists(&dir)
        {
            self.exec.remove_all(&dir)?;
        }
        let _ = std::fs::remove_file(self.record_file(sandbox));
        Ok(())
    }

    fn existing(&self, sandbox: &str) -> Option<PathBuf> {
        let (dir, base) = self.recorded(sandbox)?;
        (verify_memory_backed(&base, self.probe.as_ref()).is_ok() && self.exec.is_dir(&dir))
            .then_some(dir)
    }

    fn look(&self, sandbox: &str) -> Result<Option<Seen>, VolumeError> {
        if let Some((dir, base)) = self.recorded(sandbox)
            && self.exec.exists(&dir)
            && self.probe.fs_type(&base).is_none()
        {
            return Err(VolumeError::Failed(format!(
                "the file system of {} cannot be told",
                base.display()
            )));
        }
        Ok(self.existing(sandbox).map(|path| Seen {
            path,
            exposed: false,
        }))
    }
}

/// Opens `device` for this process alone and closes it again. macOS refuses while any other
/// process has the device (or its raw twin) open. The system itself looks at a new disk for a
/// moment, hence the short wait.
#[cfg(target_os = "macos")]
fn open_alone(device: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let until = std::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        let opened = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_EXLOCK | libc::O_NONBLOCK)
            .open(device);
        match opened {
            Ok(_) => return Ok(()),
            Err(e) if std::time::Instant::now() >= until => return Err(e),
            Err(_) => std::thread::sleep(std::time::Duration::from_millis(50)),
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn open_alone(_: &Path) -> std::io::Result<()> {
    Ok(())
}

/// The macOS RAM volume, mounted at `/Volumes/<label>`. The label is `wp-<sandbox>-<suffix>`, a
/// name no other runner chooses; the runner then checks in the mount table that its device is
/// mounted exactly there (macOS mounts a volume whose name is taken at `<label> 1`), and
/// otherwise detaches it and refuses. The device and its mount point are remembered in
/// `<state_dir>/ram/<sandbox>.dev` from before the mount, so a restarted control plane finds
/// and detaches them, and every later use checks the mount table again.
///
/// **No other account can read it (2026-12-20).** Three things of macOS would let them:
/// * `/dev/diskN` and `/dev/rdiskN` of a new RAM disk are readable for the group `staff`, which
///   every normal account is in. `chmod 600` closes them, and the runner then opens the disk
///   for itself alone once, which fails when somebody opened it earlier.
/// * `diskutil erasevolume` mounts with `noowners`: macOS then takes whoever looks for the owner
///   of every file, so `0600` keeps nobody out. The runner mounts with the option `owners` and
///   refuses a volume that the mount table still shows with `noowners`.
/// * Its top folder belongs to root, mode 0775. `newfs_hfs` makes it the person's own, 0700.
///
/// Command construction and output parsing are unit-tested; the commands themselves run
/// through the injected [`AsUser`] (always the server's own user, never the agent's).
pub struct RamVolume {
    exec: Arc<dyn AsUser>,
    state_dir: PathBuf,
    size_mib: u32,
    agent_writes: bool,
    held_alone: DeviceProbe,
}

/// Fails when another process has the device open ([`RamVolume::with_device_probe`]).
type DeviceProbe = Arc<dyn Fn(&Path) -> std::io::Result<()> + Send + Sync>;

/// What the runner attached for a sandbox, as its record says.
struct RamRecord {
    device: String,
    point: PathBuf,
    /// A record from before 2026-12-19: the device only, labelled `wp-<sandbox>`.
    legacy: bool,
}

impl RamRecord {
    /// The mount table shows the remembered device at the remembered mount point.
    fn mounted(&self, table: &str) -> bool {
        RamVolume::parse_mount_point(table, &self.device).as_ref() == Some(&self.point)
    }

    /// The device is still the one this runner attached, so it may detach it: mounted at the
    /// remembered point or, for a legacy record, where macOS put a `wp-<sandbox>` volume whose
    /// name was taken (`wp-<sandbox> <n>`). A device number reused by another volume after a
    /// restart of the Mac is neither.
    fn ours(&self, table: &str, sandbox: &str) -> bool {
        let Some(at) = RamVolume::parse_mount_point(table, &self.device) else {
            return false;
        };
        if at == self.point {
            return true;
        }
        let renamed = format!("wp-{sandbox} ");
        self.legacy
            && at.parent() == Some(Path::new("/Volumes"))
            && at
                .file_name()
                .and_then(|n| n.to_str())
                .and_then(|n| n.strip_prefix(&renamed))
                .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    }
}

impl RamVolume {
    /// 512-byte sectors per MiB.
    const SECTORS_PER_MIB: u64 = 2048;

    /// `hdiutil` by absolute path, like [`Self::DISKUTIL`].
    pub const HDIUTIL: &'static str = "/usr/bin/hdiutil";
    /// `diskutil` by absolute path: every command runs with a cleared environment, where a bare
    /// name is looked up only in the default `/usr/bin:/bin`, and `diskutil` is in `/usr/sbin`.
    pub const DISKUTIL: &'static str = "/usr/sbin/diskutil";
    /// `newfs_hfs` by absolute path (in `/sbin`): it makes the file system.
    pub const NEWFS: &'static str = "/sbin/newfs_hfs";
    /// `mount` by absolute path (in `/sbin`), for the mount table.
    pub const MOUNT: &'static str = "/sbin/mount";

    #[must_use]
    pub fn new(exec: Arc<dyn AsUser>, state_dir: &Path, size_mib: u32) -> Self {
        Self {
            exec,
            state_dir: state_dir.to_path_buf(),
            size_mib,
            agent_writes: false,
            held_alone: Arc::new(open_alone),
        }
    }

    /// Ask `probe` instead of the real device whether another process has it open.
    #[must_use]
    pub fn with_device_probe(
        mut self,
        probe: impl Fn(&Path) -> std::io::Result<()> + Send + Sync + 'static,
    ) -> Self {
        self.held_alone = Arc::new(probe);
        self
    }

    /// The agent is another account than the one that attaches the volume: its mount point is
    /// opened for it to create in (sticky, 1777), and the 0700 directories inside are its own.
    #[must_use]
    pub fn for_agent_user(mut self, agent_user: bool) -> Self {
        self.agent_writes = agent_user;
        self
    }

    /// The volume label of a sandbox's volume: `wp-<sandbox>-<suffix>`.
    #[must_use]
    pub fn label(sandbox: &str, suffix: &str) -> String {
        format!("wp-{sandbox}-{suffix}")
    }

    /// Where macOS mounts a volume with this label when the name is free.
    #[must_use]
    pub fn mount_point(label: &str) -> PathBuf {
        Path::new("/Volumes").join(label)
    }

    /// `hdiutil attach -nomount ram://<sectors>`
    #[must_use]
    pub fn attach_command(size_mib: u32) -> Invocation {
        let sectors = u64::from(size_mib) * Self::SECTORS_PER_MIB;
        Invocation::new(
            Self::HDIUTIL,
            &["attach", "-nomount", &format!("ram://{sectors}")],
        )
    }

    /// `chmod 600` on the two nodes of `device` (`/dev/disk7`, `/dev/rdisk7`).
    #[must_use]
    pub fn private_device_command(device: &str) -> Invocation {
        let raw = device.replacen("/dev/disk", "/dev/rdisk", 1);
        Invocation::new("/bin/chmod", &["600", device, &raw])
    }

    /// `newfs_hfs -U <uid> -G <gid> -M 700 -v <label> <device>`: a file system whose top folder
    /// is the person's own.
    #[must_use]
    pub fn format_command(label: &str, device: &str, uid: &str, gid: &str) -> Invocation {
        Invocation::new(
            Self::NEWFS,
            &["-U", uid, "-G", gid, "-M", "700", "-v", label, device],
        )
    }

    /// `diskutil mount -mountOptions owners <device>`
    #[must_use]
    pub fn mount_command(device: &str) -> Invocation {
        Invocation::new(
            Self::DISKUTIL,
            &["mount", "-mountOptions", "owners", device],
        )
    }

    /// `hdiutil detach <device>`: refused by macOS while a program uses the volume.
    #[must_use]
    pub fn release_command(device: &str) -> Invocation {
        Invocation::new(Self::HDIUTIL, &["detach", device])
    }

    /// `hdiutil detach <device> -force`
    #[must_use]
    pub fn detach_command(device: &str) -> Invocation {
        Invocation::new(Self::HDIUTIL, &["detach", device, "-force"])
    }

    /// `/sbin/mount` without arguments: the mount table.
    #[must_use]
    pub fn mount_table_command() -> Invocation {
        Invocation::new(Self::MOUNT, &[])
    }

    /// The device `hdiutil attach` printed (`/dev/disk7`), when it is a plain disk node.
    #[must_use]
    pub fn parse_device(stdout: &str) -> Option<String> {
        let first = stdout.split_whitespace().next()?;
        let rest = first.strip_prefix("/dev/disk")?;
        (!rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit())).then(|| first.to_owned())
    }

    /// Where `device` is mounted, from the mount table (`<device> on <point> (<options>)` per
    /// line; the point may contain spaces, as `/Volumes/wp-th-1 1` does).
    #[must_use]
    pub fn parse_mount_point(table: &str, device: &str) -> Option<PathBuf> {
        let prefix = format!("{device} on ");
        table.lines().find_map(|line| {
            let rest = line.strip_prefix(&prefix)?;
            let end = rest.rfind(" (")?;
            Some(PathBuf::from(&rest[..end]))
        })
    }

    /// Whether the mount table shows `device` with `noowners`.
    fn ignores_owners(table: &str, device: &str) -> bool {
        let prefix = format!("{device} on ");
        table
            .lines()
            .filter(|line| line.starts_with(&prefix))
            .filter_map(|line| line.rsplit_once(" ("))
            .any(|(_, options)| {
                options
                    .trim_end_matches(')')
                    .split(", ")
                    .any(|o| o == "noowners")
            })
    }

    fn device_file(&self, sandbox: &str) -> PathBuf {
        self.state_dir.join("ram").join(format!("{sandbox}.dev"))
    }

    fn record(&self, sandbox: &str) -> Option<RamRecord> {
        Self::parse_record(
            &std::fs::read_to_string(self.device_file(sandbox)).ok()?,
            sandbox,
        )
    }

    /// The record of `sandbox`: `<device>\n<mount point>\n`, or the device alone (legacy).
    fn parse_record(text: &str, sandbox: &str) -> Option<RamRecord> {
        let mut lines = text.lines();
        let device = Self::parse_device(lines.next()?)?;
        Some(match lines.next().filter(|l| !l.is_empty()) {
            Some(point) => RamRecord {
                device,
                point: PathBuf::from(point),
                legacy: false,
            },
            None => RamRecord {
                device,
                point: Self::mount_point(&format!("wp-{sandbox}")),
                legacy: true,
            },
        })
    }

    fn mount_table(&self) -> Result<String, VolumeError> {
        self.run_ok(&Self::mount_table_command())
    }

    fn run_ok(&self, inv: &Invocation) -> Result<String, VolumeError> {
        let out = self.exec.run(inv)?;
        if out.success() {
            Ok(out.stdout)
        } else {
            Err(VolumeError::Failed(format!(
                "{} failed: {}",
                inv.program,
                out.stderr.trim()
            )))
        }
    }

    /// The numeric user (`-u`) or group (`-g`) this runner runs as.
    fn own_id(&self, flag: &str) -> Result<String, VolumeError> {
        Ok(self
            .run_ok(&Invocation::new("/usr/bin/id", &[flag]))?
            .trim()
            .to_owned())
    }

    /// Closes the new disk `device` to other accounts, makes the volume `label` on it, mounts it
    /// and checks that it is at `point` and private (see [`RamVolume`]).
    fn make(&self, label: &str, device: &str, point: &Path) -> Result<(), VolumeError> {
        self.run_ok(&Self::private_device_command(device))?;
        (self.held_alone)(Path::new(device)).map_err(|e| {
            VolumeError::Failed(format!(
                "another program has the new RAM disk {device} open and could read the thread's \
                 credentials from it: {e}"
            ))
        })?;
        let (uid, gid) = (self.own_id("-u")?, self.own_id("-g")?);
        self.run_ok(&Self::format_command(label, device, &uid, &gid))?;
        self.run_ok(&Self::mount_command(device))?;
        let table = self.mount_table()?;
        match Self::parse_mount_point(&table, device) {
            Some(at) if at == point => {}
            at => {
                return Err(VolumeError::Failed(format!(
                    "the new RAM volume {device} is mounted at {} instead of {}: another volume \
                     of that name is mounted, and the runner writes nothing onto a volume it did \
                     not create",
                    at.map_or_else(|| "no mount point".to_owned(), |p| p.display().to_string()),
                    point.display()
                )));
            }
        }
        if Self::ignores_owners(&table, device) {
            return Err(VolumeError::Failed(format!(
                "macOS mounted the new RAM volume {device} so that other accounts on this Mac \
                 can read it (noowners)"
            )));
        }
        if self.agent_writes {
            self.run_ok(&Invocation::new(
                "/bin/chmod",
                &["1777", &point.to_string_lossy()],
            ))?;
        }
        Ok(())
    }
}

impl RuntimeVolume for RamVolume {
    fn check(&self) -> Result<(), Refusal> {
        Ok(())
    }

    fn mount(&self, sandbox: &str) -> Result<PathBuf, VolumeError> {
        if let Some(rec) = self.record(sandbox) {
            let table = self.mount_table()?;
            if rec.mounted(&table) && !Self::ignores_owners(&table, &rec.device) {
                return Ok(rec.point);
            }
            // Not usable as this sandbox's volume, or open to other accounts (made before
            // 2026-12-20): detach it only if it is still the one this runner attached, and
            // forget it either way.
            if rec.ours(&table, sandbox) {
                let _ = self.exec.run(&Self::detach_command(&rec.device));
            }
            let _ = std::fs::remove_file(self.device_file(sandbox));
        }
        let label = Self::label(sandbox, &unique_suffix());
        let point = Self::mount_point(&label);
        let attached = self.run_ok(&Self::attach_command(self.size_mib))?;
        let device = Self::parse_device(&attached)
            .ok_or_else(|| VolumeError::Failed("hdiutil printed no device".into()))?;
        let file = self.device_file(sandbox);
        // Recorded first: a runner that dies in between leaves a volume the next one knows.
        let made = write_record(&file, &format!("{device}\n{}\n", point.display()))
            .and_then(|()| self.make(&label, &device, &point));
        if let Err(e) = made {
            let _ = self.exec.run(&Self::detach_command(&device));
            let _ = std::fs::remove_file(file);
            return Err(e);
        }
        Ok(point)
    }

    fn unmount(&self, sandbox: &str) -> Result<(), VolumeError> {
        let file = self.device_file(sandbox);
        let Some(rec) = self.record(sandbox) else {
            let _ = std::fs::remove_file(file);
            return Ok(());
        };
        if rec.ours(&self.mount_table()?, sandbox) {
            // Best effort: an already-gone device is not an error.
            let _ = self.exec.run(&Self::detach_command(&rec.device));
        }
        let _ = std::fs::remove_file(file);
        Ok(())
    }

    fn existing(&self, sandbox: &str) -> Option<PathBuf> {
        self.look(sandbox).ok().flatten().map(|seen| seen.path)
    }

    fn look(&self, sandbox: &str) -> Result<Option<Seen>, VolumeError> {
        let text = match std::fs::read_to_string(self.device_file(sandbox)) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            text => text?,
        };
        let Some(rec) = Self::parse_record(&text, sandbox) else {
            return Ok(None);
        };
        let table = self.mount_table()?;
        Ok(rec.mounted(&table).then(|| Seen {
            exposed: Self::ignores_owners(&table, &rec.device),
            path: rec.point,
        }))
    }

    fn release(&self, sandbox: &str) -> Result<bool, VolumeError> {
        if let Some(rec) = self.record(sandbox)
            && rec.ours(&self.mount_table()?, sandbox)
            && !self
                .exec
                .run(&Self::release_command(&rec.device))?
                .success()
        {
            return Ok(false);
        }
        let _ = std::fs::remove_file(self.device_file(sandbox));
        Ok(true)
    }
}

/// The volume for this platform: a RAM volume on macOS, tmpfs on Linux.
#[must_use]
pub fn default_volume(
    exec: Arc<dyn AsUser>,
    state_dir: &Path,
    xdg_runtime_dir: Option<&Path>,
) -> Arc<dyn RuntimeVolume> {
    if cfg!(target_os = "macos") {
        Arc::new(RamVolume::new(exec, state_dir, 64))
    } else {
        Arc::new(DirVolume::new(
            exec,
            DirVolume::linux_candidates(xdg_runtime_dir),
            Arc::new(ProcMountsProbe),
            state_dir,
        ))
    }
}

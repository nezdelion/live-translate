//! Host services of every system: run lease and state lock as locked files in
//! `<runtime dir>/live-translate`, and durable file replacement.

use std::fs::{self, File, TryLockError};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use lt_core::ports::{Guard, HostError, HostServices, RunInfo, RunLease, WriteOutcome};

const RUN_LOCK: &str = "run.lock";
const RUN_INFO: &str = "run.json";
const STATE_LOCK: &str = "state.lock";

/// How long taking the run lease outwaits `active_run` calls, which hold its lock for a moment.
const PROBE_WAIT: Duration = Duration::from_millis(100);

pub struct FileHost {
    /// `$XDG_RUNTIME_DIR` on Linux; `None` makes every lease and lock operation fail.
    runtime_dir: Option<PathBuf>,
}

impl FileHost {
    pub fn new(runtime_dir: Option<PathBuf>) -> Self {
        Self { runtime_dir }
    }

    /// The app's runtime directory, which may not exist yet.
    fn path(&self) -> Result<PathBuf, HostError> {
        let base = self.runtime_dir.as_ref().ok_or_else(|| {
            HostError::Failed(
                "XDG_RUNTIME_DIR is not set: translation runs and changes to devices, keys and \
                 config are disabled"
                    .into(),
            )
        })?;
        Ok(base.join("live-translate"))
    }

    /// The app's runtime directory, created private to the user.
    fn dir(&self) -> Result<PathBuf, HostError> {
        let dir = self.path()?;
        system::create_private_dir(&dir).map_err(|e| failed(&dir, &e))?;
        Ok(dir)
    }
}

fn failed(path: &Path, error: &io::Error) -> HostError {
    HostError::Failed(format!("{}: {error}", path.display()))
}

fn open_lock(path: &Path) -> Result<File, HostError> {
    system::private_file()
        .read(true)
        .create(true)
        .truncate(false)
        .open(path)
        .map_err(|e| failed(path, &e))
}

fn read_info(dir: &Path) -> Result<RunInfo, HostError> {
    let path = dir.join(RUN_INFO);
    let bytes = fs::read(&path).map_err(|e| failed(&path, &e))?;
    serde_json::from_slice(&bytes)
        .map_err(|e| HostError::Failed(format!("{}: {e}", path.display())))
}

fn write_info(dir: &Path, info: &RunInfo) -> Result<(), HostError> {
    let bytes = serde_json::to_vec(info).expect("run info serializes");
    match atomic_write(&dir.join(RUN_INFO), &bytes) {
        WriteOutcome::Committed | WriteOutcome::Uncertain(_) => Ok(()),
        WriteOutcome::NotCommitted(e) => Err(HostError::Failed(e)),
    }
}

impl HostServices for FileHost {
    fn acquire_run_lease(&self, info: &RunInfo) -> Result<Box<dyn RunLease>, HostError> {
        let dir = self.dir()?;
        let path = dir.join(RUN_LOCK);
        let file = open_lock(&path)?;
        let deadline = Instant::now() + PROBE_WAIT;
        loop {
            match file.try_lock() {
                Ok(()) => break,
                Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(1));
                }
                Err(TryLockError::WouldBlock) => {
                    return Err(HostError::RunElsewhere(read_info(&dir)?));
                }
                Err(TryLockError::Error(e)) => return Err(failed(&path, &e)),
            }
        }
        write_info(&dir, info)?;
        Ok(Box::new(Lease { lock: file, dir }))
    }

    fn active_run(&self) -> Result<Option<RunInfo>, HostError> {
        let dir = self.path()?;
        let path = dir.join(RUN_LOCK);
        let file = match File::open(&path) {
            Ok(file) => file,
            // No run has ever taken the lease.
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(failed(&path, &e)),
        };
        // Shared, so that simultaneous checks do not take each other for a run.
        match file.try_lock_shared() {
            // Free lock: any `run.json` is stale.
            Ok(()) => {
                unlock(&file);
                Ok(None)
            }
            Err(TryLockError::WouldBlock) => read_info(&dir).map(Some),
            Err(TryLockError::Error(e)) => Err(failed(&path, &e)),
        }
    }

    fn state_lock(&self) -> Result<Box<dyn Guard>, HostError> {
        let path = self.dir()?.join(STATE_LOCK);
        let file = open_lock(&path)?;
        file.lock().map_err(|e| failed(&path, &e))?;
        Ok(Box::new(Locked { lock: file }))
    }

    fn atomic_write(&self, path: &Path, bytes: &[u8]) -> WriteOutcome {
        atomic_write(path, bytes)
    }
}

/// Releases a lock explicitly: closing the file would leave it held while a child process
/// spawned meanwhile still has the descriptor (between its fork and exec).
fn unlock(file: &File) {
    if let Err(e) = file.unlock() {
        tracing::warn!("releasing a lock: {e}");
    }
}

/// The run lease: `run.lock` stays locked until this is dropped.
struct Lease {
    lock: File,
    dir: PathBuf,
}

impl Drop for Lease {
    fn drop(&mut self) {
        unlock(&self.lock);
    }
}

impl RunLease for Lease {
    fn update(&mut self, info: &RunInfo) -> Result<(), HostError> {
        write_info(&self.dir, info)
    }
}

struct Locked {
    lock: File,
}

impl Drop for Locked {
    fn drop(&mut self) {
        unlock(&self.lock);
    }
}

impl Guard for Locked {}

/// Replaces `path` with `bytes` (private to the user): temp file in the same directory, fsync, rename,
/// fsync of the directory.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> WriteOutcome {
    write_with(path, bytes, system::sync_dir)
}

fn write_with(
    path: &Path,
    bytes: &[u8],
    sync_dir: impl FnOnce(&Path) -> io::Result<()>,
) -> WriteOutcome {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let dir = path.parent().unwrap_or(Path::new("."));
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let tmp = dir.join(format!(
        ".{name}.{}.{}.tmp",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let written = (|| {
        let mut file = system::private_file().create_new(true).open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        system::rename(&tmp, path)
    })();
    if let Err(e) = written {
        // The temp file may not exist; nothing else to clean up.
        let _ = fs::remove_file(&tmp);
        return WriteOutcome::NotCommitted(format!("{}: {e}", path.display()));
    }
    match sync_dir(dir) {
        Ok(()) => WriteOutcome::Committed,
        Err(e) => WriteOutcome::Uncertain(format!("{}: {e}", dir.display())),
    }
}

#[cfg(unix)]
mod system {
    use std::fs::{DirBuilder, File, OpenOptions};
    use std::io;
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    use std::path::Path;

    pub use std::fs::rename;

    pub fn create_private_dir(dir: &Path) -> io::Result<()> {
        DirBuilder::new().recursive(true).mode(0o700).create(dir)
    }

    /// Options to write a file only the user can read.
    pub fn private_file() -> OpenOptions {
        let mut options = OpenOptions::new();
        options.write(true).mode(0o600);
        options
    }

    pub fn sync_dir(dir: &Path) -> io::Result<()> {
        File::open(dir)?.sync_all()
    }
}

/// The folders the app writes to are private to the user already, and a folder cannot be synced.
#[cfg(windows)]
mod system {
    use std::fs::{self, OpenOptions};
    use std::io;
    use std::path::Path;
    use std::time::{Duration, Instant};

    /// How long a rename outwaits another process that reads the replaced file.
    const RENAME_WAIT: Duration = Duration::from_secs(1);
    const ERROR_ACCESS_DENIED: i32 = 5;
    const ERROR_SHARING_VIOLATION: i32 = 32;

    pub fn create_private_dir(dir: &Path) -> io::Result<()> {
        fs::create_dir_all(dir)
    }

    pub fn private_file() -> OpenOptions {
        let mut options = OpenOptions::new();
        options.write(true);
        options
    }

    #[allow(clippy::unnecessary_wraps)]
    pub fn sync_dir(_: &Path) -> io::Result<()> {
        Ok(())
    }

    pub fn rename(from: &Path, to: &Path) -> io::Result<()> {
        let deadline = Instant::now() + RENAME_WAIT;
        loop {
            match fs::rename(from, to) {
                Err(e)
                    if matches!(
                        e.raw_os_error(),
                        Some(ERROR_ACCESS_DENIED | ERROR_SHARING_VIOLATION)
                    ) && Instant::now() < deadline =>
                {
                    std::thread::sleep(Duration::from_millis(10));
                }
                result => return result,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn mode(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    fn info(pid: u32) -> RunInfo {
        RunInfo {
            pid,
            run_id: 1,
            profile: Some("video".into()),
            endpoints: vec!["video_in".into()],
            keys: vec!["free".into()],
            providers: vec!["gemini".into()],
        }
    }

    #[test]
    fn held_lease_blocks_a_second_holder_and_is_published() {
        let tmp = tempfile::tempdir().unwrap();
        let host = FileHost::new(Some(tmp.path().into()));
        let other = FileHost::new(Some(tmp.path().into()));
        assert_eq!(other.active_run(), Ok(None));

        let mut lease = host.acquire_run_lease(&info(10)).unwrap();
        assert_eq!(
            other.acquire_run_lease(&info(20)).err(),
            Some(HostError::RunElsewhere(info(10)))
        );
        assert_eq!(other.active_run(), Ok(Some(info(10))));

        let mut renamed = info(10);
        renamed.profile = Some("movies".into());
        lease.update(&renamed).unwrap();
        assert_eq!(other.active_run(), Ok(Some(renamed)));

        drop(lease);
        assert!(other.acquire_run_lease(&info(20)).is_ok());
        #[cfg(unix)]
        assert_eq!(mode(&tmp.path().join("live-translate")), 0o700);
    }

    #[test]
    fn stale_run_info_is_ignored_when_the_lock_is_free() {
        let tmp = tempfile::tempdir().unwrap();
        let host = FileHost::new(Some(tmp.path().into()));
        drop(host.acquire_run_lease(&info(10)).unwrap());
        assert!(tmp.path().join("live-translate/run.json").exists());
        assert_eq!(host.active_run(), Ok(None));
    }

    #[test]
    fn a_check_for_a_run_creates_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let host = FileHost::new(Some(tmp.path().into()));
        assert_eq!(host.active_run(), Ok(None));
        assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 0);
    }

    #[test]
    fn a_check_for_a_run_neither_looks_like_one_nor_refuses_the_lease() {
        let tmp = tempfile::tempdir().unwrap();
        let host = FileHost::new(Some(tmp.path().into()));
        drop(host.acquire_run_lease(&info(1)).unwrap());
        // What `active_run` holds in the middle of a check.
        let check = open_lock(&tmp.path().join("live-translate/run.lock")).unwrap();
        let waits_for_the_check = || {
            check.try_lock_shared().unwrap();
            assert_eq!(host.active_run(), Ok(None));
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    std::thread::sleep(PROBE_WAIT / 5);
                    unlock(&check);
                });
                host.acquire_run_lease(&info(1)).is_ok()
            })
        };
        // A busy machine may wake the thread that ends the check too late.
        assert!((0..10).any(|_| waits_for_the_check()));
    }

    #[test]
    fn state_lock_is_exclusive() {
        let tmp = tempfile::tempdir().unwrap();
        let host = FileHost::new(Some(tmp.path().into()));
        let guard = host.state_lock().unwrap();
        let file = open_lock(&tmp.path().join("live-translate/state.lock")).unwrap();
        assert!(matches!(file.try_lock(), Err(TryLockError::WouldBlock)));
        drop(guard);
        assert!(file.try_lock().is_ok());
    }

    #[test]
    fn missing_runtime_dir_fails_closed() {
        let host = FileHost::new(None);
        for result in [
            host.acquire_run_lease(&info(1)).map(drop),
            host.active_run().map(drop),
            host.state_lock().map(drop),
        ] {
            let Err(HostError::Failed(message)) = result else {
                panic!("{result:?}");
            };
            assert!(message.contains("XDG_RUNTIME_DIR"), "{message}");
        }
    }

    #[test]
    fn atomic_write_outcomes() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.toml");
        assert_eq!(atomic_write(&path, b"one"), WriteOutcome::Committed);
        assert_eq!(fs::read(&path).unwrap(), b"one");
        #[cfg(unix)]
        assert_eq!(mode(&path), 0o600);

        // Directory sync fails after the rename: the new file is visible.
        let outcome = write_with(&path, b"two", |_| Err(io::Error::other("injected")));
        assert!(matches!(&outcome, WriteOutcome::Uncertain(e) if e.contains("injected")));
        assert_eq!(fs::read(&path).unwrap(), b"two");

        // The target cannot be replaced: nothing is left behind.
        let taken = tmp.path().join("taken");
        fs::create_dir(&taken).unwrap();
        fs::write(taken.join("file"), b"").unwrap();
        let outcome = atomic_write(&taken, b"three");
        assert!(
            matches!(outcome, WriteOutcome::NotCommitted(_)),
            "{outcome:?}"
        );
        assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 2);
    }

    #[cfg(windows)]
    #[test]
    fn atomic_write_outwaits_a_reader_that_refuses_the_replacement() {
        use std::os::windows::fs::OpenOptionsExt;

        const FILE_SHARE_READ: u32 = 1;
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.toml");
        fs::write(&path, b"one").unwrap();
        let reader = fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(&path)
            .unwrap();
        assert!(fs::rename(&path, tmp.path().join("other")).is_err());
        std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(100));
                drop(reader);
            });
            assert_eq!(atomic_write(&path, b"two"), WriteOutcome::Committed);
        });
        assert_eq!(fs::read(&path).unwrap(), b"two");
    }

    #[cfg(unix)]
    #[test]
    fn atomic_write_into_a_read_only_dir_keeps_the_old_file() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.toml");
        fs::write(&path, b"two").unwrap();
        // Temp file cannot be created: the old file is intact and nothing is left behind.
        fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o500)).unwrap();
        let outcome = atomic_write(&path, b"three");
        fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o700)).unwrap();
        assert!(
            matches!(outcome, WriteOutcome::NotCommitted(_)),
            "{outcome:?}"
        );
        assert_eq!(fs::read(&path).unwrap(), b"two");
        assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 1);
    }
}

//! Single instance per user: an exclusive lock held for the process lifetime decides the
//! owner; a local socket next to it, on Windows a named pipe, carries `show-window` from later launches.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use interprocess::local_socket::tokio::{Listener, Stream, prelude::*};
use interprocess::local_socket::{GenericFilePath, ListenerOptions, ToFsName};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::sync::Semaphore;
use tokio::time::Instant;

use crate::desktop::{APP_ID, home_dir};

/// A second launch gives up this long after it started.
pub const CLIENT_DEADLINE: Duration = Duration::from_secs(2);

const LOCK: &str = "ui.lock";
#[cfg(unix)]
const SOCKET: &str = "ui.sock";
const SHOW: &str = "show-window";
const OK: &str = "ok";
const ERR: &str = "err";
const MAX_REQUEST_BYTES: u64 = 256;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_HANDLERS: usize = 8;

/// `<user cache dir>/live-translate/ui`: one place whether or not `XDG_RUNTIME_DIR` is set.
pub fn dir() -> io::Result<PathBuf> {
    Ok(home_dir("XDG_CACHE_HOME", ".cache")?
        .join(APP_ID)
        .join("ui"))
}

fn bind(socket: &Path) -> io::Result<Listener> {
    ListenerOptions::new()
        .name(socket.to_fs_name::<GenericFilePath>()?)
        .create_tokio()
}

#[cfg(unix)]
mod system {
    use std::fs::Permissions;
    use std::os::unix::fs::PermissionsExt;

    use super::{Listener, Path, PathBuf, SOCKET, bind, fs, io};

    pub fn socket(dir: &Path) -> PathBuf {
        dir.join(SOCKET)
    }

    pub fn create_private_dir(dir: &Path) -> io::Result<()> {
        fs::create_dir_all(dir)?;
        fs::set_permissions(dir, Permissions::from_mode(0o700))
    }

    /// Replaces a socket left by a killed owner.
    pub fn listen(socket: &Path) -> io::Result<Listener> {
        match fs::remove_file(socket) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        let listener = bind(socket)?;
        fs::set_permissions(socket, Permissions::from_mode(0o600))?;
        Ok(listener)
    }
}

/// The folders of a user are private already, and a pipe leaves no file.
#[cfg(windows)]
mod system {
    use std::hash::{DefaultHasher, Hash, Hasher};

    use super::{APP_ID, Listener, Path, PathBuf, bind, fs, io};

    /// Pipes have one flat space of names for all users: the name comes from `dir`, which is
    /// in the profile of the user.
    pub fn socket(dir: &Path) -> PathBuf {
        let mut hasher = DefaultHasher::new();
        dir.hash(&mut hasher);
        format!(r"\\.\pipe\{APP_ID}-{:016x}", hasher.finish()).into()
    }

    pub fn create_private_dir(dir: &Path) -> io::Result<()> {
        fs::create_dir_all(dir)
    }

    pub fn listen(socket: &Path) -> io::Result<Listener> {
        bind(socket)
    }
}

/// The instance: holds the lock until the process ends.
pub struct Owner {
    _lock: File,
    socket: PathBuf,
}

/// Takes the lock in `dir`; `None` when another process holds it.
pub fn acquire(dir: &Path) -> io::Result<Option<Owner>> {
    system::create_private_dir(dir)?;
    let lock = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(dir.join(LOCK))?;
    match lock.try_lock() {
        Ok(()) => Ok(Some(Owner {
            _lock: lock,
            socket: system::socket(dir),
        })),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => Err(e),
    }
}

impl Owner {
    /// Binds the socket and answers every `show-window` with `ok` when `show` has shown the
    /// window. Runs on the current runtime for as long as the process lives.
    pub fn serve<F, Fut>(self, show: F) -> io::Result<()>
    where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = bool> + Send + 'static,
    {
        // Only the lock owner gets here.
        let listener = system::listen(&self.socket)?;
        let show = Arc::new(show);
        tokio::spawn(async move {
            let _owner = self;
            accept(listener, show).await;
        });
        Ok(())
    }
}

async fn accept<F, Fut>(listener: Listener, show: Arc<F>)
where
    F: Fn() -> Fut + Send + Sync + 'static,
    Fut: Future<Output = bool> + Send + 'static,
{
    let permits = Arc::new(Semaphore::new(MAX_HANDLERS));
    loop {
        let Ok(permit) = permits.clone().acquire_owned().await else {
            return;
        };
        let stream = match listener.accept().await {
            Ok(stream) => stream,
            Err(e) => {
                tracing::warn!("single-instance socket: {e}");
                continue;
            }
        };
        let show = show.clone();
        tokio::spawn(async move {
            let _permit = permit;
            handle_client(stream, &*show).await;
        });
    }
}

async fn handle_client<F, Fut>(stream: Stream, show: &F)
where
    F: Fn() -> Fut,
    Fut: Future<Output = bool>,
{
    let work = async {
        let mut line = String::new();
        let limited = (&stream).take(MAX_REQUEST_BYTES);
        if BufReader::new(limited).read_line(&mut line).await.is_ok()
            && line.ends_with('\n')
            && line.trim() == SHOW
        {
            let reply = if show().await { OK } else { ERR };
            let _ = (&stream).write_all(format!("{reply}\n").as_bytes()).await;
        }
    };
    let _ = tokio::time::timeout(REQUEST_TIMEOUT, work).await;
}

/// Asks the instance owning `dir` to show its window; `Err` with the reason when
/// it did not acknowledge by `deadline`.
pub async fn activate(dir: &Path, deadline: Instant) -> Result<(), String> {
    let socket = system::socket(dir);
    tokio::time::timeout_at(deadline, async {
        loop {
            match request(&socket).await {
                Ok(()) => return Ok(()),
                // The owner may still be starting: try again shortly.
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                    ) =>
                {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                Err(e) => return Err(e.to_string()),
            }
        }
    })
    .await
    .unwrap_or_else(|_| Err(format!("no answer within {} s", CLIENT_DEADLINE.as_secs())))
}

async fn request(socket: &Path) -> io::Result<()> {
    let stream = Stream::connect(socket.to_fs_name::<GenericFilePath>()?).await?;
    (&stream).write_all(format!("{SHOW}\n").as_bytes()).await?;
    let mut line = String::new();
    BufReader::new(&stream).read_line(&mut line).await?;
    if line.trim() == OK {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "unexpected answer `{}`",
            line.trim()
        )))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    #[cfg(unix)]
    fn mode(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn of_two_simultaneous_launches_one_becomes_the_owner() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("ui");
        let barrier = Arc::new(std::sync::Barrier::new(2));
        let launches: Vec<_> = (0..2)
            .map(|_| {
                let (dir, barrier) = (dir.clone(), barrier.clone());
                std::thread::spawn(move || {
                    barrier.wait();
                    acquire(&dir).unwrap()
                })
            })
            .collect();
        let owners: Vec<_> = launches.into_iter().map(|t| t.join().unwrap()).collect();
        assert_eq!(owners.iter().filter(|o| o.is_some()).count(), 1);
        #[cfg(unix)]
        assert_eq!(mode(&dir), 0o700);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_launch_gets_ok_after_the_window_was_shown() {
        let temp = tempfile::tempdir().unwrap();
        let shown = Arc::new(AtomicUsize::new(0));
        let counter = shown.clone();
        acquire(temp.path())
            .unwrap()
            .unwrap()
            .serve(move || {
                let counter = counter.clone();
                async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                    true
                }
            })
            .unwrap();
        #[cfg(unix)]
        assert_eq!(mode(&temp.path().join(SOCKET)), 0o600);
        activate(temp.path(), Instant::now() + CLIENT_DEADLINE)
            .await
            .unwrap();
        assert_eq!(shown.load(Ordering::SeqCst), 1);
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn a_leftover_socket_of_a_killed_owner_is_replaced() {
        let temp = tempfile::tempdir().unwrap();
        // A bound socket file whose process is gone.
        drop(std::os::unix::net::UnixListener::bind(temp.path().join(SOCKET)).unwrap());
        assert!(temp.path().join(SOCKET).exists());
        assert!(
            activate(temp.path(), Instant::now() + Duration::from_millis(200))
                .await
                .is_err()
        );

        acquire(temp.path())
            .unwrap()
            .unwrap()
            .serve(|| async { true })
            .unwrap();
        activate(temp.path(), Instant::now() + CLIENT_DEADLINE)
            .await
            .unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn an_owner_that_never_answers_fails_the_launch_at_the_deadline() {
        let temp = tempfile::tempdir().unwrap();
        let _silent = acquire(temp.path()).unwrap().unwrap();
        let started = Instant::now();
        let error = activate(temp.path(), started + CLIENT_DEADLINE)
            .await
            .unwrap_err();
        assert_eq!(error, "no answer within 2 s");
        assert_eq!(Instant::now() - started, CLIENT_DEADLINE);
    }

    #[tokio::test]
    async fn an_unfinished_ipc_request_does_not_block_the_next_launch() {
        let temp = tempfile::tempdir().unwrap();
        let shown = Arc::new(AtomicUsize::new(0));
        let counter = shown.clone();
        acquire(temp.path())
            .unwrap()
            .unwrap()
            .serve(move || {
                let counter = counter.clone();
                async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                    true
                }
            })
            .unwrap();

        // A complete connection goes first in the listen backlog but never
        // terminates its line. Keep it open for the next launch's full deadline.
        let slow = Stream::connect(
            system::socket(temp.path())
                .to_fs_name::<GenericFilePath>()
                .unwrap(),
        )
        .await
        .unwrap();
        (&slow).write_all(b"show-").await.unwrap();
        let fast = activate(temp.path(), Instant::now() + CLIENT_DEADLINE).await;
        drop(slow);
        assert!(
            fast.is_ok(),
            "a partial line on the first socket blocked the next launch: {fast:?}"
        );
        assert_eq!(shown.load(Ordering::SeqCst), 1);
    }
}

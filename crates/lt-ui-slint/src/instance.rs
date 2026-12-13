//! Single instance per user: an exclusive lock held for the process lifetime decides the
//! owner; a local socket next to it carries `show-settings` from later launches.

use std::fs::{self, File, OpenOptions, Permissions, TryLockError};
use std::future::Future;
use std::io;
use std::os::unix::fs::PermissionsExt;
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
const SOCKET: &str = "ui.sock";
const SHOW: &str = "show-settings";
const OK: &str = "ok";
const ERR: &str = "err";
const MAX_REQUEST_BYTES: u64 = 256;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_HANDLERS: usize = 8;

/// Outcome returned by an activation handler.
pub trait ShowResult {
    fn succeeded(self) -> bool;
}

impl ShowResult for () {
    fn succeeded(self) -> bool {
        true
    }
}

impl ShowResult for bool {
    fn succeeded(self) -> bool {
        self
    }
}

/// `<user cache dir>/live-translate/ui`: one place whether or not `XDG_RUNTIME_DIR` is set.
pub fn dir() -> io::Result<PathBuf> {
    Ok(home_dir("XDG_CACHE_HOME", ".cache")?
        .join(APP_ID)
        .join("ui"))
}

/// The instance: holds the lock until the process ends.
pub struct Owner {
    _lock: File,
    socket: PathBuf,
}

/// Takes the lock in `dir`; `None` when another process holds it.
pub fn acquire(dir: &Path) -> io::Result<Option<Owner>> {
    fs::create_dir_all(dir)?;
    fs::set_permissions(dir, Permissions::from_mode(0o700))?;
    let lock = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(dir.join(LOCK))?;
    match lock.try_lock() {
        Ok(()) => Ok(Some(Owner {
            _lock: lock,
            socket: dir.join(SOCKET),
        })),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => Err(e),
    }
}

impl Owner {
    /// Binds the socket, replacing one left by a killed owner, and answers every
    /// `show-settings` with `ok` once `show` has shown the window. Runs on the current
    /// runtime for as long as the process lives.
    pub fn serve<F, Fut, R>(self, show: F) -> io::Result<()>
    where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = R> + Send + 'static,
        R: ShowResult,
    {
        // Only the lock owner gets here, so the file is a leftover.
        match fs::remove_file(&self.socket) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        let listener = ListenerOptions::new()
            .name(self.socket.clone().to_fs_name::<GenericFilePath>()?)
            .create_tokio()?;
        fs::set_permissions(&self.socket, Permissions::from_mode(0o600))?;
        let show = Arc::new(show);
        tokio::spawn(async move {
            let _owner = self;
            accept(listener, show).await;
        });
        Ok(())
    }
}

async fn accept<F, Fut, R>(listener: Listener, show: Arc<F>)
where
    F: Fn() -> Fut + Send + Sync + 'static,
    Fut: Future<Output = R> + Send + 'static,
    R: ShowResult,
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

async fn handle_client<F, Fut, R>(stream: Stream, show: &F)
where
    F: Fn() -> Fut,
    Fut: Future<Output = R>,
    R: ShowResult,
{
    let work = async {
        let mut line = String::new();
        let limited = (&stream).take(MAX_REQUEST_BYTES);
        if BufReader::new(limited).read_line(&mut line).await.is_ok()
            && line.ends_with('\n')
            && line.trim() == SHOW
        {
            let reply = if show().await.succeeded() { OK } else { ERR };
            let _ = (&stream).write_all(format!("{reply}\n").as_bytes()).await;
        }
    };
    let _ = tokio::time::timeout(REQUEST_TIMEOUT, work).await;
}

/// Asks the instance owning `dir` to show its settings window; `Err` with the reason when
/// it did not acknowledge by `deadline`.
pub async fn activate(dir: &Path, deadline: Instant) -> Result<(), String> {
    let socket = dir.join(SOCKET);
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
        let mode = fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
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
                }
            })
            .unwrap();
        let mode = fs::metadata(temp.path().join(SOCKET))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
        activate(temp.path(), Instant::now() + CLIENT_DEADLINE)
            .await
            .unwrap();
        assert_eq!(shown.load(Ordering::SeqCst), 1);
    }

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
            .serve(|| async {})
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

    #[test]
    fn red2_m13_second_launch_gets_no_success_when_slint_cannot_accept_a_show() {
        use std::process::Command;
        use std::rc::Rc;

        use i_slint_backend_testing::{TestingBackend, TestingBackendOptions};
        use slint::platform::{Platform, PlatformError, WindowAdapter};

        use crate::testing::{CONFIG, Env};

        // Keep the owner running while its event-loop proxy is unavailable.
        // The same callback as in production must answer the activation socket.
        struct UnavailableWindowLoop {
            backend: TestingBackend,
            client: std::sync::mpsc::Receiver<Result<(), String>>,
        }

        impl Platform for UnavailableWindowLoop {
            fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
                self.backend.create_window_adapter()
            }

            fn run_event_loop(&self) -> Result<(), PlatformError> {
                let activation = self.client.recv_timeout(Duration::from_secs(5)).unwrap();
                assert!(
                    activation.is_err(),
                    "the second launch received ok despite Slint being unable to queue the show request"
                );
                // Let production Quit exit the child after a correctly rejected activation.
                Ok(())
            }
        }

        const CHILD: &str = "LT_UI_RED2_ACTIVATION";
        if let Some(root) = std::env::var_os(CHILD) {
            let root = PathBuf::from(root);
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .unwrap();
            let locations = lt_bootstrap::Locations::from_env().unwrap();
            let env = Env::at(&root, CONFIG);
            let ipc = dir().unwrap();
            let owner = acquire(&ipc).unwrap().unwrap();
            let engine = {
                let _guard = rt.enter();
                env.engine()
            };
            let (send, client) = std::sync::mpsc::channel();
            slint::platform::set_platform(Box::new(UnavailableWindowLoop {
                backend: TestingBackend::new(TestingBackendOptions::default()),
                client,
            }))
            .unwrap();
            rt.spawn(async move {
                let answer = activate(&ipc, Instant::now() + CLIENT_DEADLINE).await;
                send.send(answer).unwrap();
            });
            let code = crate::run(&rt, engine, owner, &locations);
            panic!("owner returned before serving the activation: {code:?}");
        }

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                std::thread::current().name().unwrap(),
                "--exact",
                "--nocapture",
            ])
            .env_clear()
            .env(CHILD, root)
            .env("HOME", root)
            .env("TMPDIR", root)
            .env("XDG_CONFIG_HOME", root.join("config"))
            .env("XDG_DATA_HOME", root.join("data"))
            .env("XDG_CACHE_HOME", root.join("cache"))
            .env("XDG_RUNTIME_DIR", root.join("run"))
            .env("XDG_STATE_HOME", root.join("state"))
            .env(
                "DBUS_SESSION_BUS_ADDRESS",
                format!("unix:path={}/no-bus", root.display()),
            )
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[tokio::test]
    async fn red2_m14_an_unfinished_ipc_request_does_not_block_the_next_launch() {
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
                }
            })
            .unwrap();

        // A complete connection goes first in the listen backlog but never
        // terminates its line. Keep it open for the next launch's full deadline.
        let slow = Stream::connect(
            temp.path()
                .join(SOCKET)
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

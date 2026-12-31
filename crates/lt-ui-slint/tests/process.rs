//! The `live-translate` binary as a process, in a temporary home: second-launch activation
//! and `--install-desktop`. No window is opened.

use std::path::Path;
use std::process::{Command, Output};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use lt_ui_slint::instance;

const BIN: &str = env!("CARGO_BIN_EXE_live-translate");

/// The binary with every user directory under `root` and no display.
fn command(root: &Path) -> Command {
    let mut command = Command::new(BIN);
    command
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", root.join("home"))
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_DATA_HOME", root.join("data"))
        .env("XDG_CACHE_HOME", root.join("cache"))
        .env("XDG_STATE_HOME", root.join("state"));
    // Windows itself needs it to load its libraries.
    #[cfg(windows)]
    command.env("SystemRoot", std::env::var_os("SystemRoot").unwrap());
    command
}

fn run(command: &mut Command) -> (Output, Duration) {
    let started = Instant::now();
    let output = command.output().unwrap();
    (output, started.elapsed())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_second_launch_asks_the_running_instance_to_show_the_window_and_exits_0() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("cache/live-translate/ui");
    let owner = instance::acquire(&dir).unwrap().unwrap();
    let shown = Arc::new(AtomicUsize::new(0));
    let count = shown.clone();
    owner
        .serve(move || {
            let count = count.clone();
            async move {
                count.fetch_add(1, Ordering::SeqCst);
                true
            }
        })
        .unwrap();

    let runtime_dir = temp.path().join("runtime");
    std::fs::create_dir(&runtime_dir).unwrap();
    for (with_runtime_dir, args) in [(false, &[][..]), (true, &[]), (false, &["--hidden"])] {
        let root = temp.path().to_owned();
        let runtime_dir = runtime_dir.clone();
        let (output, _) = tokio::task::spawn_blocking(move || {
            let mut command = command(&root);
            command.args(args);
            if with_runtime_dir {
                command.env("XDG_RUNTIME_DIR", runtime_dir);
            }
            run(&mut command)
        })
        .await
        .unwrap();
        assert!(output.status.success(), "{output:?}");
    }
    assert_eq!(shown.load(Ordering::SeqCst), 3);
}

#[cfg(unix)]
#[test]
fn a_second_launch_exits_non_zero_when_the_instance_never_answers() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("cache/live-translate/ui");
    let _owner = instance::acquire(&dir).unwrap().unwrap();
    // Accepts connections but never answers.
    let _listener = std::os::unix::net::UnixListener::bind(dir.join("ui.sock")).unwrap();

    // macOS checks a new program at its first start, which takes seconds.
    run(command(temp.path()).arg("--unknown"));
    let (output, elapsed) = run(&mut command(temp.path()));
    assert!(!output.status.success(), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("did not answer"),
        "{output:?}"
    );
    assert!(elapsed < Duration::from_secs(3), "{elapsed:?}");
}

#[cfg(target_os = "linux")]
#[test]
fn install_desktop_writes_the_files_and_exits_without_ui() {
    let temp = tempfile::tempdir().unwrap();
    let (output, _) = run(command(temp.path()).arg("--install-desktop"));
    assert!(output.status.success(), "{output:?}");
    let data = temp.path().join("data");
    let entry = std::fs::read_to_string(data.join("applications/live-translate.desktop")).unwrap();
    assert!(entry.contains("Icon=live-translate"), "{entry}");
    assert!(
        data.join("icons/hicolor/scalable/apps/live-translate.svg")
            .exists()
    );
    assert!(!temp.path().join("cache/live-translate/ui").exists());
}

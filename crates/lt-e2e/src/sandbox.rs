//! The per-test root: directories, environment, namespace check, `lt` commands.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use crate::proc::{FirstSignal, Input, Masker, Proc, Reports, Spawn};
use crate::shim::Shim;
use crate::{AudioServer, Done};

/// Tools the suite needs; a missing one fails every test.
const TOOLS: &[&str] = &[
    "pipewire",
    "wireplumber",
    "pipewire-pulse",
    "pactl",
    "pw-dump",
    "pw-play",
    "dbus-daemon",
    "dbus-send",
    "gnome-keyring-daemon",
    "unshare",
    "ip",
];
/// Default limit for `lt` commands run to completion.
const RUN_TIMEOUT: Duration = Duration::from_secs(30);
/// Default watchdog of spawned `lt` processes.
const SPAWN_WATCHDOG: Duration = Duration::from_secs(180);

const HINT: &str = "run the end-to-end suite with scripts/e2e";

static NEXT_ROOT: AtomicU32 = AtomicU32::new(0);

/// A test's private root and environment. Create it first in every test so that it is
/// dropped last: its drop fails the test when any process had to be killed.
pub struct Sandbox {
    ctx: Ctx,
    lt: PathBuf,
}

/// How every child of a test is started: in the root, with a cleared environment plus the
/// test's variables, supervised, with dummy keys masked in diagnostics. The audio server
/// keeps its own copy, so variables set later reach only later `lt` commands.
#[derive(Clone)]
pub(crate) struct Ctx {
    pub(crate) root: PathBuf,
    pub(crate) probe: PathBuf,
    env: BTreeMap<String, String>,
    reports: Reports,
    masker: Masker,
}

impl Ctx {
    /// `program` with a cleared environment plus the test's variables, in the root.
    pub(crate) fn command(&self, program: impl AsRef<std::ffi::OsStr>) -> Command {
        let mut cmd = Command::new(program);
        cmd.env_clear().envs(&self.env).current_dir(&self.root);
        cmd
    }

    /// Starts a supervised process (see [`Proc`]).
    pub(crate) fn spawn(
        &self,
        name: &str,
        cmd: Command,
        first: FirstSignal,
        input: Input,
        watchdog: Option<Duration>,
    ) -> Proc {
        Proc::spawn(
            name,
            cmd,
            Spawn {
                first,
                input,
                watchdog,
            },
            &self.reports,
            &self.masker,
        )
    }

    /// Runs a command to completion under the supervisor with a deadline.
    pub(crate) fn run(&self, name: &str, cmd: Command, timeout: Duration) -> Done {
        self.spawn(name, cmd, FirstSignal::Terminate, Input::Null, None)
            .wait(timeout)
    }
}

impl Sandbox {
    /// Checks the namespaces of `scripts/e2e`, creates the root under the suite's temp base
    /// and the `pactl` shim. `lt` is the binary under test: `env!("CARGO_BIN_EXE_lt")`.
    pub fn new(lt: &str) -> Sandbox {
        check_namespaces();
        let base = PathBuf::from(
            std::env::var("LT_E2E_BASE")
                .unwrap_or_else(|_| panic!("LT_E2E_BASE is not set: {HINT}")),
        );
        Sandbox::outside_namespaces(lt, &base)
    }

    /// A sandbox under `base` without the namespace check, for the real-key smoke only: it
    /// needs the network, and nothing removes `base` or kills escaped processes for it.
    pub fn outside_namespaces(lt: &str, base: &Path) -> Sandbox {
        for tool in TOOLS {
            self::tool(tool);
        }
        let probe = PathBuf::from(std::env::var("LT_E2E_PROBE").unwrap_or_default());
        assert!(
            probe.is_file(),
            "LT_E2E_PROBE does not name the lt-e2e-probe binary: {HINT}"
        );
        let root = base.join(format!("t{}", NEXT_ROOT.fetch_add(1, Ordering::Relaxed)));
        for dir in [
            "home", "config", "state", "data", "run", "tmp", "shim", "rec", "bin",
        ] {
            fs::create_dir_all(root.join(dir)).expect("sandbox dir");
        }
        fs::set_permissions(root.join("run"), fs::Permissions::from_mode(0o700))
            .expect("runtime dir mode");
        let path = |p: &str| root.join(p).display().to_string();
        let env: BTreeMap<String, String> = [
            ("PATH", format!("{}:/usr/bin:/bin", path("shim"))),
            ("HOME", path("home")),
            ("XDG_CONFIG_HOME", path("config")),
            ("XDG_STATE_HOME", path("state")),
            ("XDG_DATA_HOME", path("data")),
            ("XDG_RUNTIME_DIR", path("run")),
            ("TMPDIR", path("tmp")),
            ("PIPEWIRE_RUNTIME_DIR", path("run")),
            ("PIPEWIRE_REMOTE", path("run/pipewire-0")),
            ("PIPEWIRE_CONFIG_DIR", path("config/pipewire")),
            ("WIREPLUMBER_CONFIG_DIR", path("config/wireplumber")),
            ("PULSE_SERVER", format!("unix:{}", path("run/pulse/native"))),
            (
                "DBUS_SESSION_BUS_ADDRESS",
                format!("unix:path={}", path("no-session-bus")),
            ),
            (
                "DBUS_SYSTEM_BUS_ADDRESS",
                format!("unix:path={}", path("no-system-bus")),
            ),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect();
        Shim::install(&root.join("shim"), &probe, &env);
        Sandbox {
            ctx: Ctx {
                root,
                probe,
                env,
                reports: Reports::default(),
                masker: Masker::default(),
            },
            lt: PathBuf::from(lt),
        }
    }

    pub fn root(&self) -> &Path {
        &self.ctx.root
    }

    /// `root/<relative>`.
    pub fn path(&self, relative: &str) -> PathBuf {
        self.ctx.root.join(relative)
    }

    /// Sets a variable for every process started from now on (for example a dummy key
    /// variable or `RUST_LOG`).
    pub fn set_env(&mut self, name: &str, value: &str) {
        self.ctx.env.insert(name.to_owned(), value.to_owned());
    }

    pub fn remove_env(&mut self, name: &str) {
        self.ctx.env.remove(name);
    }

    /// A fresh dummy key value; it is masked as `[key <label>]` in printed diagnostics.
    pub fn dummy_key(&self, label: &str) -> String {
        let value = format!(
            "e2e-dummy-{label}-{}-{}",
            std::process::id(),
            NEXT_ROOT.fetch_add(1, Ordering::Relaxed)
        );
        self.ctx.masker.add(&value, label);
        value
    }

    /// Registers a value that is not made by [`Sandbox::dummy_key`] (a literal of a test) as
    /// a secret: masked in diagnostics, and a failure when `lt` prints it.
    pub fn mask_secret(&self, value: &str, label: &str) {
        self.ctx.masker.add(value, label);
    }

    /// Replaces every dummy key created in this sandbox with its `[key <label>]` marker.
    pub fn mask(&self, text: &str) -> String {
        self.ctx.masker.mask(text)
    }

    /// The `pactl`/`pw-dump` shim at the front of `PATH`.
    pub fn shim(&self) -> Shim {
        Shim::new(&self.path("shim"))
    }

    /// `program` with a cleared environment plus the test's variables, in the root.
    pub fn command(&self, program: impl AsRef<std::ffi::OsStr>) -> Command {
        self.ctx.command(program)
    }

    /// Starts a supervised process (see [`Proc`]) without a watchdog.
    pub fn spawn(&self, name: &str, cmd: Command, first: FirstSignal, input: Input) -> Proc {
        self.ctx.spawn(name, cmd, first, input, None)
    }

    /// An `lt` command; finish it with [`LtCmd::run`] or [`LtCmd::spawn`].
    pub fn lt(&self, args: &[&str]) -> LtCmd<'_> {
        let mut cmd = self.command(&self.lt);
        cmd.args(args);
        LtCmd {
            ctx: &self.ctx,
            name: format!("lt {}", args.join(" ")),
            cmd,
            input: Input::Null,
            timeout: None,
        }
    }

    /// Writes an executable editor script whose body edits the draft in `"$1"`, for
    /// `EDITOR` of `lt config edit`. Returns its path.
    pub fn editor(&self, body: &str) -> PathBuf {
        let n = NEXT_ROOT.fetch_add(1, Ordering::Relaxed);
        let path = self.path(&format!("bin/editor-{n}"));
        fs::write(&path, format!("#!/bin/sh\nset -e\n{body}\n")).expect("editor script");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("editor mode");
        path
    }

    /// Runs `lt config edit` with an editor running `body` (see [`Sandbox::editor`]).
    pub fn edit_config(&self, body: &str) -> Done {
        let editor = self.editor(body);
        self.lt(&["config", "edit"])
            .env("EDITOR", &editor.display().to_string())
            .run()
    }

    /// Sets or replaces the session endpoint of provider `gemini` (for example
    /// [`Fake::endpoint`](crate::Fake::endpoint)) through `lt config edit`; fails the test
    /// unless the edit is saved. Approving keys for it stays with the test: `lt keys approve`.
    pub fn set_endpoint(&self, endpoint: &str) {
        self.edit_config(&format!(
            "sed -i -e '/^\\[providers.gemini\\]$/,/^\\[/{{/^session_endpoint = /d}}' \
             -e 's|^\\[providers.gemini\\]$|&\\nsession_endpoint = \"{endpoint}\"|' \"$1\""
        ))
        .expect_code(0);
    }

    /// `lt`'s files (config, key bindings, persistence) and audio endpoints with their
    /// graph identities.
    pub fn snapshot(&self, audio: &AudioServer) -> Snapshot {
        audio.sync();
        let read = |p: &str| match fs::read(self.path(p)) {
            Ok(bytes) => Some(bytes),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => panic!("reading {p}: {e}"),
        };
        let graph = audio.graph();
        let endpoint_ids = graph.endpoint_identities();
        let endpoints = endpoint_ids.iter().map(|(n, _, _, _)| n.clone()).collect();
        Snapshot {
            config: read(CONFIG),
            bindings: read(BINDINGS),
            persistence: read(PERSISTENCE),
            endpoints,
            endpoint_ids,
        }
    }

    /// Every `lt` file that exists under the root: config, bindings, persistence, the run
    /// lease and state lock directory, drafts.
    pub fn lt_files(&self) -> Vec<PathBuf> {
        let mut found: Vec<PathBuf> = [CONFIG, BINDINGS, PERSISTENCE, LEASE_DIR]
            .iter()
            .map(|p| self.path(p))
            .filter(|p| p.exists())
            .collect();
        if let Ok(dir) = fs::read_dir(self.path("tmp")) {
            found.extend(dir.filter_map(|e| Some(e.ok()?.path())).filter(|p| {
                p.file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with("live-translate-"))
            }));
        }
        found
    }

    /// The `lt-e2e-probe` binary.
    pub fn probe(&self) -> &Path {
        &self.ctx.probe
    }

    pub(crate) fn ctx(&self) -> &Ctx {
        &self.ctx
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let problems = self.ctx.reports.take();
        if problems.is_empty() {
            return;
        }
        let text = format!("process problems:\n  {}", problems.join("\n  "));
        if std::thread::panicking() {
            eprintln!("{text}");
        } else {
            panic!("{text}");
        }
    }
}

/// `lt`'s config file under the root.
pub const CONFIG: &str = "config/live-translate/config.toml";
/// `lt`'s key bindings under the root.
pub const BINDINGS: &str = "state/live-translate/keys.toml";
/// `lt`'s device persistence file under the root (read by the private pipewire-pulse).
pub const PERSISTENCE: &str = "config/pipewire/pipewire-pulse.conf.d/live-translate-devices.conf";
/// `lt`'s run lease and state lock directory under the root.
pub const LEASE_DIR: &str = "run/live-translate";

/// Bytes of `lt`'s files and the audio endpoints (names and graph object identities), for
/// before/after comparisons.
#[derive(Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub config: Option<Vec<u8>>,
    pub bindings: Option<Vec<u8>>,
    pub persistence: Option<Vec<u8>>,
    /// Names of the audio sinks and sources in the graph, sorted, duplicates kept.
    pub endpoints: Vec<String>,
    /// Identities of the audio sinks and sources: `(name, id, serial, added)`.
    pub endpoint_ids: Vec<(String, u32, Option<String>, Duration)>,
}

/// An `lt` invocation being set up.
pub struct LtCmd<'a> {
    ctx: &'a Ctx,
    name: String,
    cmd: Command,
    input: Input,
    timeout: Option<Duration>,
}

impl LtCmd<'_> {
    /// Adds a variable for this invocation only.
    #[must_use]
    pub fn env(mut self, name: &str, value: &str) -> Self {
        self.cmd.env(name, value);
        self
    }

    /// Feeds `text` on stdin, then end of file.
    #[must_use]
    pub fn stdin(mut self, text: &str) -> Self {
        self.input = Input::Bytes(text.as_bytes().to_vec());
        self
    }

    /// Leaves stdin open and empty (until [`Proc::close_stdin`]).
    #[must_use]
    pub fn stdin_open(mut self) -> Self {
        self.input = Input::Open;
        self
    }

    /// Limit for [`LtCmd::run`], or the watchdog of [`LtCmd::spawn`].
    #[must_use]
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    /// Runs to completion; fails the test when it takes longer than the timeout (30 s).
    pub fn run(self) -> Done {
        let timeout = self.timeout.unwrap_or(RUN_TIMEOUT);
        self.start(None).wait(timeout)
    }

    /// Starts it in the background, with a watchdog (180 s unless set) that kills it and
    /// fails the test. Stop it with [`Proc::interrupt`] and [`Proc::wait`].
    pub fn spawn(self) -> Proc {
        let watchdog = self.timeout.unwrap_or(SPAWN_WATCHDOG);
        self.start(Some(watchdog))
    }

    fn start(self, watchdog: Option<Duration>) -> Proc {
        self.ctx.spawn(
            &self.name,
            self.cmd,
            FirstSignal::Interrupt,
            self.input,
            watchdog,
        )
    }
}

/// Absolute path of a required tool in `/usr/bin` or `/bin`.
pub(crate) fn tool(name: &str) -> PathBuf {
    ["/usr/bin", "/bin", "/usr/sbin"]
        .iter()
        .map(|dir| Path::new(dir).join(name))
        .find(|p| p.is_file())
        .unwrap_or_else(|| panic!("`{name}` is required by the e2e suite and was not found"))
}

/// Fails unless running inside `scripts/e2e`: another network namespace than the caller's
/// with only `lo` (up), an own PID namespace with its own `/proc`, and empty mounts hiding
/// `/run` and the user's `$HOME/.config`, `$HOME/.local` and `$HOME/.cache`.
pub fn check_namespaces() {
    let marker = |name: &str| {
        std::env::var(name)
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or_else(|| panic!("{name} is not set: {HINT}"))
    };
    let (net, pid) = (marker("LT_E2E_NETNS"), marker("LT_E2E_PIDNS"));
    assert_ne!(
        ns_inode("net"),
        net,
        "the network namespace is the caller's: {HINT}"
    );
    assert_ne!(
        ns_inode("pid"),
        pid,
        "the PID namespace is the caller's: {HINT}"
    );
    let own_proc = fs::read_link("/proc/self")
        .is_ok_and(|p| p.to_str() == Some(&rustix::process::getpid().as_raw_nonzero().to_string()));
    assert!(own_proc, "/proc is not the PID namespace's own: {HINT}");
    let home = PathBuf::from(std::env::var("HOME").unwrap_or_default());
    let hidden = [
        PathBuf::from("/run"),
        home.join(".config"),
        home.join(".local"),
        home.join(".cache"),
    ];
    for path in hidden {
        assert!(
            is_empty(&path),
            "{} is not hidden behind an empty mount: {HINT}",
            path.display()
        );
    }
    let links = Command::new(tool("ip"))
        .args(["-j", "link"])
        .output()
        .expect("ip runs");
    let links: serde_json::Value = serde_json::from_slice(&links.stdout).expect("ip -j link");
    let links = links.as_array().expect("link list");
    let lo_up = links.first().is_some_and(|l| {
        l["ifname"] == "lo"
            && l["flags"]
                .as_array()
                .is_some_and(|f| f.contains(&"UP".into()))
    });
    assert!(
        links.len() == 1 && lo_up,
        "the network namespace must have only `lo`, up: {HINT}; found {links:?}"
    );
}

/// Whether `dir` is empty or absent; any other read error fails.
fn is_empty(dir: &Path) -> bool {
    match fs::read_dir(dir) {
        Ok(mut entries) => entries.next().is_none(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
        Err(e) => panic!("cannot read {}: {e}: {HINT}", dir.display()),
    }
}

fn ns_inode(kind: &str) -> u64 {
    use std::os::unix::fs::MetadataExt;
    fs::metadata(format!("/proc/self/ns/{kind}"))
        .expect("namespace link")
        .ino()
}

#[cfg(test)]
mod tests {
    #[test]
    #[should_panic(expected = "scripts/e2e")]
    fn outside_the_namespaces_fails_naming_the_script() {
        super::check_namespaces();
    }
}

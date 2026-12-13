//! Child processes of a test: own process group, killed with the test thread, output kept in
//! memory with timestamps, stopped in order (SIGINT or SIGTERM, SIGTERM to the group, SIGKILL
//! to the group) and reaped. A process that needed SIGKILL goes to [`Reports`] and fails the
//! test. Whatever escapes its group dies with the suite's PID namespace (`scripts/e2e`).

use std::fmt;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use rustix::process::{Pid, Signal};

use crate::mono;

/// How long a process may take to exit after its first stop signal.
const FIRST_GRACE: Duration = Duration::from_secs(5);
/// How long the group may take to exit after SIGTERM.
const TERM_GRACE: Duration = Duration::from_secs(2);
/// How long output readers may take to finish after the process exited.
const READER_GRACE: Duration = Duration::from_secs(2);

/// Problems found while stopping processes; the owner fails the test when any were found.
#[derive(Clone, Default)]
pub struct Reports(Arc<Mutex<Vec<String>>>);

impl Reports {
    pub fn push(&self, problem: String) {
        self.0.lock().expect("reports").push(problem);
    }

    /// Takes every problem reported so far.
    pub fn take(&self) -> Vec<String> {
        std::mem::take(&mut *self.0.lock().expect("reports"))
    }
}

/// Replaces registered secret values (dummy keys) in text before it is printed.
#[derive(Clone, Default)]
pub struct Masker(Arc<Mutex<Vec<(String, String)>>>);

impl Masker {
    /// Masks `value` as `[key <label>]` from now on.
    pub fn add(&self, value: &str, label: &str) {
        if value.is_empty() {
            return;
        }
        self.0
            .lock()
            .expect("masker")
            .push((value.to_owned(), format!("[key {label}]")));
    }

    /// Labels of the registered values that `text` contains.
    pub fn leaked(&self, text: &str) -> Vec<String> {
        let values = self.0.lock().expect("masker");
        let found = values.iter().filter(|(value, _)| text.contains(value));
        found.map(|(_, label)| label.clone()).collect()
    }

    pub fn mask(&self, text: &str) -> String {
        let mut text = text.to_owned();
        for (value, label) in self.0.lock().expect("masker").iter() {
            text = text.replace(value, label);
        }
        text
    }
}

/// One output line and when the harness read it ([`mono`] time).
#[derive(Clone, Debug)]
pub struct Line {
    pub t: Duration,
    pub text: String,
    stderr: bool,
}

/// Every line read so far, stdout and stderr interleaved.
type Lines = Arc<Mutex<Vec<Line>>>;

/// The first signal of an ordered stop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FirstSignal {
    /// SIGINT to the process, like Ctrl+C (`lt`, recorders, players).
    Interrupt,
    /// SIGTERM to the group (daemons).
    Terminate,
}

/// How a process gets its stdin.
pub enum Input {
    /// `/dev/null`.
    Null,
    /// These bytes, then end of file.
    Bytes(Vec<u8>),
    /// A pipe left open and empty until [`Proc::close_stdin`].
    Open,
}

/// Spawn settings.
pub struct Spawn {
    pub first: FirstSignal,
    pub input: Input,
    /// Kills the process group and fails the test when it still runs after this long.
    pub watchdog: Option<Duration>,
}

/// A supervised child process. Dropping it stops it in order.
pub struct Proc {
    name: String,
    child: Child,
    pgid: Pid,
    first: FirstSignal,
    lines: Lines,
    readers: Vec<JoinHandle<()>>,
    stdin: Option<ChildStdin>,
    status: Option<ExitStatus>,
    /// Dropping the sender ends the watchdog thread.
    watchdog: Option<mpsc::Sender<()>>,
    watchdog_fired: Arc<AtomicBool>,
    finished: bool,
    leak_reported: bool,
    reports: Reports,
    masker: Masker,
}

impl Proc {
    /// Starts `cmd` in its own process group with `SIGKILL` as parent-death signal. Must be
    /// called on the test thread: the kernel sends that signal when the spawning thread exits.
    pub fn spawn(
        name: &str,
        mut cmd: Command,
        spawn: Spawn,
        reports: &Reports,
        masker: &Masker,
    ) -> Proc {
        let parent = rustix::process::getpid();
        cmd.process_group(0)
            .stdin(match spawn.input {
                Input::Null => Stdio::null(),
                Input::Bytes(_) | Input::Open => Stdio::piped(),
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // SAFETY: the hook only makes async-signal-safe system calls (`prctl`, `getppid`).
        #[allow(unsafe_code)]
        unsafe {
            cmd.pre_exec(move || {
                rustix::process::set_parent_process_death_signal(Some(Signal::KILL))?;
                // The parent may have exited before the signal was armed.
                if rustix::process::getppid() != Some(parent) {
                    return Err(std::io::Error::other("parent exited"));
                }
                Ok(())
            });
        }
        let mut child = cmd
            .spawn()
            .unwrap_or_else(|e| panic!("cannot start {name}: {e}"));
        let pgid = Pid::from_child(&child);
        let lines = Lines::default();
        let readers = vec![
            reader(child.stdout.take().expect("stdout"), &lines, false),
            reader(child.stderr.take().expect("stderr"), &lines, true),
        ];
        let mut stdin = child.stdin.take();
        if let Input::Bytes(bytes) = spawn.input {
            let mut pipe = stdin.take().expect("stdin");
            // The child may exit without reading; that is its business.
            let _ = pipe.write_all(&bytes);
        }
        let watchdog_fired = Arc::new(AtomicBool::new(false));
        let watchdog = spawn.watchdog.map(|limit| {
            let (tx, rx) = mpsc::channel::<()>();
            let fired = watchdog_fired.clone();
            thread::spawn(move || {
                if rx.recv_timeout(limit) == Err(mpsc::RecvTimeoutError::Timeout) {
                    fired.store(true, Ordering::SeqCst);
                    let _ = rustix::process::kill_process_group(pgid, Signal::KILL);
                }
            });
            tx
        });
        Proc {
            name: name.to_owned(),
            child,
            pgid,
            first: spawn.first,
            lines,
            readers,
            stdin,
            status: None,
            watchdog,
            watchdog_fired,
            finished: false,
            leak_reported: false,
            reports: reports.clone(),
            masker: masker.clone(),
        }
    }

    /// Process id (in the suite's PID namespace, as the audio server sees it).
    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    /// Stdout or stderr so far.
    fn output(&self, stderr: bool) -> String {
        let lines = self.lines.lock().expect("output");
        lines
            .iter()
            .filter(|l| l.stderr == stderr)
            .fold(String::new(), |mut all, l| {
                all.push_str(&l.text);
                all.push('\n');
                all
            })
    }

    /// Waits for the first stdout or stderr line containing `needle` and returns it. Fails
    /// the test when the process exits or `timeout` passes first.
    pub fn wait_for_line(&mut self, needle: &str, timeout: Duration) -> Line {
        let deadline = Instant::now() + timeout;
        loop {
            // Readers are done once the process exited and its pipes closed.
            let complete = self.readers.iter().all(JoinHandle::is_finished);
            let found = self
                .lines
                .lock()
                .expect("output")
                .iter()
                .find(|l| l.text.contains(needle))
                .cloned();
            if let Some(line) = found {
                return line;
            }
            if complete || Instant::now() >= deadline {
                let why = if complete {
                    "its output ended"
                } else {
                    "timed out"
                };
                let done = self.stop();
                panic!(
                    "{} never printed `{}` ({why}):\n{done}",
                    self.masker.mask(&self.name),
                    self.masker.mask(needle)
                );
            }
            thread::sleep(Duration::from_millis(10));
        }
    }

    /// Sends SIGINT (Ctrl+C) to the process and returns when it was sent.
    pub fn interrupt(&self) -> Duration {
        let t = mono();
        let _ = rustix::process::kill_process(self.pgid, Signal::INT);
        t
    }

    /// Sends SIGKILL to the process itself (not its group), like a crash of an owner.
    pub fn kill(&self) {
        rustix::process::kill_process(self.pgid, Signal::KILL).expect("kill the process");
    }

    /// Closes stdin (end of file for the process).
    pub fn close_stdin(&mut self) {
        self.stdin = None;
    }

    /// Whether the process has exited.
    pub fn exited(&mut self) -> bool {
        if self.status.is_none() {
            self.status = self.child.try_wait().expect("try_wait");
        }
        self.status.is_some()
    }

    /// Waits until the process exits by itself. Fails the test (after stopping it) on
    /// timeout.
    pub fn wait(&mut self, timeout: Duration) -> Done {
        if !self.wait_exit(timeout) {
            let done = self.stop();
            panic!(
                "{} did not exit within {timeout:?}:\n{done}",
                self.masker.mask(&self.name)
            );
        }
        let done = self.finish();
        done.expect_no_key_values();
        done
    }

    /// Waits until the process exits within `timeout`; if it does not, stops it and
    /// returns `None`.
    pub fn wait_try(&mut self, timeout: Duration) -> Option<Done> {
        if !self.wait_exit(timeout) {
            self.stop();
            return None;
        }
        let done = self.finish();
        done.expect_no_key_values();
        Some(done)
    }

    /// Stops the process in order if it still runs, reaps it and returns its output.
    pub fn stop(&mut self) -> Done {
        if !self.exited() {
            match self.first {
                FirstSignal::Interrupt => {
                    let _ = rustix::process::kill_process(self.pgid, Signal::INT);
                }
                FirstSignal::Terminate => {
                    let _ = rustix::process::kill_process_group(self.pgid, Signal::TERM);
                }
            }
            if !self.wait_exit(FIRST_GRACE) {
                let _ = rustix::process::kill_process_group(self.pgid, Signal::TERM);
                if !self.wait_exit(TERM_GRACE) {
                    let _ = rustix::process::kill_process_group(self.pgid, Signal::KILL);
                    self.status = Some(self.child.wait().expect("wait"));
                    self.reports
                        .push(format!("{} (pid {}) needed SIGKILL", self.name, self.pid()));
                }
            }
        }
        self.finish()
    }

    fn wait_exit(&mut self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while !self.exited() {
            if Instant::now() >= deadline {
                return false;
            }
            thread::sleep(Duration::from_millis(10));
        }
        true
    }

    /// After the process exited: kills what is left of its group, joins the output readers
    /// with a deadline and reports a watchdog kill.
    fn finish(&mut self) -> Done {
        if !self.finished {
            self.finished = true;
            self.watchdog = None;
            let _ = rustix::process::kill_process_group(self.pgid, Signal::KILL);
            let deadline = Instant::now() + READER_GRACE;
            while self.readers.iter().any(|r| !r.is_finished()) && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(10));
            }
            for reader in std::mem::take(&mut self.readers) {
                if reader.is_finished() {
                    reader.join().expect("output reader");
                } else {
                    self.reports.push(format!(
                        "{}: its output was still held open by another process",
                        self.name
                    ));
                }
            }
            if self.watchdog_fired.load(Ordering::SeqCst) {
                self.reports.push(format!(
                    "{} (pid {}): killed by its watchdog",
                    self.name,
                    self.pid()
                ));
            }
        }
        let status = self.status.expect("reaped");
        let done = Done {
            name: self.name.clone(),
            code: status.code(),
            signal: status.signal(),
            stdout: self.output(false),
            stderr: self.output(true),
            masker: self.masker.clone(),
        };
        if !done.leaked_keys().is_empty() && !self.leak_reported {
            self.leak_reported = true;
            self.reports.push(done.leak_message());
        }
        done
    }
}

impl Drop for Proc {
    fn drop(&mut self) {
        if !self.finished {
            self.stop();
        }
    }
}

fn reader(stream: impl Read + Send + 'static, lines: &Lines, stderr: bool) -> JoinHandle<()> {
    let lines = lines.clone();
    thread::spawn(move || {
        for text in BufReader::new(stream).split(b'\n').map_while(Result::ok) {
            let text = String::from_utf8_lossy(&text).into_owned();
            lines.lock().expect("output").push(Line {
                t: mono(),
                text,
                stderr,
            });
        }
    })
}

/// A finished process: exit status and everything it printed. `Display` masks dummy keys.
pub struct Done {
    pub name: String,
    /// Exit code; `None` when killed by a signal.
    pub code: Option<i32>,
    pub signal: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    masker: Masker,
}

impl Done {
    /// Fails the test, printing the output, unless the exit code is `code`.
    #[track_caller]
    pub fn expect_code(&self, code: i32) -> &Self {
        assert_eq!(self.code, Some(code), "unexpected exit code:\n{self}");
        self
    }

    /// `text` with the dummy keys of the sandbox masked, for messages.
    pub fn mask(&self, text: &str) -> String {
        self.masker.mask(text)
    }

    /// Labels of the dummy keys whose value is in the output.
    pub fn leaked_keys(&self) -> Vec<String> {
        self.masker.leaked(&self.output())
    }

    fn leak_message(&self) -> String {
        let labels = self.leaked_keys().join(", ");
        format!("{}: the value of key {labels} is in its output", self.name)
    }

    /// Fails the test unless no dummy key value is in the output.
    #[track_caller]
    pub fn expect_no_key_values(&self) {
        assert!(self.leaked_keys().is_empty(), "{}", self.leak_message());
    }

    /// Stdout and stderr together.
    pub fn output(&self) -> String {
        format!("{}{}", self.stdout, self.stderr)
    }
}

impl fmt::Display for Done {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let status = match (self.code, self.signal) {
            (Some(code), _) => format!("exit code {code}"),
            (None, Some(signal)) => format!("killed by signal {signal}"),
            (None, None) => "unknown status".to_owned(),
        };
        write!(
            f,
            "--- {} ({status})\n--- stdout:\n{}--- stderr:\n{}---",
            self.name,
            self.masker.mask(&self.stdout),
            self.masker.mask(&self.stderr)
        )
    }
}

impl fmt::Debug for Done {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

#[cfg(test)]
mod tests {
    use std::panic::{AssertUnwindSafe, catch_unwind};

    use super::*;

    fn sh(script: &str, input: Input, reports: &Reports, masker: &Masker) -> Proc {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", script]);
        Proc::spawn(
            "sh",
            cmd,
            Spawn {
                first: FirstSignal::Interrupt,
                input,
                watchdog: None,
            },
            reports,
            masker,
        )
    }

    fn alive(pid: i32) -> bool {
        std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|s| {
            s.rsplit_once(") ")
                .is_some_and(|(_, r)| !r.starts_with('Z'))
        })
    }

    /// The pid a script printed as its first line.
    fn printed_pid(proc: &mut Proc) -> i32 {
        proc.wait_for_line("", Duration::from_secs(5))
            .text
            .parse()
            .unwrap()
    }

    #[test]
    fn output_lines_exit_code_and_stdin() {
        let reports = Reports::default();
        let mut proc = sh(
            "read v; echo got $v; echo oops >&2; exit 3",
            Input::Bytes(b"value\n".to_vec()),
            &reports,
            &Masker::default(),
        );
        let done = proc.wait(Duration::from_secs(5));
        done.expect_code(3);
        assert_eq!(
            (done.stdout.as_str(), done.stderr.as_str()),
            ("got value\n", "oops\n")
        );
        assert_eq!(reports.take(), Vec::<String>::new());
    }

    #[test]
    fn a_key_value_in_the_output_fails_the_wait_and_is_masked_in_messages() {
        let reports = Reports::default();
        let masker = Masker::default();
        masker.add("e2e-dummy-marker-1", "marker");
        let mut proc = sh(
            "echo fine; echo 'leak e2e-dummy-marker-1' >&2",
            Input::Null,
            &reports,
            &masker,
        );
        let panic = catch_unwind(AssertUnwindSafe(|| proc.wait(Duration::from_secs(5))))
            .expect_err("a leak fails the wait");
        let message = panic.downcast_ref::<String>().cloned().unwrap_or_default();
        assert!(
            message.contains("key marker") && !message.contains("e2e-dummy-marker-1"),
            "{message}"
        );
        let done = proc.stop();
        assert_eq!(done.leaked_keys(), ["[key marker]"]);
        assert!(!done.to_string().contains("e2e-dummy-marker-1"), "{done}");
        assert_eq!(reports.take().len(), 1);
    }

    #[test]
    fn stop_interrupts_a_running_process() {
        let reports = Reports::default();
        let mut proc = sh(
            "echo ready; exec sleep 1000",
            Input::Null,
            &reports,
            &Masker::default(),
        );
        proc.wait_for_line("ready", Duration::from_secs(5));
        let done = proc.stop();
        assert_eq!(done.signal, Some(2), "{done}");
        assert_eq!(reports.take(), Vec::<String>::new());
    }

    #[test]
    fn hung_process_is_killed_with_its_group_and_named() {
        let reports = Reports::default();
        let pids = Arc::new(Mutex::new(Vec::new()));
        let seen = pids.clone();
        // Both ignore SIGINT and SIGTERM (ignored dispositions survive exec).
        let result = catch_unwind(AssertUnwindSafe(|| {
            let mut proc = sh(
                "trap '' INT TERM; sleep 1000 & echo $!; while :; do sleep 1; done",
                Input::Null,
                &reports,
                &Masker::default(),
            );
            let child = printed_pid(&mut proc);
            seen.lock()
                .unwrap()
                .extend([proc.pid().cast_signed(), child]);
            panic!("test body fails");
        }));
        assert!(result.is_err());
        let pids = pids.lock().unwrap().clone();
        assert_eq!(pids.len(), 2);
        assert!(!pids.iter().any(|&p| alive(p)), "{pids:?} still alive");
        assert_eq!(
            reports.take(),
            [format!("sh (pid {}) needed SIGKILL", pids[0])]
        );
    }

    #[test]
    fn grandchild_holding_stdout_does_not_hang_the_wait() {
        let reports = Reports::default();
        let mut proc = sh(
            "sleep 1000 & echo $!",
            Input::Null,
            &reports,
            &Masker::default(),
        );
        let grandchild = printed_pid(&mut proc);
        let started = Instant::now();
        let done = proc.wait(Duration::from_secs(5));
        assert!(started.elapsed() < Duration::from_secs(2));
        assert_eq!(done.code, Some(0), "{done}");
        assert!(!alive(grandchild), "grandchild {grandchild} still runs");
        assert_eq!(reports.take(), Vec::<String>::new());
    }

    #[test]
    fn output_and_failures_are_masked() {
        let masker = Masker::default();
        masker.add("secret-1", "work");
        let mut proc = sh(
            "echo value secret-1",
            Input::Null,
            &Reports::default(),
            &masker,
        );
        let panic = catch_unwind(AssertUnwindSafe(|| {
            proc.wait_for_line("other secret-1", Duration::from_secs(5))
        }))
        .expect_err("the process never printed it");
        let message = panic.downcast_ref::<String>().cloned().unwrap_or_default();
        assert!(message.contains("other [key work]"), "{message}");
        assert!(message.contains("value [key work]"), "{message}");
        assert!(!message.contains("secret-1"), "{}", masker.mask(&message));
    }
}

//! A private session bus with an unlocked GNOME Keyring as the Secret Service.

use std::fs;
use std::time::{Duration, Instant};

use crate::proc::{FirstSignal, Input, Proc};
use crate::sandbox::tool;
use crate::{Sandbox, wait_until};

const START_TIMEOUT: Duration = Duration::from_secs(10);
const SECRETS: &str = "org.freedesktop.secrets";
const LOGIN: &str = "/org/freedesktop/secrets/collection/login";

/// The test's keyring. Dropping it stops the daemon, then the bus.
pub struct Keyring {
    // Fields drop in declaration order: reverse start order. `None` once only the daemon
    // was stopped on purpose.
    daemon: Option<Proc>,
    _bus: Proc,
}

impl Keyring {
    /// Starts `dbus-daemon` with a minimal session config (no service directories, no
    /// includes) and `gnome-keyring-daemon` unlocked with a throw-away password, sets
    /// `DBUS_SESSION_BUS_ADDRESS` of the sandbox to the bus, and waits until the Secret
    /// Service is owned by that daemon and its default collection is unlocked. Start it
    /// before the first `lt` that touches keys: `lt` caches the secret store per process.
    pub fn start(sb: &mut Sandbox) -> Keyring {
        let socket = sb.path("bus");
        let config = sb.path("session.conf");
        fs::write(
            &config,
            format!(
                r#"<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <type>session</type>
  <listen>unix:path={}</listen>
  <auth>EXTERNAL</auth>
  <policy context="default">
    <allow own="*"/>
    <allow send_destination="*"/>
    <allow receive_sender="*"/>
    <allow user="*"/>
  </policy>
</busconfig>
"#,
                socket.display()
            ),
        )
        .expect("bus config");
        let mut cmd = sb.command(tool("dbus-daemon"));
        cmd.arg(format!("--config-file={}", config.display()))
            .args(["--nofork", "--print-address"]);
        let mut bus = sb.spawn("dbus-daemon", cmd, FirstSignal::Terminate, Input::Null);
        bus.wait_for_line("unix:", START_TIMEOUT);
        sb.set_env(
            "DBUS_SESSION_BUS_ADDRESS",
            &format!("unix:path={}", socket.display()),
        );
        let daemon = start_daemon(sb);
        Keyring {
            daemon: Some(daemon),
            _bus: bus,
        }
    }

    /// Stops only the keyring daemon; the bus stays, so `lt` finds no Secret Service.
    pub fn stop_daemon(&mut self) {
        if let Some(mut daemon) = self.daemon.take() {
            daemon.stop();
        }
    }
}

/// Starts `gnome-keyring-daemon` on the sandbox's session bus and waits until it owns the
/// Secret Service with its default collection unlocked.
fn start_daemon(sb: &Sandbox) -> Proc {
    let control = sb.path("keyring");
    fs::create_dir_all(&control).expect("keyring control dir");
    let mut cmd = sb.command(tool("gnome-keyring-daemon"));
    cmd.args(["--foreground", "--unlock", "--components=secrets"])
        .arg(format!("--control-directory={}", control.display()));
    let mut daemon = sb.spawn(
        "gnome-keyring-daemon",
        cmd,
        FirstSignal::Terminate,
        Input::Bytes(b"e2e-throw-away-password".to_vec()),
    );
    let pid = daemon.pid();
    let send = |args: &[&str]| -> Option<String> {
        let mut cmd = sb.command(tool("dbus-send"));
        cmd.args(["--session", "--print-reply"]).args(args);
        let mut proc = sb.spawn("dbus-send", cmd, FirstSignal::Terminate, Input::Null);
        let done = proc.wait_try(Duration::from_secs(5))?;
        (done.code == Some(0)).then_some(done.stdout)
    };
    let bus_call = |method: &str, arg: &str| {
        send(&[
            "--dest=org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            &format!("org.freedesktop.DBus.{method}"),
            arg,
        ])
    };
    wait_until(
        "the Secret Service owned by our daemon",
        START_TIMEOUT,
        || {
            assert!(
                !daemon.exited(),
                "gnome-keyring-daemon exited:\n{}",
                daemon.stop()
            );
            let owner = bus_call("GetNameOwner", &format!("string:{SECRETS}"))?;
            let owner = quoted(&owner)?;
            let owner_pid = bus_call("GetConnectionUnixProcessID", &format!("string:{owner}"))?;
            (last_word(&owner_pid)? == pid.to_string()).then_some(())
        },
    );
    let service = |method: &str, args: &[&str]| {
        let mut all = vec![
            format!("--dest={SECRETS}"),
            "/org/freedesktop/secrets".to_owned(),
            format!("org.freedesktop.Secret.Service.{method}"),
        ];
        all.extend(args.iter().map(|a| (*a).to_owned()));
        send(&all.iter().map(String::as_str).collect::<Vec<_>>())
    };
    let locked = |collection: &str| -> Option<String> {
        let reply = send(&[
            &format!("--dest={SECRETS}"),
            collection,
            "org.freedesktop.DBus.Properties.Get",
            "string:org.freedesktop.Secret.Collection",
            "string:Locked",
        ])?;
        last_word(&reply)
    };
    // The daemon creates the login collection only after it has read the password, which
    // can come after it owns the name: the default alias is pointed at the collection once
    // that exists (never at a path that does not), and then the wait is for it to unlock.
    let mut last = String::from("nothing answered");
    let deadline = Instant::now() + START_TIMEOUT;
    loop {
        assert!(
            !daemon.exited(),
            "gnome-keyring-daemon exited:\n{}",
            daemon.stop()
        );
        if let Some(alias) = service("ReadAlias", &["string:default"]).and_then(|r| quoted(&r)) {
            if alias == "/" {
                "no default collection yet".clone_into(&mut last);
                if locked(LOGIN).is_some() {
                    service("SetAlias", &["string:default", &format!("objpath:{LOGIN}")])
                        .expect("SetAlias");
                }
            } else {
                match locked(&alias) {
                    Some(state) if state == "false" => return daemon,
                    Some(state) => last = format!("`{alias}` Locked = {state}"),
                    None => last = format!("`{alias}` does not answer"),
                }
            }
        }
        assert!(
            Instant::now() < deadline,
            "timed out after {START_TIMEOUT:?} waiting for the default collection to be unlocked \
             (last seen: {last}):\n{}",
            daemon.stop()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The first `"..."` of a `dbus-send --print-reply` output.
fn quoted(reply: &str) -> Option<String> {
    let start = reply.find('"')? + 1;
    let len = reply[start..].find('"')?;
    Some(reply[start..start + len].to_owned())
}

fn last_word(reply: &str) -> Option<String> {
    reply.split_whitespace().last().map(str::to_owned)
}

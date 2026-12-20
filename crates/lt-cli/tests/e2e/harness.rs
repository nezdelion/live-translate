//! The harness itself: isolation, private audio server, shim, keyring, players, recorders
//! and the graph observer.

use std::fs;
use std::net::{SocketAddr, TcpStream};
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::time::Duration;

use lt_e2e::fake::{Fake, Script};
use lt_e2e::{AudioServer, FirstSignal, Input, Keyring, Sandbox, Signal, mono, wait_until};

use crate::sandbox;

const SECOND: Duration = Duration::from_secs(1);

#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
fn no_route_off_loopback() {
    let _sb = sandbox();
    let addr: SocketAddr = "192.0.2.1:443".parse().unwrap();
    let error = TcpStream::connect_timeout(&addr, SECOND).unwrap_err();
    assert_eq!(
        error.kind(),
        std::io::ErrorKind::NetworkUnreachable,
        "{error}"
    );
}

#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
fn private_audio_server_hosts_lt_devices_and_keeps_persistent_ones() {
    let sb = sandbox();
    let mut audio = AudioServer::start(&sb);
    assert!(sb.path("run/pipewire-0").exists() && sb.path("run/pulse/native").exists());
    let info = audio.pactl(&["info"]);
    assert!(
        info.contains(&format!(
            "Server String: unix:{}",
            sb.path("run/pulse/native").display()
        )),
        "{info}"
    );
    sb.lt(&["devices", "add-speaker", "e2e_in"])
        .run()
        .expect_code(0);
    sb.lt(&["devices", "add-mic", "e2e_mic"])
        .run()
        .expect_code(0);
    sb.lt(&["devices", "add-speaker", "e2e_keep", "--persist"])
        .run()
        .expect_code(0);
    let list = sb.lt(&["devices", "list"]).run();
    list.expect_code(0);
    for id in ["e2e_in", "e2e_mic", "e2e_keep"] {
        assert!(list.stdout.contains(id), "{list}");
    }
    assert_eq!(
        sb.snapshot(&audio).endpoints,
        ["e2e_in", "e2e_keep", "e2e_mic", "e2e_mic_play"]
    );

    audio.restart();
    assert_eq!(sb.snapshot(&audio).endpoints, ["e2e_keep"]);

    // Turning persistence off removes it from the next restart.
    sb.lt(&["devices", "persist", "e2e_keep", "off"])
        .run()
        .expect_code(0);
    audio.restart();
    assert_eq!(sb.snapshot(&audio).endpoints, ["auto_null"]);
}

/// `lt` follows the sandbox's `XDG_*` directories: its files appear at their places under
/// the test root.
#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
fn lt_writes_its_files_under_the_test_root() {
    let sb = sandbox();
    let _audio = AudioServer::start(&sb);
    sb.lt(&["devices", "add-speaker", "e2e_in", "--persist"])
        .run()
        .expect_code(0);
    for (file, expected) in [
        (lt_e2e::CONFIG, "e2e_in"),
        (lt_e2e::PERSISTENCE, "sink_name=e2e_in"),
    ] {
        let text = fs::read_to_string(sb.path(file))
            .unwrap_or_else(|e| panic!("{file} under the root: {e}"));
        assert!(text.contains(expected), "{file}:\n{}", sb.mask(&text));
    }
    assert!(sb.path(lt_e2e::LEASE_DIR).is_dir());
}

#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
fn a_run_in_another_sandbox_is_not_seen() {
    let mut a = sandbox();
    let fake = Fake::start(Script::default());
    let run = |sb: &mut Sandbox, audio: &AudioServer| {
        let key = sb.dummy_key("paid");
        sb.set_env("GEMINI_API_KEY", &key);
        sb.lt(&["devices", "add-speaker", "e2e_in"])
            .run()
            .expect_code(0);
        audio.load_null_sink("e2e_out");
        sb.set_endpoint(&fake.endpoint());
        sb.lt(&["keys", "approve", "paid"]).run().expect_code(0);
        let mut lt = sb
            .lt(&[
                "run",
                "--input",
                "e2e_in",
                "--language",
                "ru",
                "--key",
                "paid",
                "--output",
                "e2e_out",
            ])
            .spawn();
        lt.wait_for_line("running ad-hoc", 10 * SECOND);
        lt
    };
    let audio_a = AudioServer::start(&a);
    let mut lt_a = run(&mut a, &audio_a);
    let mut b = sandbox();
    let audio_b = AudioServer::start(&b);
    let mut lt_b = run(&mut b, &audio_b);
    for lt in [&mut lt_a, &mut lt_b] {
        lt.interrupt();
        lt.wait(10 * SECOND).expect_code(0);
    }
}

#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
fn players_never_fall_back() {
    let sb = sandbox();
    let audio = AudioServer::start(&sb);
    audio.load_null_sink("e2e_spare");
    let wav = sb.path("tmp/tone.wav");
    Signal::new().tone(440.0, 10.0).write_wav(&wav);

    let mut absent = audio.play("e2e_absent", &wav);
    let done = absent.wait(10 * SECOND);
    assert_ne!(done.code, Some(0), "{done}");

    let module = audio.load_null_sink("e2e_target");
    let mut player = audio.play("e2e_target", &wav);
    player.wait_linked(5 * SECOND);
    audio.unload_module(module);
    let done = player.wait(10 * SECOND);
    assert_ne!(done.code, Some(0), "{done}");

    audio.sync();
    let graph = audio.graph();
    let spare = graph.node("e2e_spare").unwrap();
    let wrong: Vec<_> = graph
        .links()
        .filter(|l| {
            l.link_in() == Some(spare.id)
                && l.added >= spare.added
                && spare.removed.is_none_or(|r| l.added <= r)
        })
        .collect();
    assert!(
        wrong.is_empty(),
        "a player linked to the spare sink: {wrong:?}"
    );
}

#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
fn recorder_waits_for_its_node_and_reports_gaps() {
    let sb = sandbox();
    let audio = AudioServer::start(&sb);
    let mut recorder = audio.record("e2e_late");
    std::thread::sleep(Duration::from_millis(300));
    let module = audio.load_null_sink("e2e_late");
    recorder.wait_linked(5 * SECOND);
    audio.sync();
    let graph = audio.graph();
    let node = graph.node("e2e_late").unwrap();
    let link = graph
        .links()
        .find(|l| {
            l.added >= node.added
                && l.link_out() == Some(node.id)
                && l.link_in()
                    .and_then(|id| graph.at(lt_e2e::graph::NODE, id, l.added))
                    .is_some_and(|n| n.prop("node.name") == Some("e2e-recorder"))
        })
        .expect("observer saw recorder link");
    assert!(
        link.added - node.added < Duration::from_millis(200),
        "linked at once"
    );

    let wav = sb.path("tmp/tone.wav");
    Signal::new()
        .silence(0.5)
        .tone(440.0, 1.0)
        .silence(0.5)
        .write_wav(&wav);
    let mut player = audio.play("e2e_late", &wav);
    let start = player.wait_linked(5 * SECOND);
    player.wait(10 * SECOND).expect_code(0);
    audio.unload_module(module);
    let gone = mono();
    std::thread::sleep(SECOND);
    let rec = recorder.stop();
    let ms = Duration::from_millis;
    rec.check_bands(start + ms(700), start + ms(1300), &[440.0], &[880.0])
        .unwrap();
    rec.check_silent(start + ms(1600), start + ms(1900))
        .unwrap();
    let error = rec.check_silent(gone, gone + ms(500)).unwrap_err();
    assert!(error.starts_with("no recording"), "{error}");
}

#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
fn shim_logs_fails_holds_and_refuses() {
    let sb = sandbox();
    let audio = AudioServer::start(&sb);
    let shim = sb.shim();
    shim.fail("load-module", 1);
    sb.lt(&["devices", "add-speaker", "e2e_x"])
        .run()
        .expect_code(1);
    sb.lt(&["devices", "add-speaker", "e2e_x"])
        .run()
        .expect_code(0);
    let loads: Vec<_> = shim
        .calls()
        .into_iter()
        .filter(|c| c.op == "load-module")
        .map(|c| (c.nth, c.injected, c.code, c.module.is_some()))
        .collect();
    assert_eq!(
        loads,
        [(1, true, Some(1), false), (2, false, Some(0), true)]
    );
    assert_eq!(sb.snapshot(&audio).endpoints, ["e2e_x"]);

    let nth = shim.count("pw-dump") + 1;
    shim.hold("pw-dump", nth);
    let mut list = sb.lt(&["devices", "list"]).spawn();
    shim.wait_held("pw-dump", nth, 10 * SECOND);
    std::thread::sleep(Duration::from_millis(300));
    assert!(!list.exited(), "held on its pw-dump call");
    shim.release("pw-dump", nth);
    list.wait(10 * SECOND).expect_code(0);
    assert_eq!(shim.count("pw-dump"), nth);

    // Calls aimed at another server (decoys inside the root) are refused: by the
    // environment, by a server option in any spelling or abbreviation, by an unknown option.
    let pulse = Decoy::bind(&sb.path("decoy/native"));
    let native = Decoy::bind(&sb.path("decoy/pipewire-0"));
    let other = format!("unix:{}", sb.path("decoy/native").display());
    let remote = sb.path("decoy/pipewire-0").display().to_string();
    let call = |tool: &str, args: &[&str]| {
        let mut cmd = sb.command(sb.path(&format!("shim/{tool}")));
        cmd.args(args);
        cmd
    };
    let mut by_env = [
        call("pactl", &["info"]),
        call("pw-dump", &[]),
        call("pw-dump", &[]),
    ];
    by_env[0].env("PULSE_SERVER", &other);
    by_env[1].env("PIPEWIRE_REMOTE", &remote);
    by_env[2].env("PIPEWIRE_RUNTIME_DIR", sb.path("decoy"));
    let by_args = [
        call("pactl", &["--server", &other, "info"]),
        call("pactl", &[&format!("--server={other}"), "info"]),
        call("pactl", &["-s", &other, "info"]),
        call("pactl", &[&format!("-s{other}"), "info"]),
        call("pactl", &["info", "--server", &other]),
        call("pactl", &["--serv", &other, "info"]),
        call("pactl", &[&format!("--se={other}"), "info"]),
        call("pw-dump", &["--rem", &remote]),
        call("pw-dump", &[&format!("--rem={remote}")]),
        call("pw-dump", &["-r", &remote]),
    ];
    for mut cmd in by_env.into_iter().chain(by_args) {
        let out = cmd.output().unwrap();
        assert_eq!(out.status.code(), Some(97), "{cmd:?}: {out:?}");
    }
    assert_eq!(
        (pulse.accepted(), native.accepted()),
        (0, 0),
        "a call reached another server"
    );
}

#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
fn stored_key_round_trip_and_env_fallback() {
    let mut sb = sandbox();
    let mut keyring = Keyring::start(&mut sb);
    let (stored, env) = (sb.dummy_key("work"), sb.dummy_key("w"));
    let fake = Fake::start(Script::default().key("work", &stored).key("w", &env));
    let audio = crate::keys::adhoc_audio(&sb);
    sb.lt(&["keys", "add", "work", "--tier", "free"])
        .stdin(&format!("{stored}\n"))
        .run()
        .expect_code(0);
    sb.set_endpoint(&fake.endpoint());
    sb.lt(&["keys", "approve", "work"]).run().expect_code(0);
    let check = sb.lt(&["keys", "check"]).run();
    assert!(check.stdout.contains("work: valid"), "{check}");
    assert_eq!(fake.sessions().last().unwrap().key.as_deref(), Some("work"));

    sb.lt(&["keys", "set-env", "work", "W"])
        .run()
        .expect_code(0);
    sb.set_env("W", &env);
    keyring.stop_daemon();
    let check = sb.lt(&["keys", "check"]).run();
    assert!(check.stdout.contains("work: valid"), "{check}");
    assert!(check.stderr.contains("secret store unavailable"), "{check}");
    assert_eq!(fake.sessions().last().unwrap().key.as_deref(), Some("w"));
    // A translation with the fallback value works and tells that the store is unavailable.
    let run = crate::keys::translate_once(&sb, &audio, &fake, "work", "w");
    run.expect_code(0);
    assert!(run.stderr.contains("secret store unavailable"), "{run}");
}

/// Run by `scripts/e2e --self-test` only, through the normal runner: holds `lt`, the audio
/// server and a grandchild that keeps `lt`'s stdout open until the test binary is killed
/// from outside. Writes the runner's temp base into the ready file.
#[test]
#[ignore = "end-to-end: run with scripts/e2e --self-test"]
fn self_test_victim() {
    let ready = std::env::var("LT_E2E_VICTIM_READY").expect("run by scripts/e2e --self-test");
    let sb = sandbox();
    let _audio = AudioServer::start(&sb);
    let started = sb.path("editor-started");
    let editor = sb.editor(&format!(
        "sleep 1000 &\ntouch '{}'\nsleep 1000",
        started.display()
    ));
    let _lt = sb
        .lt(&["config", "edit"])
        .env("EDITOR", &editor.display().to_string())
        .spawn();
    wait_until("the editor", 10 * SECOND, || started.exists().then_some(()));
    fs::write(ready, std::env::var("LT_E2E_BASE").unwrap()).unwrap();
    loop {
        std::thread::sleep(SECOND);
    }
}

/// A Unix socket inside the test root standing for another server.
struct Decoy(UnixListener);

impl Decoy {
    fn bind(path: &Path) -> Decoy {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let listener = UnixListener::bind(path).unwrap();
        listener.set_nonblocking(true).unwrap();
        Decoy(listener)
    }

    /// Connections made since the last call.
    fn accepted(&self) -> usize {
        std::iter::from_fn(|| self.0.accept().ok()).count()
    }
}

/// Sends `signal` (`STOP`, `CONT`) to `pid`.
fn signal(pid: u32, signal: &str) {
    let status = std::process::Command::new("/usr/bin/kill")
        .args([&format!("-{signal}"), &pid.to_string()])
        .status()
        .unwrap();
    assert!(status.success(), "kill -{signal} {pid}");
}

/// Inside `scripts/e2e` the host's `/run` (user runtime dir with PipeWire, Pulse and bus
/// sockets, system bus, `systemd-resolved`) and the user's config, state and cache are
/// hidden behind empty mounts.
#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
fn host_runtime_dir_and_user_files_are_hidden() {
    let _sb = sandbox();
    let home = Path::new(&std::env::var("HOME").unwrap()).to_owned();
    let hidden = [
        Path::new("/run").to_owned(),
        home.join(".config"),
        home.join(".local"),
        home.join(".cache"),
    ];
    for dir in hidden {
        // Names are not printed: they tell what runs on the host or are the user's.
        let entries = match fs::read_dir(&dir) {
            Ok(it) => it.count(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && !dir.starts_with("/run") => 0,
            Err(e) => panic!("cannot read {}: {e}", dir.display()),
        };
        assert_eq!(
            entries,
            0,
            "{} is visible with {entries} entries",
            dir.display()
        );
    }
}

/// Clients get the private socket as an absolute `PIPEWIRE_REMOTE`, so when the private
/// server is not running they fail instead of connecting anywhere else (here: a decoy in
/// another runtime dir, which a relative remote would resolve against).
#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
fn clients_without_the_private_server_connect_nowhere_else() {
    let sb = sandbox();
    let remote = sb
        .command("/usr/bin/printenv")
        .arg("PIPEWIRE_REMOTE")
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&remote.stdout).trim(),
        sb.path("run/pipewire-0").display().to_string(),
        "PIPEWIRE_REMOTE of the test's processes"
    );
    // The packaged client config, so that clients get as far as connecting.
    fs::create_dir_all(sb.path("config/pipewire")).unwrap();
    fs::copy(
        "/usr/share/pipewire/client.conf",
        sb.path("config/pipewire/client.conf"),
    )
    .unwrap();
    let decoy = Decoy::bind(&sb.path("decoy/pipewire-0"));
    let wav = sb.path("tmp/tone.wav");
    Signal::new().tone(440.0, 1.0).write_wav(&wav);
    let mut probe = sb.command(sb.probe());
    probe
        .args(["record", "--target", "e2e_x", "--out"])
        .arg(sb.path("rec"))
        .arg("--root")
        .arg(sb.root());
    let mut player = sb.command("/usr/bin/pw-play");
    player.args(["--target", "e2e_x"]).arg(&wav);
    for (name, mut cmd) in [("probe", probe), ("pw-play", player)] {
        cmd.env("PIPEWIRE_RUNTIME_DIR", sb.path("decoy"));
        let done = sb
            .spawn(name, cmd, FirstSignal::Interrupt, Input::Null)
            .wait(10 * SECOND);
        assert_eq!(
            decoy.accepted(),
            0,
            "{name} connected to the decoy:\n{done}"
        );
        assert_ne!(done.code, Some(0), "{done}");
    }
}

/// A call on a hung Pulse server fails by the `pactl` deadline, not by success and not for
/// another reason.
#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
fn a_hung_pulse_server_fails_the_call_by_its_deadline() {
    let sb = sandbox();
    let audio = AudioServer::start(&sb);
    signal(audio.pulse_pid(), "STOP");
    let started = std::time::Instant::now();
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        audio.load_null_sink("e2e_hung");
    }));
    let took = started.elapsed();
    signal(audio.pulse_pid(), "CONT");
    let panic = outcome.expect_err("pactl succeeded on a hung server");
    let error = panic.downcast_ref::<String>().cloned().unwrap_or_default();
    assert!(
        error.contains("did not exit within"),
        "failed for another reason after {took:?}: {error}"
    );
    assert!(took < 20 * SECOND, "returned after {took:?}");
}

#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
#[allow(clippy::too_many_lines)]
fn passthrough_observer_and_shim_verify_hand_loaded_loopback() {
    let sb = sandbox();
    let audio = AudioServer::start(&sb);
    audio.load_null_sink("e2e_src");
    audio.load_null_sink("e2e_dst");
    audio.load_null_sink("e2e_wrong");

    // Empty sample fails instead of false success.
    assert!(
        audio
            .check_passthrough_links("e2e_src", &["e2e_src", "e2e_dst"])
            .unwrap_err()
            .contains("no passthrough stream")
    );

    let shim_pactl = |args: &[&str]| {
        let mut cmd = sb.command(sb.path("shim/pactl"));
        cmd.args(args);
        let out = cmd.output().unwrap();
        assert_eq!(
            out.status.code(),
            Some(0),
            "shim pactl {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    };

    let props = "live-translate.managed=e2e_src live-translate.role=passthrough node.linger=true node.dont-move=true node.dont-fallback=true state.restore-props=false";
    let module: u64 = shim_pactl(&[
        "load-module",
        "module-loopback",
        "source=e2e_src.monitor",
        "sink=e2e_dst",
        "latency_msec=30",
        &format!("sink_input_properties=\"{props}\""),
        &format!("source_output_properties=\"{props}\""),
    ])
    .trim()
    .parse()
    .unwrap();

    // Shim allows `-f json list sink-inputs|source-outputs|modules`.
    for kind in ["sink-inputs", "source-outputs", "modules"] {
        let out = shim_pactl(&["-f", "json", "list", kind]);
        assert!(out.trim_start().starts_with('['), "{kind}: {out}");
    }

    let streams = wait_until("hand-loaded loopback linked", 5 * SECOND, || {
        let s = audio.sample_passthrough_streams("e2e_src");
        let has_sink = s.iter().any(|x| {
            x.kind == lt_e2e::StreamKind::SinkInput
                && x.current_peers.iter().any(|p| p == "e2e_dst")
        });
        let has_src = s.iter().any(|x| {
            x.kind == lt_e2e::StreamKind::SourceOutput
                && x.current_peers.iter().any(|p| p == "e2e_src")
        });
        (has_sink && has_src).then_some(s)
    });
    audio
        .check_passthrough_links("e2e_src", &["e2e_src", "e2e_dst"])
        .unwrap();
    let sink_input = streams
        .iter()
        .find(|s| s.kind == lt_e2e::StreamKind::SinkInput)
        .unwrap();
    assert_eq!(sink_input.owner_module, Some(module));
    assert!((sink_input.volume.unwrap() - 1.0).abs() < 0.001);

    // Measure 100% reference, then set 0.15 via shim and verify amplitude ratio.
    let mut rec = audio.record("e2e_dst");
    rec.wait_linked(5 * SECOND);
    let wav = sb.path("tmp/tone.wav");
    Signal::new().tone(440.0, 4.0).write_wav(&wav);
    let mut player = audio.play("e2e_src", &wav);
    let play_t = player.wait_linked(5 * SECOND);
    let ref_from = play_t + Duration::from_millis(500);
    let ref_to = play_t + Duration::from_millis(1200);
    let r1 = rec.wait_recorded(ref_from, ref_to, 5 * SECOND);
    let ref_amp = r1.reference_level(ref_from, ref_to, 440.0).unwrap();

    shim_pactl(&[
        "set-sink-input-volume",
        &sink_input.index.to_string(),
        "0.150000",
    ]);
    let changed_t = mono();
    let check_from = changed_t + Duration::from_millis(400);
    let check_to = changed_t + Duration::from_millis(1100);
    let r2 = rec.wait_recorded(check_from, check_to, 5 * SECOND);
    r2.check_ratio(check_from, check_to, 440.0, ref_amp, 0.15)
        .unwrap();
    player.wait(10 * SECOND).expect_code(0);
    rec.stop();

    let updated = audio.sample_passthrough_streams("e2e_src");
    let vol = updated
        .iter()
        .find(|s| s.kind == lt_e2e::StreamKind::SinkInput)
        .unwrap()
        .volume
        .unwrap();
    assert!((vol - 0.15).abs() < 0.001, "read-back volume {vol}");

    // Deliberately load a wrong loopback to `e2e_wrong`, then unload it; observer still catches it.
    let bad_module: u64 = shim_pactl(&[
        "load-module",
        "module-loopback",
        "source=e2e_src.monitor",
        "sink=e2e_wrong",
        "latency_msec=30",
        &format!("sink_input_properties=\"{props}\""),
        &format!("source_output_properties=\"{props}\""),
    ])
    .trim()
    .parse()
    .unwrap();
    wait_until("wrong loopback linked", 5 * SECOND, || {
        audio
            .sample_passthrough_streams("e2e_src")
            .iter()
            .any(|s| s.current_peers.iter().any(|p| p == "e2e_wrong"))
            .then_some(())
    });
    audio.unload_module(bad_module);
    let err = audio
        .check_passthrough_links("e2e_src", &["e2e_src", "e2e_dst"])
        .unwrap_err();
    assert!(err.contains("e2e_wrong"), "{err}");

    audio.unload_module(module);
}
